//! Edits made outside the plugin runtime reach plugin scripts as ordinary
//! signals. The editor, undo / redo, file sync and Team Create change the
//! edit document directly and note each change in its journal; the plugin
//! runtime reads the journal as its own reader (doc::Reader::Plugins) once
//! a frame, before plugin code runs, and fires what a script's own write
//! would: Changed / GetPropertyChangedSignal for property marks, and
//! ChildAdded / ChildRemoved / DescendantAdded / DescendantRemoving /
//! AncestryChanged / Changed("Parent") for instances created, moved or
//! removed. Its own marks (what plugin code did this frame) are read
//! and dropped right after the frame, so nothing fires twice.
//!
//! Hierarchy marks say only "this subtree changed": the old parent comes
//! from a parent map of the DataModel kept here (built once, about 50k
//! entries for a big place, then updated from the marks). A removed
//! instance is lent back from the undo limbo (and stays: a plugin may hold
//! it, as in Studio); with Immediate signals its DescendantRemoving fires
//! with it put back in place for the moment (Studio fires it before the
//! removal, handlers read its Parent), the rest after. A place too busy for the journal (a reader
//! falls behind: Marks::All) rebuilds the map without firing.
//!
//! The selection is compared each frame too: Selection.SelectionChanged
//! fires when the editor's selection differs from the last one plugins saw.

use std::collections::{HashMap, HashSet, VecDeque};

use glam::{Mat3, Vec3};
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::ustr;

use rustudio_core::doc::{self, Document, Mark, Marks, Reader};
use rustudio_core::math::Xform;
use rustudio_engine::runtime::Runtime;

const EDIT_JOINT_CLASSES: [&str; 8] = [
    "Motor6D",
    "Weld",
    "WeldConstraint",
    "Motor",
    "ManualWeld",
    "Snap",
    "Glue",
    "AnimationConstraint",
];

fn is_edit_joint_class(class: &str) -> bool {
    EDIT_JOINT_CLASSES.contains(&class)
}

fn xform_compose(a: &Xform, b: &Xform) -> Xform {
    Xform {
        pos: a.apply(b.pos),
        rot: a.rot * b.rot,
    }
}

/// Relative transform `Part0⁻¹ · Part1` for a `WeldConstraint`: uses its stored
/// `CFrame0` once active (or non-identity), falling back to the parts' current
/// world `CFrame`s when no offset has been recorded yet.
fn edit_weld_offset(d: &Document, j: Ref, p0: Ref, p1: Ref) -> Option<Xform> {
    let i = d.dom.get_by_ref(j)?;
    let stored = match i.properties.get(&ustr("CFrame0")) {
        Some(Variant::CFrame(c)) => Some(Xform::from_cframe(c)),
        _ => None,
    };
    let active = matches!(i.properties.get(&ustr("State")), Some(Variant::Int32(s)) if s & 2 != 0);
    let ident = Xform {
        pos: Vec3::ZERO,
        rot: Mat3::IDENTITY,
    };
    match stored {
        Some(x) if active => return Some(x),
        None if active => return Some(ident),
        Some(x) if !(x.pos.length() < 1e-6 && x.rot.abs_diff_eq(ident.rot, 1e-6)) => return Some(x),
        _ => {}
    }
    let (Some(Variant::CFrame(cf0)), Some(Variant::CFrame(cf1))) = (d.prop(p0, "CFrame"), d.prop(p1, "CFrame")) else {
        return None;
    };
    let x0 = Xform::from_cframe(&cf0);
    let x1 = Xform::from_cframe(&cf1);
    Some(xform_compose(&x0.inverse(), &x1))
}

/// Propagates `Motor6D` / `AnimationConstraint` / `Weld` joint edits made by
/// plugins in Edit mode (`C0`, `C1`, `Transform`, `CurrentAngle`, `Part0`,
/// `Part1`, `Enabled`) to `Part1.CFrame` and downstream child limbs so
/// animation plugins like Eclipse Animator visibly pose rigs in the Edit
/// viewport, matching Roblox Studio.
#[derive(Default)]
struct EditJointCache {
    valid: bool,
    doc_id: u64,
    workspace: Option<Ref>,
    tree_revision: u64,
    by_part0: HashMap<Ref, Vec<Ref>>,
    joints: Vec<Ref>,
}

impl EditJointCache {
    fn invalidate(&mut self) {
        self.valid = false;
    }

    fn ensure(&mut self, d: &Document) {
        let ws = d.workspace();
        if self.valid
            && self.doc_id == d.id
            && self.workspace == ws
            && self.tree_revision == d.tree_revision
        {
            return;
        }
        self.by_part0.clear();
        self.joints.clear();
        if let Some(ws) = ws {
            for inst in d.dom.descendants_of(ws) {
                let cls = inst.class.as_str();
                if !is_edit_joint_class(cls) {
                    continue;
                }
                let j = inst.referent();
                self.joints.push(j);
                let parts = if cls == "WeldConstraint" {
                    rustudio_core::body::joint_parts(d, j)
                } else {
                    rustudio_core::body::joint_frames_for(d, inst).map(|(p0, p1, _, _)| (p0, p1))
                };
                if let Some((p0, p1)) = parts {
                    if p0 != p1
                        && d.dom.get_by_ref(p0).is_some_and(|i| doc::is_a(&i.class, "BasePart"))
                        && d.dom.get_by_ref(p1).is_some_and(|i| doc::is_a(&i.class, "BasePart"))
                    {
                        self.by_part0.entry(p0).or_default().push(j);
                    }
                }
            }
        }
        self.valid = true;
        self.doc_id = d.id;
        self.workspace = ws;
        self.tree_revision = d.tree_revision;
    }
}

fn eval_edit_joint(d: &Document, j: Ref) -> Option<(Ref, Ref, Xform)> {
    let inst = d.dom.get_by_ref(j)?;
    let cls = inst.class.as_str();
    if !is_edit_joint_class(cls) || !rustudio_core::body::joint_enabled(d, j) {
        return None;
    }
    if cls == "WeldConstraint" {
        let (p0, p1) = rustudio_core::body::joint_parts(d, j)?;
        if p0 == p1 {
            return None;
        }
        let p0_ok = d.dom.get_by_ref(p0).is_some_and(|i| doc::is_a(&i.class, "BasePart"));
        let p1_ok = d.dom.get_by_ref(p1).is_some_and(|i| doc::is_a(&i.class, "BasePart"));
        if !p0_ok || !p1_ok {
            return None;
        }
        let rel = edit_weld_offset(d, j, p0, p1)?;
        Some((p0, p1, rel))
    } else {
        let (p0, p1, c0, c1) = rustudio_core::body::joint_frames_for(d, inst)?;
        if p0 == p1 {
            return None;
        }
        let p0_ok = d.dom.get_by_ref(p0).is_some_and(|i| doc::is_a(&i.class, "BasePart"));
        let p1_ok = d.dom.get_by_ref(p1).is_some_and(|i| doc::is_a(&i.class, "BasePart"));
        if !p0_ok || !p1_ok {
            return None;
        }
        let t = match cls {
            "Motor6D" | "AnimationConstraint" => match d.prop(j, "Transform") {
                Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
                _ => Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
            },
            "Motor" => {
                let angle = match d.prop(j, "CurrentAngle") {
                    Some(Variant::Float32(a)) => a,
                    Some(Variant::Float64(a)) => a as f32,
                    _ => 0.0,
                };
                Xform { pos: Vec3::ZERO, rot: Mat3::from_rotation_z(angle) }
            }
            _ => Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
        };
        let rel = xform_compose(&xform_compose(&c0, &t), &c1.inverse());
        Some((p0, p1, rel))
    }
}

fn solve_edit_joints(d: &mut Document, dirty_joints: &HashSet<Ref>, cache: &mut EditJointCache) {
    if dirty_joints.is_empty() {
        return;
    }
    if d.workspace().is_none() {
        return;
    }
    cache.ensure(d);

    let mut joint_info: HashMap<Ref, (Ref, Ref, Xform)> = HashMap::with_capacity(dirty_joints.len());
    let mut dirty_part1s: HashSet<Ref> = HashSet::new();
    for &j in dirty_joints {
        if let Some(info) = eval_edit_joint(d, j) {
            dirty_part1s.insert(info.1);
            joint_info.insert(j, info);
        }
    }

    let mut placed: HashMap<Ref, Xform> = HashMap::new();
    let mut queue: VecDeque<Ref> = VecDeque::new();
    let mut writes: Vec<(Ref, Xform)> = Vec::new();

    let mut seeded_any = false;
    for &j in dirty_joints {
        let Some(&(p0, p1, rel)) = joint_info.get(&j) else { continue };
        if dirty_part1s.contains(&p0) {
            continue;
        }
        seeded_any = true;
        let Some(Variant::CFrame(p0_cf)) = d.prop(p0, "CFrame") else { continue };
        let p0_xf = Xform::from_cframe(&p0_cf);
        placed.entry(p0).or_insert(p0_xf);
        if !placed.contains_key(&p1) {
            let p1_xf = xform_compose(&p0_xf, &rel);
            placed.insert(p1, p1_xf);
            writes.push((p1, p1_xf));
            queue.push_back(p1);
        }
    }
    if !seeded_any {
        for &j in dirty_joints {
            let Some(&(p0, p1, rel)) = joint_info.get(&j) else { continue };
            let Some(Variant::CFrame(p0_cf)) = d.prop(p0, "CFrame") else { continue };
            let p0_xf = Xform::from_cframe(&p0_cf);
            placed.entry(p0).or_insert(p0_xf);
            if !placed.contains_key(&p1) {
                let p1_xf = xform_compose(&p0_xf, &rel);
                placed.insert(p1, p1_xf);
                writes.push((p1, p1_xf));
                queue.push_back(p1);
            }
        }
    }

    while let Some(part) = queue.pop_front() {
        let Some(&at) = placed.get(&part) else { continue };
        let Some(children) = cache.by_part0.get(&part) else { continue };
        for &j in children {
            let Some((_, p1, rel)) = joint_info.get(&j).copied().or_else(|| eval_edit_joint(d, j)) else {
                continue;
            };
            if placed.contains_key(&p1) {
                continue;
            }
            let p1_xf = xform_compose(&at, &rel);
            placed.insert(p1, p1_xf);
            writes.push((p1, p1_xf));
            queue.push_back(p1);
        }
    }

    let cf_key = ustr("CFrame");
    let mut wrote_any = false;
    for (part, xf) in writes {
        let same = match d.prop(part, "CFrame") {
            Some(Variant::CFrame(old)) => {
                let o = Xform::from_cframe(&old);
                (o.pos - xf.pos).length() < 1e-4 && o.rot.abs_diff_eq(xf.rot, 1e-5)
            }
            _ => false,
        };
        if same {
            continue;
        }
        if let Some(inst) = d.dom.get_by_ref_mut(part) {
            inst.properties.insert(cf_key, Variant::CFrame(xf.to_cframe()));
            d.mark_prop(part, cf_key);
            wrote_any = true;
        }
    }
    if wrote_any {
        // Keep Reader::Plugins clean so these derived Part1 CFrames are visible to
        // the Edit renderer without echoing back as external editor edits next frame.
        d.discard_marks_for(Reader::Plugins);
    }
}

#[derive(Default)]
pub struct EditSync {
    parents: HashMap<Ref, Ref>,
    built: bool,
    selection: Vec<Ref>,
    joint_cache: EditJointCache,
}

impl EditSync {
    /// Forgets everything (a new document).
    pub fn reset(&mut self) {
        *self = EditSync::default();
    }

    fn rebuild(&mut self, d: &Document) {
        self.parents.clear();
        self.joint_cache.invalidate();
        let root = d.dom.root_ref();
        for i in d.dom.descendants_of(root) {
            if i.referent() != root {
                self.parents.insert(i.referent(), i.parent());
            }
        }
        self.built = true;
    }

    /// Takes the marks other writers left since the last frame, while the
    /// document is still the editor's. Call [`EditSync::fire`] with the
    /// result once the document is in the runtime.
    pub fn take(&mut self, d: &mut Document) -> Pending {
        let marks = d.marks_for(Reader::Plugins);
        if !self.built {
            self.rebuild(d);
            self.selection = d.selection.clone();
            return Pending::default();
        }
        let mut out = Pending::default();
        match marks {
            Marks::All => {
                self.rebuild(d);
            }
            Marks::Some(list) => {
                let mut seen_props: HashSet<(Ref, rbx_dom_weak::Ustr)> = HashSet::new();
                let mut seen_trees: HashSet<Ref> = HashSet::new();
                for m in list {
                    match m {
                        Mark::Prop(r, name) => {
                            if matches!(
                                name.as_str(),
                                "Part0" | "Part1" | "Part0Internal" | "Part1Internal" | "Enabled"
                            ) {
                                self.joint_cache.invalidate();
                            }
                            if seen_props.insert((r, name)) {
                                out.props.push((r, name.to_string()));
                            }
                        }
                        Mark::Tree(r) => {
                            if !rustudio_core::doc::in_unsaved_service(d, r) {
                                self.joint_cache.invalidate();
                            }
                            if seen_trees.insert(r) {
                                self.tree_change(d, r, &mut out);
                            }
                        }
                    }
                }
            }
        }
        if d.selection != self.selection {
            self.selection = d.selection.clone();
            out.selection_changed = true;
        }
        out
    }

    fn tree_change(&mut self, d: &Document, r: Ref, out: &mut Pending) {
        let root = d.dom.root_ref();
        if r == root {
            return;
        }
        let old = self.parents.get(&r).copied();
        let now = d.dom.get_by_ref(r).map(|i| i.parent());
        // In the DataModel now?
        let in_model = now.is_some() && d.is_ancestor(root, r);
        let new = if in_model { now } else { None };
        if old == new {
            return;
        }
        // r and everything under it (AncestryChanged fires on r too, as the
        // runtime's own reparent does).
        let below: Vec<Ref> = d.subtree(r);
        match new {
            Some(p) => {
                self.parents.insert(r, p);
                if let Some(dom_i) = d.dom.get_by_ref(r) {
                    let _ = dom_i;
                    for x in d.dom.descendants_of(r) {
                        if x.referent() != r {
                            self.parents.insert(x.referent(), x.parent());
                        }
                    }
                }
            }
            None => {
                self.parents.remove(&r);
                for x in &below {
                    self.parents.remove(x);
                }
            }
        }
        out.trees.push((r, old.unwrap_or_else(Ref::none), new.unwrap_or_else(Ref::none), below));
    }

    /// After the frame: drops the marks the plugin runtime made itself, and
    /// keeps the parent map current with them. Returns whether any of them
    /// was in the DataModel (a plugin edited the place), not only on
    /// plugin-owned instances outside it.
    fn was_in_unsaved_service(&self, d: &Document, r: Ref) -> bool {
        let root = d.dom.root_ref();
        let mut cur = r;
        for _ in 0..256 {
            let Some(&parent) = self.parents.get(&cur) else {
                break;
            };
            if parent == root {
                return d.dom.get_by_ref(cur).is_some_and(|i| {
                    doc::UNSAVED_SERVICES.contains(&i.class.as_str())
                        || (cur == r && doc::is_service(i.class.as_str()))
                });
            }
            cur = parent;
        }
        false
    }

    fn update_parents_only(&mut self, d: &Document, r: Ref) -> bool {
        let root = d.dom.root_ref();
        if r == root {
            return false;
        }
        let old = self.parents.get(&r).copied();
        let now = d.dom.get_by_ref(r).map(|i| i.parent());
        let in_model = now.is_some() && d.is_ancestor(root, r);
        let new = if in_model { now } else { None };
        if old == new {
            return false;
        }
        match new {
            Some(p) => {
                self.parents.insert(r, p);
                if d.dom.get_by_ref(r).is_some() {
                    for x in d.dom.descendants_of(r) {
                        if x.referent() != r {
                            self.parents.insert(x.referent(), x.parent());
                        }
                    }
                }
            }
            None => {
                self.parents.remove(&r);
                if d.dom.get_by_ref(r).is_some() {
                    for x in d.dom.descendants_of(r) {
                        self.parents.remove(&x.referent());
                    }
                }
            }
        }
        true
    }

    pub fn after_frame(&mut self, d: &mut Document) -> bool {
        let marks = d.marks_for(Reader::Plugins);
        if let Marks::Some(ref list) = marks {
            if list.is_empty() {
                return false;
            }
        }
        let root = d.dom.root_ref();
        let current_camera = d.workspace().and_then(|ws| match d.prop(ws, "CurrentCamera") {
            Some(rbx_dom_weak::types::Variant::Ref(r)) if d.exists(r) => Some(r),
            _ => None,
        });
        let mut touched = false;
        let mut dirty_joints: HashSet<Ref> = HashSet::new();
        let mut dirty_cframe_parts: HashSet<Ref> = HashSet::new();
        if let Marks::Some(list) = marks {
            let mut seen: HashSet<Ref> = HashSet::new();
            for m in list {
                match m {
                    Mark::Tree(r) => {
                        if !rustudio_core::doc::in_unsaved_service(d, r) {
                            self.joint_cache.invalidate();
                        }
                        if seen.insert(r) {
                            let was_in = self.parents.contains_key(&r);
                            let old_unsaved = self.was_in_unsaved_service(d, r);
                            let changed = self.update_parents_only(d, r);
                            let t = (was_in || changed)
                                && !old_unsaved
                                && !rustudio_core::doc::in_unsaved_service(d, r);
                            if t && { static DBG: std::sync::OnceLock<bool> = std::sync::OnceLock::new(); *DBG.get_or_init(|| std::env::var_os("RUSTUDIO_PLUGIN_DEBUG_MARKS").is_some()) } {
                                eprintln!("plugin touched tree {:?} {:?}", d.class_of(r), d.dom.get_by_ref(r).map(|i| i.name.clone()));
                            }
                            touched |= t;
                        }
                    }
                    Mark::Prop(r, name) => {
                        if matches!(
                            name.as_str(),
                            "C0" | "C1" | "CFrame0" | "Transform" | "Part0" | "Part1" | "Part0Internal" | "Part1Internal" | "Enabled" | "State" | "CurrentAngle"
                        ) && d
                            .dom
                            .get_by_ref(r)
                            .is_some_and(|i| is_edit_joint_class(i.class.as_str()))
                        {
                            if matches!(
                                name.as_str(),
                                "Part0" | "Part1" | "Part0Internal" | "Part1Internal" | "Enabled"
                            ) {
                                self.joint_cache.invalidate();
                            }
                            dirty_joints.insert(r);
                        } else if name.as_str() == "CFrame"
                            && d.dom
                                .get_by_ref(r)
                                .is_some_and(|i| doc::is_a(&i.class, "BasePart"))
                            && d.workspace().is_some_and(|ws| d.is_ancestor(ws, r))
                        {
                            dirty_cframe_parts.insert(r);
                        }
                        let is_current_camera_view_prop = current_camera == Some(r)
                            && d.dom.get_by_ref(r).is_some_and(|i| i.class.as_str() == "Camera")
                            && matches!(
                                name.as_str(),
                                "CFrame" | "Focus" | "FieldOfView" | "CameraType" | "ViewportSize"
                            );
                        let is_ephemeral_rig_transform = name.as_str() == "Transform"
                            && d.dom.get_by_ref(r).is_some_and(|i| {
                                matches!(
                                    i.class.as_str(),
                                    "Motor6D" | "AnimationConstraint" | "Bone"
                                )
                            });
                        let t = !is_current_camera_view_prop
                            && !is_ephemeral_rig_transform
                            && (r == root || self.parents.contains_key(&r))
                            && !self.was_in_unsaved_service(d, r)
                            && !rustudio_core::doc::in_unsaved_service(d, r);
                        if t && { static DBG: std::sync::OnceLock<bool> = std::sync::OnceLock::new(); *DBG.get_or_init(|| std::env::var_os("RUSTUDIO_PLUGIN_DEBUG_MARKS").is_some()) } {
                            eprintln!("plugin touched {:?}.{name}", d.class_of(r));
                        }
                        touched |= t
                    }
                }
            }
        } else {
            self.rebuild(d);
            self.joint_cache.ensure(d);
            dirty_joints.extend(self.joint_cache.joints.iter().copied());
            touched = true;
        }
        if !dirty_cframe_parts.is_empty() {
            self.joint_cache.ensure(d);
            for &p0 in &dirty_cframe_parts {
                if let Some(joints) = self.joint_cache.by_part0.get(&p0) {
                    for &j in joints {
                        if rustudio_core::body::joint_enabled(d, j) {
                            dirty_joints.insert(j);
                        }
                    }
                }
            }
        }
        solve_edit_joints(d, &dirty_joints, &mut self.joint_cache);
        // (The selection is compared at the next `take`: a plugin's own
        // Selection:Set is announced then too.)
        touched
    }
}

impl EditSync {
    /// The selection plugins have heard about (their own Selection:Set
    /// fired already, by the host).
    pub fn note_selection(&mut self, d: &Document) {
        self.selection = d.selection.clone();
    }
}

/// Changes waiting to be fired once the runtime holds the document.
#[derive(Default)]
pub struct Pending {
    pub props: Vec<(Ref, String)>,
    /// (instance, old parent, new parent, its descendants).
    pub trees: Vec<(Ref, Ref, Ref, Vec<Ref>)>,
    pub selection_changed: bool,
}

impl Pending {
    pub fn is_empty(&self) -> bool {
        self.props.is_empty() && self.trees.is_empty() && !self.selection_changed
    }

    /// Fires the signals (the runtime's World holds the document). Removed
    /// instances are lent back from the undo limbo for the frame, so their
    /// handlers can read them (Studio's still exist); the host returns them
    /// with `relimbo` after the frame.
    pub fn fire(self, rt: &Runtime) -> Vec<Ref> {
        let mut lent = Vec::new();
        for (r, old, new, below) in self.trees {
            if new.is_none() {
                let immediate = {
                    let Ok(mut w) = rustudio_engine::runtime::world(&rt.lua) else { continue };
                    if w.dm().unlimbo(r) {
                        lent.push(r);
                    }
                    w.signal_mode == rustudio_engine::runtime::signal_timing::SignalMode::Immediate
                };
                // Immediate signals: DescendantRemoving runs while the
                // instance is still in place (Studio fires it before the
                // removal, so handlers read its Parent); the rest after.
                // Deferred: they all run later, after the removal (Studio's
                // handler of an undone insert reads Parent nil).
                if immediate && old.is_some() {
                    let back = rustudio_engine::runtime::world(&rt.lua).is_ok_and(|mut w| {
                        let ok = w.d().exists(r) && w.d().exists(old);
                        if ok {
                            w.dm().dom.transfer_within(r, old);
                        }
                        ok
                    });
                    if back {
                        if let Err(e) = rustudio_engine::runtime::fire_descendant_removing(&rt.lua, old, &below) {
                            rt.report_error(&e);
                        }
                        rt.dispatch();
                        if let Ok(mut w) = rustudio_engine::runtime::world(&rt.lua) {
                            if w.d().exists(r) {
                                w.dm().dom.transfer_within(r, Ref::none());
                            }
                        }
                        if let Err(e) = rustudio_engine::runtime::fire_parent_signals_opts(&rt.lua, r, old, new, below, false) {
                            rt.report_error(&e);
                        }
                        continue;
                    }
                }
            }
            rt.notify_parent(r, old, new, below);
        }
        for (r, name) in self.props {
            rt.notify_prop(r, &name);
        }
        if self.selection_changed {
            let sel = rustudio_engine::runtime::world(&rt.lua).ok().and_then(|w| {
                let d = w.d();
                d.find_child(d.dom.root_ref(), "Selection")
            });
            if let Some(s) = sel {
                rt.fire(s, "SelectionChanged", vec![]);
                rt.fire(s, "SelectionChangedThisFrame", vec![]);
            }
        }
        lent
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::ustr;

    #[test]
    fn current_camera_view_props_do_not_dirty() {
        let mut doc = Document::empty();
        doc.ensure_services();
        let cam = doc.ensure_current_camera().expect("current camera");
        let mut sync = EditSync::default();
        let _ = sync.take(&mut doc);

        for prop in ["CFrame", "Focus", "FieldOfView", "CameraType", "ViewportSize"] {
            doc.mark_prop(cam, ustr(prop));
        }
        assert!(!sync.after_frame(&mut doc), "CurrentCamera view props must not mark touched");

        doc.mark_prop(cam, ustr("Name"));
        assert!(sync.after_frame(&mut doc), "non-view CurrentCamera prop should still mark touched");
    }

    #[test]
    fn part0_cframe_mutation_propagates_to_jointed_part1_via_solve_edit_joints() {
        let mut doc = Document::empty();
        doc.ensure_services();
        let ws = doc.workspace().expect("workspace");

        let p0_init = Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY };
        let p1_init = Xform { pos: Vec3::new(0.0, 2.0, 0.0), rot: Mat3::IDENTITY };
        let c0 = Xform { pos: Vec3::new(0.0, 2.0, 0.0), rot: Mat3::IDENTITY };
        let c1 = Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY };
        let transform = Xform { pos: Vec3::new(0.0, 1.0, 0.0), rot: Mat3::IDENTITY };

        let p0 = doc.dom.insert(
            ws,
            rbx_dom_weak::InstanceBuilder::new("Part")
                .with_name("RootPart")
                .with_property("CFrame", Variant::CFrame(p0_init.to_cframe())),
        );
        let p1 = doc.dom.insert(
            ws,
            rbx_dom_weak::InstanceBuilder::new("Part")
                .with_name("Torso")
                .with_property("CFrame", Variant::CFrame(p1_init.to_cframe())),
        );
        let _motor = doc.dom.insert(
            p0,
            rbx_dom_weak::InstanceBuilder::new("Motor6D")
                .with_name("RootJoint")
                .with_property("Part0", Variant::Ref(p0))
                .with_property("Part1", Variant::Ref(p1))
                .with_property("C0", Variant::CFrame(c0.to_cframe()))
                .with_property("C1", Variant::CFrame(c1.to_cframe()))
                .with_property("Transform", Variant::CFrame(transform.to_cframe())),
        );

        let mut sync = EditSync::default();
        let _ = sync.take(&mut doc);

        // Mutate Part0.CFrame (simulating a root move by an animation plugin).
        let p0_moved = Xform { pos: Vec3::new(10.0, 5.0, -3.0), rot: Mat3::IDENTITY };
        if let Some(inst) = doc.dom.get_by_ref_mut(p0) {
            inst.properties.insert(ustr("CFrame"), Variant::CFrame(p0_moved.to_cframe()));
        }
        doc.mark_prop(p0, ustr("CFrame"));

        assert!(sync.after_frame(&mut doc), "Part0.CFrame edit under Workspace should mark touched");

        // Expected Part1 = Part0 * C0 * Transform * C1^-1 = (10, 5, -3) + (0, 2, 0) + (0, 1, 0).
        let Some(Variant::CFrame(p1_cf)) = doc.prop(p1, "CFrame") else {
            panic!("Part1 CFrame missing");
        };
        let p1_after = Xform::from_cframe(&p1_cf);
        let expected = Vec3::new(10.0, 8.0, -3.0);
        assert!(
            (p1_after.pos - expected).length() < 1e-4,
            "Part1.CFrame did not propagate from Part0.CFrame: got {:?}, expected {:?}",
            p1_after.pos,
            expected
        );

        // Derived Part1.CFrame writes must not echo back to Reader::Plugins on the next frame.
        let next = sync.take(&mut doc);
        assert!(next.props.is_empty(), "derived Part1.CFrame should not echo back: {:?}", next.props);
    }

    #[test]
    fn weld_constraint_preserves_relative_offset_on_part0_move() {
        let mut doc = Document::empty();
        doc.ensure_services();
        let ws = doc.workspace().expect("workspace");

        // Stored CFrame0 offset (active State bit 2 set): Part1 sits at Part0 + (3, 1, -2).
        let p0_init = Xform { pos: Vec3::new(1.0, 2.0, 3.0), rot: Mat3::IDENTITY };
        let rel_offset = Xform { pos: Vec3::new(3.0, 1.0, -2.0), rot: Mat3::IDENTITY };
        let p1_init = xform_compose(&p0_init, &rel_offset);
        // Downstream part welded to Part1 without stored CFrame0 (offset derived from initial CFrames).
        let p2_rel = Xform { pos: Vec3::new(0.0, 4.0, 0.0), rot: Mat3::IDENTITY };
        let p2_init = xform_compose(&p1_init, &p2_rel);

        let p0 = doc.dom.insert(
            ws,
            rbx_dom_weak::InstanceBuilder::new("Part")
                .with_name("Base")
                .with_property("CFrame", Variant::CFrame(p0_init.to_cframe())),
        );
        let p1 = doc.dom.insert(
            ws,
            rbx_dom_weak::InstanceBuilder::new("Part")
                .with_name("WeldedChild")
                .with_property("CFrame", Variant::CFrame(p1_init.to_cframe())),
        );
        let p2 = doc.dom.insert(
            ws,
            rbx_dom_weak::InstanceBuilder::new("Part")
                .with_name("DownstreamAccessory")
                .with_property("CFrame", Variant::CFrame(p2_init.to_cframe())),
        );
        let _weld1 = doc.dom.insert(
            p0,
            rbx_dom_weak::InstanceBuilder::new("WeldConstraint")
                .with_name("Weld1")
                .with_property("Part0Internal", Variant::Ref(p0))
                .with_property("Part1Internal", Variant::Ref(p1))
                .with_property("CFrame0", Variant::CFrame(rel_offset.to_cframe()))
                .with_property("State", Variant::Int32(3)),
        );
        let _weld2 = doc.dom.insert(
            p1,
            rbx_dom_weak::InstanceBuilder::new("WeldConstraint")
                .with_name("Weld2")
                .with_property("Part0Internal", Variant::Ref(p1))
                .with_property("Part1Internal", Variant::Ref(p2)),
        );

        let mut sync = EditSync::default();
        let _ = sync.take(&mut doc);

        // Move Part0 to a new position and mark CFrame.
        let p0_moved = Xform { pos: Vec3::new(10.0, 0.0, 5.0), rot: Mat3::IDENTITY };
        if let Some(inst) = doc.dom.get_by_ref_mut(p0) {
            inst.properties.insert(ustr("CFrame"), Variant::CFrame(p0_moved.to_cframe()));
        }
        doc.mark_prop(p0, ustr("CFrame"));

        assert!(sync.after_frame(&mut doc));

        let Some(Variant::CFrame(p1_cf)) = doc.prop(p1, "CFrame") else {
            panic!("Part1 CFrame missing");
        };
        let p1_after = Xform::from_cframe(&p1_cf);
        let expected_p1 = Vec3::new(13.0, 1.0, 3.0);
        assert!(
            (p1_after.pos - expected_p1).length() < 1e-4,
            "WeldConstraint did not preserve CFrame0 offset: got {:?}, expected {:?}",
            p1_after.pos,
            expected_p1
        );

        let Some(Variant::CFrame(p2_cf)) = doc.prop(p2, "CFrame") else {
            panic!("Part2 CFrame missing");
        };
        let p2_after = Xform::from_cframe(&p2_cf);
        let expected_p2 = Vec3::new(13.0, 5.0, 3.0);
        assert!(
            (p2_after.pos - expected_p2).length() < 1e-4,
            "Downstream WeldConstraint did not preserve relative offset: got {:?}, expected {:?}",
            p2_after.pos,
            expected_p2
        );
    }

    #[test]
    fn motor6d_and_bone_transform_do_not_dirty_document() {
        let mut doc = Document::empty();
        doc.ensure_services();
        let ws = doc.workspace().expect("workspace");

        let p0 = doc.dom.insert(
            ws,
            rbx_dom_weak::InstanceBuilder::new("Part")
                .with_name("Root")
                .with_property("CFrame", Variant::CFrame(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }.to_cframe())),
        );
        let p1 = doc.dom.insert(
            ws,
            rbx_dom_weak::InstanceBuilder::new("Part")
                .with_name("Limb")
                .with_property("CFrame", Variant::CFrame(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }.to_cframe())),
        );
        let motor = doc.dom.insert(
            p0,
            rbx_dom_weak::InstanceBuilder::new("Motor6D")
                .with_name("Hip")
                .with_property("Part0", Variant::Ref(p0))
                .with_property("Part1", Variant::Ref(p1))
                .with_property("C0", Variant::CFrame(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }.to_cframe()))
                .with_property("C1", Variant::CFrame(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }.to_cframe())),
        );
        let bone = doc.dom.insert(
            p0,
            rbx_dom_weak::InstanceBuilder::new("Bone")
                .with_name("SpineBone"),
        );

        let mut sync = EditSync::default();
        let _ = sync.take(&mut doc);

        // Mutating Motor6D.Transform and Bone.Transform must NOT dirty the document,
        // while Motor6D.Transform still solves Part1.CFrame for the Edit viewport.
        let posed = Xform { pos: Vec3::new(0.0, 2.5, 0.0), rot: Mat3::IDENTITY };
        if let Some(inst) = doc.dom.get_by_ref_mut(motor) {
            inst.properties.insert(ustr("Transform"), Variant::CFrame(posed.to_cframe()));
        }
        doc.mark_prop(motor, ustr("Transform"));
        doc.mark_prop(bone, ustr("Transform"));

        assert!(
            !sync.after_frame(&mut doc),
            "Motor6D.Transform and Bone.Transform must not mark document touched"
        );

        let Some(Variant::CFrame(p1_cf)) = doc.prop(p1, "CFrame") else {
            panic!("Part1 CFrame missing");
        };
        let p1_after = Xform::from_cframe(&p1_cf);
        assert!(
            (p1_after.pos - posed.pos).length() < 1e-4,
            "Motor6D.Transform should still solve Part1.CFrame: got {:?}, expected {:?}",
            p1_after.pos,
            posed.pos
        );

        // Persistent properties on Motor6D and Bone must still dirty the document.
        doc.mark_prop(motor, ustr("C0"));
        assert!(sync.after_frame(&mut doc), "Motor6D.C0 should mark touched");

        doc.mark_prop(bone, ustr("CFrame"));
        assert!(sync.after_frame(&mut doc), "Bone.CFrame should mark touched");
    }
}
