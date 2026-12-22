//! BasePart physics (mass, assemblies, network ownership, impulses), Model
//! (ScaleTo, identity orientation, persistent players), WorldRoot
//! (ArePartsTouchingOthers, IsRegion3Empty) and Workspace members, as
//! Studio 0.705 does them (measured in an offline Studio; numbers in
//! checks/parity/world.md).
//!
//! Mass: PhysicalProperties density (CustomPhysicalProperties, else the
//! material's) × the shape's volume (Ball: the smallest side is the
//! diameter; Cylinder: X long, min(Y, Z) across; Wedge ½, CornerWedge ⅓ of
//! the box; MeshParts / unions their box), each side at least 0.05 stud. A
//! Massless part weighs nothing unless it is its assembly's root.
//! Assemblies: parts joined by enabled rigid joints (JointInstances other
//! than the Rotate* / VelocityMotor hinges, WeldConstraints) under
//! Workspace. Root: an anchored part is its own root (and every unanchored
//! part joined to one takes the first anchored part); otherwise
//! Massless=false first, then RootPriority, then a part named
//! HumanoidRootPart, then the largest volume (ties: the longest side).
//! Inertia is the shape's (box for wedges) about the assembly's centre of
//! mass; AngularAccelerationToTorque = I·α + ω×(I·ω), as Studio returns.
//!
//! Network ownership: no clients own anything in a Run session; the API
//! keeps Studio's checks and messages, remembers SetNetworkOwner /
//! SetNetworkOwnershipAuto per assembly, and a player's character answers
//! its player under automatic ownership; loose assemblies go to the closest
//! player within its simulation radius (`auto_owner`).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};

use glam::{Mat3, Vec3};
use mlua::{Lua, MultiValue, Value};
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::ustr;

use super::util::*;
use rustudio_core::doc::{self, Document};
use crate::ltypes::*;
use rustudio_core::math::Xform;
use crate::runtime::*;

// ------------------------------------------------------------- assemblies

/// What one joint or constraint under Workspace adds to the graph, kept so
/// a change to it can be undone without walking the workspace.
#[derive(Default, Clone, PartialEq, Debug)]
struct JointRec {
    /// The parts it is listed under in `joints` (GetJoints), in push order.
    named: Vec<Ref>,
    /// The attachments a constraint names.
    atts: Vec<Ref>,
    /// The rigid edge it makes.
    edge: Option<(Ref, Ref)>,
}

/// Parts, the rigid joints between them and the assemblies they form. Kept
/// current from the change journal like Studio's assemblies, which follow
/// joint connects and disconnects (only the assemblies a change touches are
/// redone; a full walk of the workspace only when the journal can't say).
#[derive(Default)]
pub struct Graph {
    /// Part → its group (rigidly joined parts).
    group: HashMap<Ref, usize>,
    /// Groups by index (an emptied slot is in `free`).
    groups: Vec<Vec<Ref>>,
    free: Vec<usize>,
    /// Part → parts it is rigidly joined to directly (one entry per joint).
    rigid: HashMap<Ref, Vec<Ref>>,
    /// Part → joints and constraints naming it (GetJoints).
    joints: HashMap<Ref, Vec<Ref>>,
    /// Group → its root and whether it holds an anchored part.
    roots: Vec<(Ref, bool)>,
    /// Joint or constraint under Workspace → what it adds.
    recs: HashMap<Ref, JointRec>,
    /// Attachment → the constraints naming it (moving one moves the constraint).
    att: HashMap<Ref, Vec<Ref>>,
    /// Part → the joint its place in its assembly's member order came from
    /// when last keyed (`MemberKeys`).
    best: HashMap<Ref, Ref>,
}

fn rigid_joint(class: &str) -> bool {
    class == "WeldConstraint"
        || doc::is_a(class, "JointInstance")
            && !matches!(class, "Rotate" | "RotateP" | "RotateV" | "VelocityMotor")
}

fn anchored(d: &Document, r: Ref) -> bool {
    boolp(d, r, "Anchored", false) || d.class_of(r).is_some_and(|c| c == "Terrain")
}

/// 0 other, 1 part, 2 joint, 3 constraint.
fn kind_of(class: &str) -> u8 {
    if doc::is_a(class, "BasePart") {
        1
    } else if rigid_joint(class) || doc::is_a(class, "JointInstance") {
        2
    } else if doc::is_a(class, "Constraint") && class != "NoCollisionConstraint" {
        3
    } else {
        0
    }
}

/// What joint `r` (of `kind` 2 or 3, under `ws`) adds as the document has it now.
fn joint_rec(d: &Document, ws: Ref, r: Ref, kind: u8, class: &str) -> JointRec {
    let mut rec = JointRec::default();
    let pair = if kind == 2 {
        (refp(d, r, "Part0"), refp(d, r, "Part1"))
    } else {
        for k in ["Attachment0", "Attachment1"] {
            if let Some(a) = refp(d, r, k) {
                rec.atts.push(a);
            }
        }
        let pp = |k: &str| refp(d, r, k).and_then(|a| d.dom.get_by_ref(a)).map(|a| a.parent());
        (pp("Attachment0"), pp("Attachment1"))
    };
    for p in [pair.0, pair.1].into_iter().flatten() {
        if is_part(d, p) {
            rec.named.push(p);
        }
    }
    if let (Some(a), Some(b)) = pair {
        // A kinematic AnimationConstraint (the avatar joint upgrade's rig
        // joint) holds its parts rigidly, like a Motor6D: Studio reports
        // one 14.2551 assembly rooted at the HumanoidRootPart.
        let kinematic_ac = class == "AnimationConstraint"
            && boolp(d, r, "IsKinematic", true);
        if a != b
            && (rigid_joint(class) || kinematic_ac)
            && boolp(d, r, "Enabled", true)
            && is_part(d, a)
            && is_part(d, b)
            && d.is_ancestor(ws, a)
            && d.is_ancestor(ws, b)
        {
            rec.edge = Some((a, b));
        }
    }
    rec
}

fn remove_one(map: &mut HashMap<Ref, Vec<Ref>>, k: Ref, v: Ref) {
    if let Some(list) = map.get_mut(&k) {
        if let Some(i) = list.iter().position(|x| *x == v) {
            list.remove(i);
        }
        if list.is_empty() {
            map.remove(&k);
        }
    }
}

/// Where `r` comes in `descendants_of` (breadth first, children in order):
/// its depth, then its path of child positions. `at` remembers each
/// visited parent's child positions: an assembly of a big model's parts
/// asks about the same parents for every joint, and a scan of a parent
/// with thousands of children per joint made re-sorting such an assembly
/// quadratic (a welded map arriving in pieces).
fn bfs_key(d: &Document, r: Ref, at: &mut ChildPositions) -> (usize, Vec<u32>) {
    let mut path = Vec::new();
    let mut cur = r;
    while let Some(i) = d.dom.get_by_ref(cur) {
        let parent = i.parent();
        let Some(p) = d.dom.get_by_ref(parent) else { break };
        if at.parents.insert(parent) {
            at.pos.extend(p.children().iter().enumerate().map(|(k, c)| (*c, k as u32)));
        }
        path.push(at.pos.get(&cur).copied().unwrap_or(0));
        cur = parent;
    }
    path.reverse();
    (path.len(), path)
}

/// Child positions of the parents `bfs_key` has seen (one document state).
#[derive(Default)]
struct ChildPositions {
    parents: rustc_hash::FxHashSet<Ref>,
    pos: rustc_hash::FxHashMap<Ref, u32>,
}

/// A part's place in a full build's member order: its first rigid joint's
/// `bfs_key`, then 0 as that joint's Part0, 1 as its Part1.
type MemberKey = ((usize, Vec<u32>), u8);

/// `MemberKey`s, each joint's and part's key worked out once (one
/// document state).
#[derive(Default)]
struct MemberKeys {
    joints: HashMap<Ref, (usize, Vec<u32>)>,
    /// Parts keyed by `cached`, and the joint each key came from.
    parts: HashMap<Ref, Option<(MemberKey, Ref)>>,
    at: ChildPositions,
}

impl MemberKeys {
    /// `p`'s key from joint `j` (None: `j` makes no rigid edge with `p`).
    fn joint_key(&mut self, g: &Graph, d: &Document, j: Ref, p: Ref) -> Option<MemberKey> {
        let (a, b) = g.recs.get(&j).and_then(|r| r.edge)?;
        let side = if a == p { 0 } else if b == p { 1 } else { return None };
        let at = &mut self.at;
        Some((self.joints.entry(j).or_insert_with(|| bfs_key(d, j, at)).clone(), side))
    }

    /// `p`'s key and the joint it comes from, from all of `p`'s joints.
    fn of(&mut self, g: &Graph, d: &Document, p: Ref) -> Option<(MemberKey, Ref)> {
        let mut best: Option<(MemberKey, Ref)> = None;
        for &j in g.joints.get(&p).into_iter().flatten() {
            let Some(k) = self.joint_key(g, d, j, p) else { continue };
            if best.as_ref().is_none_or(|(bk, _)| k < *bk) {
                best = Some((k, j));
            }
        }
        best
    }

    /// `p`'s key after an edit that added joints and took none away (`dj`:
    /// the joints the edit touched): the better of its last key's joint's
    /// (when that one didn't change: the others kept their order behind it)
    /// and its changed joints', else from all of its joints. A part with
    /// many joints (a map's every part welded to one base) costs a key or
    /// two, not one per weld. Also whether the joint it comes from changed
    /// (its place in the order may have).
    fn updated(&mut self, g: &Graph, d: &Document, p: Ref, dj: &HashSet<Ref>) -> (Option<(MemberKey, Ref)>, bool) {
        let last = g.best.get(&p).copied().filter(|j| !dj.contains(j));
        if let Some(k) = self.parts.get(&p) {
            return (k.clone(), k.as_ref().map(|k| k.1) != last);
        }
        let (k, moved) = match last.and_then(|j| Some((self.joint_key(g, d, j, p)?, j))) {
            Some(mut best) => {
                for &j in g.joints.get(&p).into_iter().flatten().filter(|j| dj.contains(*j)) {
                    if let Some(k) = self.joint_key(g, d, j, p).filter(|k| *k < best.0) {
                        best = (k, j);
                    }
                }
                let moved = Some(best.1) != last;
                (Some(best), moved)
            }
            None => (self.of(g, d, p), true),
        };
        self.parts.insert(p, k.clone());
        (k, moved)
    }

    fn cached(&mut self, g: &Graph, d: &Document, p: Ref, dj: &HashSet<Ref>) -> Option<(MemberKey, Ref)> {
        self.updated(g, d, p, dj).0
    }
}

fn build(d: &Document) -> Graph {
    let _b = rustudio_core::bench::scope("joint_graph");
    let mut g = Graph::default();
    let Some(ws) = d.workspace() else { return g };
    // Per class (classes repeat; is_a interns its names).
    let mut kinds: rustc_hash::FxHashMap<rbx_dom_weak::Ustr, u8> = Default::default();
    let mut edges: Vec<(Ref, Ref)> = Vec::new();
    for inst in d.dom.descendants_of(ws) {
        let class = inst.class;
        let kind = *kinds.entry(class).or_insert_with(|| kind_of(class.as_str()));
        if kind < 2 {
            continue;
        }
        let r = inst.referent();
        let rec = joint_rec(d, ws, r, kind, class.as_str());
        if let Some((a, b)) = rec.edge {
            g.best.entry(a).or_insert(r);
            g.best.entry(b).or_insert(r);
            edges.push((a, b));
        }
        g.add_rec(r, rec);
    }
    // Union-find over the rigid edges. Parts no rigid joint names are
    // single-part assemblies: the lookups' fallback, so they get no entry.
    let mut parts: Vec<Ref> = Vec::new();
    let mut idx: HashMap<Ref, usize> = HashMap::new();
    let mut id_of = |r: Ref, parts: &mut Vec<Ref>| {
        *idx.entry(r).or_insert_with(|| {
            parts.push(r);
            parts.len() - 1
        })
    };
    let edges: Vec<(usize, usize)> = edges.into_iter().map(|(a, b)| (id_of(a, &mut parts), id_of(b, &mut parts))).collect();
    let mut up: Vec<usize> = (0..parts.len()).collect();
    fn find(up: &mut [usize], mut i: usize) -> usize {
        while up[i] != i {
            up[i] = up[up[i]];
            i = up[i];
        }
        i
    }
    for (ia, ib) in edges {
        let (ra, rb) = (find(&mut up, ia), find(&mut up, ib));
        if ra != rb {
            up[ra] = rb;
        }
    }
    let mut slot: HashMap<usize, usize> = HashMap::new();
    for (i, r) in parts.iter().enumerate() {
        let root = find(&mut up, i);
        let gi = *slot.entry(root).or_insert_with(|| {
            g.groups.push(Vec::new());
            g.groups.len() - 1
        });
        g.groups[gi].push(*r);
        g.group.insert(*r, gi);
    }
    for members in &g.groups {
        g.roots.push(pick_root(d, members));
    }
    g
}

fn pick_root(d: &Document, members: &[Ref]) -> (Ref, bool) {
    if let Some(a) = members.iter().find(|r| anchored(d, **r)) {
        return (*a, true);
    }
    let key = |r: Ref| {
        let s = v3p(d, r, "Size").unwrap_or(Vec3::ONE);
        let hrp = d.dom.get_by_ref(r).is_some_and(|i| i.name == "HumanoidRootPart");
        (
            !boolp(d, r, "Massless", false),
            rustudio_render::scene::f32_of(d.prop(r, "RootPriority")).unwrap_or(0.0) as i32,
            hrp,
            s.x * s.y * s.z,
            s.max_element(),
        )
    };
    let mut best = members[0];
    let mut bk = key(best);
    for r in &members[1..] {
        let k = key(*r);
        let better = (k.0, k.1, k.2) > (bk.0, bk.1, bk.2)
            || (k.0, k.1, k.2) == (bk.0, bk.1, bk.2)
                && (k.3 > bk.3 + 1e-6 || (k.3 - bk.3).abs() <= 1e-6 && k.4 > bk.4);
        if better {
            best = *r;
            bk = k;
        }
    }
    (best, false)
}

thread_local! {
    /// Document id → its joint graph (server and client documents share a thread).
    static GRAPHS: RefCell<Vec<(u64, Graph)>> = const { RefCell::new(Vec::new()) };
}

/// Properties that change which parts are joined, or which part is a root.
fn structural_prop(name: &str) -> bool {
    matches!(
        name,
        "Part0" | "Part1" | "Attachment0" | "Attachment1" | "Enabled" | "Anchored" | "Massless" | "RootPriority" | "Parent"
    )
}

impl Graph {
    fn in_multi(&self, r: Ref) -> bool {
        self.group.get(&r).is_some_and(|gi| self.groups[*gi].len() > 1)
    }

    fn add_rec(&mut self, r: Ref, rec: JointRec) {
        for p in &rec.named {
            self.joints.entry(*p).or_default().push(r);
        }
        for a in &rec.atts {
            self.att.entry(*a).or_default().push(r);
        }
        if let Some((a, b)) = rec.edge {
            self.rigid.entry(a).or_default().push(b);
            self.rigid.entry(b).or_default().push(a);
        }
        self.recs.insert(r, rec);
    }

    fn remove_rec(&mut self, r: Ref) -> Option<JointRec> {
        let rec = self.recs.remove(&r)?;
        for p in &rec.named {
            remove_one(&mut self.joints, *p, r);
        }
        for a in &rec.atts {
            remove_one(&mut self.att, *a, r);
        }
        if let Some((a, b)) = rec.edge {
            remove_one(&mut self.rigid, a, b);
            remove_one(&mut self.rigid, b, a);
        }
        Some(rec)
    }

    /// Notes what a change to `x` can affect: joints to look at again, parts
    /// whose assembly (or its root) to redo.
    fn touch(&self, d: &Document, x: Ref, dj: &mut HashSet<Ref>, dp: &mut HashSet<Ref>) {
        if self.recs.contains_key(&x) || d.class_of(x).is_some_and(|c| joint_class(c.as_str())) {
            dj.insert(x);
        }
        if let Some(js) = self.att.get(&x) {
            dj.extend(js.iter().copied());
        }
        if let Some(js) = self.joints.get(&x) {
            dj.extend(js.iter().copied());
            dp.insert(x);
        }
        if self.group.contains_key(&x) {
            dp.insert(x);
        }
    }

    /// Brings the graph up to date with journal marks: only the joints they
    /// touch are read again, only the assemblies those change are redone.
    fn update(&mut self, d: &Document, marks: &[doc::Mark]) {
        let mut dj: HashSet<Ref> = HashSet::new();
        let mut dp: HashSet<Ref> = HashSet::new();
        for m in marks {
            match *m {
                doc::Mark::Prop(r, name) => {
                    let n = name.as_str();
                    if structural_prop(n) {
                        self.touch(d, r, &mut dj, &mut dp);
                    } else if matches!(n, "Size" | "Name") && self.in_multi(r) {
                        // the root pick weighs these among joined parts
                        dp.insert(r);
                    }
                }
                doc::Mark::Tree(r) => {
                    self.touch(d, r, &mut dj, &mut dp);
                    for x in d.subtree(r) {
                        self.touch(d, x, &mut dj, &mut dp);
                    }
                }
            }
        }
        if dj.is_empty() && dp.is_empty() {
            return;
        }
        let _b = rustudio_core::bench::scope("joint_graph_update");
        let ws = d.workspace();
        // Rigid edges that went away (assemblies may split: redone whole)
        // and edges new to the graph (assemblies only merge: `merge_in`).
        let mut removed = false;
        let mut added: Vec<(Ref, Ref)> = Vec::new();
        let same = |x: Option<(Ref, Ref)>, y: Option<(Ref, Ref)>| match (x, y) {
            (Some((a, b)), Some((c, e))) => (a, b) == (c, e) || (a, b) == (e, c),
            (None, None) => true,
            _ => false,
        };
        for &j in &dj {
            let old = self.remove_rec(j).and_then(|old| old.edge);
            if let Some((a, b)) = old {
                dp.insert(a);
                dp.insert(b);
            }
            let mut new = None;
            if let (Some(ws), Some(inst)) = (ws, d.dom.get_by_ref(j)) {
                let kind = kind_of(inst.class.as_str());
                if kind >= 2 && d.is_ancestor(ws, j) {
                    let rec = joint_rec(d, ws, j, kind, inst.class.as_str());
                    new = rec.edge;
                    if let Some((a, b)) = rec.edge {
                        dp.insert(a);
                        dp.insert(b);
                    }
                    self.add_rec(j, rec);
                }
            }
            if !same(old, new) {
                removed |= old.is_some();
                added.extend(new);
            }
        }
        if removed {
            self.regroup(d, dp);
        } else {
            self.merge_in(d, dp, &dj, &added);
        }
    }

    /// Redoes the assemblies of `dp`'s parts (and any its joints now reach).
    fn regroup(&mut self, d: &Document, dp: HashSet<Ref>) {
        let mut todo: Vec<Ref> = Vec::new();
        let mut queued: HashSet<Ref> = HashSet::new();
        for p in dp {
            self.dissolve(p, &mut todo, &mut queued);
            if queued.insert(p) {
                todo.push(p);
            }
        }
        let mut done: HashSet<Ref> = HashSet::new();
        let mut i = 0;
        while i < todo.len() {
            let start = todo[i];
            i += 1;
            if done.contains(&start) || !self.rigid.contains_key(&start) {
                continue;
            }
            let mut comp = vec![start];
            done.insert(start);
            let mut k = 0;
            while k < comp.len() {
                let p = comp[k];
                k += 1;
                let next: Vec<Ref> = self.rigid.get(&p).cloned().unwrap_or_default();
                for q in next {
                    // (a part whose assembly wasn't marked joins this one now)
                    self.dissolve(q, &mut todo, &mut queued);
                    if done.insert(q) {
                        comp.push(q);
                    }
                }
            }
            self.sort_members(d, &mut comp);
            let gi = match self.free.pop() {
                Some(gi) => gi,
                None => {
                    self.groups.push(Vec::new());
                    self.roots.push((Ref::none(), false));
                    self.groups.len() - 1
                }
            };
            for p in &comp {
                self.group.insert(*p, gi);
            }
            self.roots[gi] = pick_root(d, &comp);
            self.groups[gi] = comp;
        }
    }

    /// Takes `p`'s assembly apart, queueing its parts to be grouped again.
    fn dissolve(&mut self, p: Ref, todo: &mut Vec<Ref>, queued: &mut HashSet<Ref>) {
        let Some(gi) = self.group.remove(&p) else { return };
        let members = std::mem::take(&mut self.groups[gi]);
        self.roots[gi] = (Ref::none(), false);
        self.free.push(gi);
        for m in members {
            self.group.remove(&m);
            self.best.remove(&m);
            if queued.insert(m) {
                todo.push(m);
            }
        }
    }

    /// Orders an assembly's parts as a full build lists them (the root pick
    /// keeps the first of equals): by the first rigid joint naming each, in
    /// `descendants_of` order, Part0 before Part1.
    fn sort_members(&mut self, d: &Document, comp: &mut [Ref]) {
        let mut keys = MemberKeys::default();
        let mut keyed: Vec<(Option<(MemberKey, Ref)>, Ref)> = comp.iter().map(|p| (keys.of(self, d, *p), *p)).collect();
        keyed.sort_by(|a, b| a.0.as_ref().map(|k| &k.0).cmp(&b.0.as_ref().map(|k| &k.0)));
        for (slot, (k, p)) in comp.iter_mut().zip(keyed) {
            *slot = p;
            if let Some((_, j)) = k {
                self.best.insert(p, j);
            }
        }
    }

    /// Regroups after joints were only added (no rigid edge went away), the
    /// case of a model streaming in or being built: assemblies can only
    /// merge. The biggest one touched keeps its ordered members and the
    /// rest (new parts, smaller assemblies, `dp`'s parts, whose order may
    /// have changed) are keyed and slotted in, instead of re-sorting the
    /// whole assembly for each piece (a part welded into a map of
    /// thousands re-sorted all of them). The members' relative order
    /// survives other edits: inserting or removing an instance shifts its
    /// later siblings alike, and anything that moves a joint marks it, so
    /// its parts are in `dp`.
    fn merge_in(&mut self, d: &Document, dp: HashSet<Ref>, dj: &HashSet<Ref>, added: &[(Ref, Ref)]) {
        #[derive(Clone, Copy, PartialEq, Eq, Hash)]
        enum Unit {
            Group(usize),
            Part(Ref),
        }
        let unit = |g: &Graph, p: Ref| g.group.get(&p).map_or(Unit::Part(p), |gi| Unit::Group(*gi));
        fn find(up: &mut HashMap<Unit, Unit>, u: Unit) -> Unit {
            let mut r = *up.entry(u).or_insert(u);
            while let Some(&n) = up.get(&r).filter(|n| **n != r) {
                r = n;
            }
            up.insert(u, r);
            r
        }
        let mut up: HashMap<Unit, Unit> = HashMap::new();
        for &(a, b) in added {
            let (ra, rb) = (find(&mut up, unit(self, a)), find(&mut up, unit(self, b)));
            if ra != rb {
                up.insert(ra, rb);
            }
        }
        for &p in &dp {
            if self.rigid.contains_key(&p) {
                find(&mut up, unit(self, p));
            }
        }
        let mut comps: HashMap<Unit, Vec<Unit>> = HashMap::new();
        for u in up.keys().copied().collect::<Vec<_>>() {
            let root = find(&mut up, u);
            comps.entry(root).or_default().push(u);
        }
        let mut keys = MemberKeys::default();
        for units in comps.into_values() {
            let big = units
                .iter()
                .filter_map(|u| match u {
                    Unit::Group(gi) => Some(*gi),
                    Unit::Part(_) => None,
                })
                .max_by_key(|gi| self.groups[*gi].len());
            let mut base = big.map(|gi| std::mem::take(&mut self.groups[gi])).unwrap_or_default();
            let mut inserts: Vec<Ref> = Vec::new();
            for u in &units {
                match *u {
                    Unit::Group(gi) if Some(gi) != big => {
                        inserts.append(&mut self.groups[gi]);
                        self.roots[gi] = (Ref::none(), false);
                        self.free.push(gi);
                    }
                    Unit::Group(_) => {}
                    Unit::Part(p) => inserts.push(p),
                }
            }
            // `dp`'s parts in it: out, when their place may have changed.
            let mut keyed: Vec<(Option<(MemberKey, Ref)>, Ref)> = Vec::new();
            if big.is_some() {
                let mut out: HashSet<Ref> = HashSet::new();
                for &p in &dp {
                    if big.is_some_and(|gi| self.group.get(&p) == Some(&gi)) {
                        let (k, moved) = keys.updated(self, d, p, dj);
                        if moved {
                            out.insert(p);
                            keyed.push((k, p));
                        }
                    }
                }
                if !out.is_empty() {
                    base.retain(|p| !out.contains(p));
                }
            }
            for p in inserts {
                keyed.push((keys.cached(self, d, p, dj), p));
            }
            let members = if keyed.len() * 8 > base.len() {
                // (much of it new: one sort)
                base.extend(keyed.into_iter().map(|(_, p)| p));
                self.sort_members(d, &mut base);
                base
            } else {
                keyed.sort_by(|a, b| a.0.as_ref().map(|k| &k.0).cmp(&b.0.as_ref().map(|k| &k.0)));
                for (k, p) in keyed {
                    let key = k.as_ref().map(|k| &k.0);
                    let at = base.partition_point(|m| keys.cached(self, d, *m, dj).as_ref().map(|k| &k.0) <= key);
                    base.insert(at, p);
                    if let Some((_, j)) = k {
                        self.best.insert(p, j);
                    }
                }
                base
            };
            let gi = big.unwrap_or_else(|| match self.free.pop() {
                Some(gi) => gi,
                None => {
                    self.groups.push(Vec::new());
                    self.roots.push((Ref::none(), false));
                    self.groups.len() - 1
                }
            });
            for p in &members {
                self.group.insert(*p, gi);
            }
            self.roots[gi] = pick_root(d, &members);
            self.groups[gi] = members;
        }
        // (parts keyed on the way, the base's hub included: next time one key)
        for (p, k) in keys.parts {
            if let Some((_, j)) = k {
                self.best.insert(p, j);
            }
        }
    }

    /// RUSTUDIO_GRAPH_CHECK: differences from a full build (empty = same).
    fn diff(&self, other: &Graph) -> Vec<String> {
        let mut out = Vec::new();
        let norm = |g: &Graph| {
            let mut v: Vec<(Vec<Ref>, Ref, bool)> = g
                .groups
                .iter()
                .zip(&g.roots)
                .filter(|(m, _)| !m.is_empty())
                .map(|(m, r)| (m.clone(), r.0, r.1))
                .collect();
            v.sort_by_key(|x| x.0.first().map(|r| r.to_string()));
            v
        };
        let (a, b) = (norm(self), norm(other));
        if a != b {
            out.push(format!("groups: {} vs {} (incremental vs full)", a.len(), b.len()));
            for x in a.iter().filter(|x| !b.contains(x)).take(3) {
                out.push(format!("  only incremental: {x:?}"));
            }
            for x in b.iter().filter(|x| !a.contains(x)).take(3) {
                out.push(format!("  only full: {x:?}"));
            }
        }
        let sorted = |m: &HashMap<Ref, Vec<Ref>>| {
            let mut v: Vec<(Ref, Vec<Ref>)> = m.iter().map(|(k, v)| {
                let mut v = v.clone();
                v.sort_by_key(|r| r.to_string());
                (*k, v)
            }).collect();
            v.sort_by_key(|x| x.0.to_string());
            v
        };
        for (gi, members) in self.groups.iter().enumerate() {
            if members.is_empty() != self.free.contains(&gi)
                || members.iter().any(|p| self.group.get(p) != Some(&gi))
            {
                out.push(format!("inconsistent assembly slot {gi}"));
            }
        }
        if self.group.len() != self.groups.iter().map(Vec::len).sum::<usize>() {
            out.push("assembly member index differs".into());
        }
        if self.best != other.best {
            out.push("first rigid joint differs".into());
        }
        if sorted(&self.joints) != sorted(&other.joints) {
            out.push("joints differ".into());
        }
        if sorted(&self.rigid) != sorted(&other.rigid) {
            out.push("rigid differs".into());
        }
        if sorted(&self.att) != sorted(&other.att) {
            out.push("attachments differ".into());
        }
        out
    }
}

fn joint_class(class: &str) -> bool {
    doc::is_a(class, "JointInstance")
        || class == "WeldConstraint"
        || (doc::is_a(class, "Constraint") && class != "NoCollisionConstraint")
}

/// Runs `f` on the joint graph of `d`, kept current from the document's
/// change journal (built in full only the first time, or when the journal
/// can't say what changed).
pub fn with_graph<R>(d: &Document, f: impl FnOnce(&Graph) -> R) -> R {
    GRAPHS.with(|gs| {
        let mut gs = gs.borrow_mut();
        let marks = d.graph_marks();
        let i = match gs.iter().position(|(id, _)| *id == d.id) {
            Some(i) => {
                match &marks {
                    doc::Marks::All => gs[i].1 = build(d),
                    doc::Marks::Some(m) if m.is_empty() => {}
                    doc::Marks::Some(m) => {
                        gs[i].1.update(d, m);
                        if graph_check() {
                            let full = build(d);
                            let diff = gs[i].1.diff(&full);
                            if !diff.is_empty() {
                                eprintln!("GRAPH_CHECK mismatch after {} marks: {}", m.len(), diff.join("\n"));
                            }
                        }
                    }
                }
                i
            }
            None => {
                if gs.len() >= 4 {
                    gs.remove(0);
                }
                gs.push((d.id, build(d)));
                gs.len() - 1
            }
        };
        f(&gs[i].1)
    })
}

/// RUSTUDIO_GRAPH_CHECK=1: compare every incremental update with a full build.
fn graph_check() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUSTUDIO_GRAPH_CHECK").is_some())
}

impl Graph {
    /// The parts rigidly joined with `r` (itself included).
    pub fn assembly(&self, r: Ref) -> Vec<Ref> {
        match self.group.get(&r) {
            Some(gi) => self.groups[*gi].clone(),
            None => vec![r],
        }
    }
    pub(crate) fn ungrounded_assemblies(&self) -> impl Iterator<Item = &[Ref]> {
        self.groups
            .iter()
            .zip(&self.roots)
            .filter(|(members, (_, grounded))| !grounded && members.len() > 1)
            .map(|(members, _)| members.as_slice())
    }

    pub fn root(&self, d: &Document, r: Ref) -> Ref {
        if anchored(d, r) {
            return r;
        }
        self.group.get(&r).map(|gi| self.roots[*gi].0).unwrap_or(r)
    }
    pub fn grounded(&self, d: &Document, r: Ref) -> bool {
        anchored(d, r) || self.group.get(&r).is_some_and(|gi| self.roots[*gi].1)
    }
    pub fn joints_of(&self, r: Ref) -> Vec<Ref> {
        self.joints.get(&r).cloned().unwrap_or_default()
    }

    /// The other parts a script's CFrame write on `r` carries along: `r`'s
    /// assembly as Studio 0.748 keeps it during Play (measured with
    /// execute_luau on a client, tools/parity_probe/assembly_move):
    /// enabled rigid joints under Workspace join parts, a joint between
    /// two Anchored parts does not (each Anchored part roots its own
    /// assembly), and moving a non-root part moves the Anchored root too.
    /// An unanchored part joined to two Anchored parts stays with the other
    /// one, so a group holding a second Anchored part carries nothing.
    pub fn carried_by_move(&self, d: &Document, r: Ref) -> Vec<Ref> {
        if !self.rigid.contains_key(&r) {
            return Vec::new();
        }
        let mut seen: rustc_hash::FxHashSet<Ref> = Default::default();
        seen.insert(r);
        let mut queue = vec![r];
        let mut out = Vec::new();
        let mut anchors = usize::from(anchored(d, r));
        while let Some(p) = queue.pop() {
            let pa = anchored(d, p);
            for &q in self.rigid.get(&p).map(Vec::as_slice).unwrap_or(&[]) {
                if seen.contains(&q) {
                    continue;
                }
                let qa = anchored(d, q);
                if pa && qa {
                    continue;
                }
                seen.insert(q);
                if qa {
                    anchors += 1;
                    if anchors > 1 {
                        return Vec::new();
                    }
                }
                out.push(q);
                queue.push(q);
            }
        }
        out
    }
}

/// Offset-bearing rigid joints whose pose changes synchronously in Play.
pub(crate) fn poses_immediately(class: &str) -> bool {
    rigid_joint(class) && doc::is_a(class, "JointInstance")
}

#[derive(Clone, Copy)]
enum JointPoseEdit {
    Activate,
    C0(Xform),
    C1(Xform),
}

/// Pose the affected side of an assembly, keeping the root fixed. A newly
/// active joint supplies its stored rest offset. An offset edit replaces just
/// that factor in the current pose, preserving the motor's last stepped pose.
///
/// `arrived`: the parts of a replicated subtree entering the Workspace
/// (`EnterPose::Replicated`). The sender posed them already; what may still
/// move is the new parts against the client's own (its character a hand
/// holds an accessory to). The walk then starts at the assembly's parts
/// that were there before (`arrival_seeds`) and goes through the arrived
/// ones only: a welded map streaming in walked the whole map for every
/// piece (test `chained_welded_map_poses_only_the_arriving_pieces`).
fn joint_pose_moves(
    d: &Document,
    g: &Graph,
    edits: &HashMap<Ref, JointPoseEdit>,
    arrived: Option<&HashSet<Ref>>,
) -> Vec<(Ref, Xform)> {
    let mut posed = HashSet::new();
    let mut writes = Vec::new();
    for joint in edits.keys() {
        let Some((a, b)) = g.recs.get(joint).and_then(|rec| rec.edge) else { continue };
        if posed.contains(&a) || posed.contains(&b) || anchored(d, a) && anchored(d, b) {
            continue;
        }
        if let Some(seeds) = arrived.and_then(|t| arrival_seeds(d, g, edits, t, a)) {
            pose_walk(d, g, edits, seeds, arrived, &mut posed, &mut writes);
            continue;
        }
        let members = g.assembly(a);
        let mut roots: Vec<_> = members.iter().copied().filter(|p| anchored(d, *p)).collect();
        if roots.is_empty() {
            roots.push(g.root(d, a));
        } else if roots.len() > 1 {
            let mut at = ChildPositions::default();
            roots.sort_by_cached_key(|p| std::cmp::Reverse(bfs_key(d, *p, &mut at)));
        }
        pose_walk(d, g, edits, roots, None, &mut posed, &mut writes);
    }
    writes
}

/// A single existing boundary part can carry the new parts using its
/// client pose. Multiple boundaries or a new root need the ordinary root
/// walk to preserve precedence when their joint offsets disagree.
fn arrival_seeds(
    d: &Document,
    g: &Graph,
    edits: &HashMap<Ref, JointPoseEdit>,
    arrived: &HashSet<Ref>,
    a: Ref,
) -> Option<Vec<Ref>> {
    let gi = *g.group.get(&a)?;
    let (root, _) = g.roots[gi];
    if arrived.contains(&root) {
        return None;
    }
    // The incoming subtree can include a weld between two old parts.
    // Those edits require the normal pose walk through the assembly.
    if edits.keys().any(|joint| {
        g.recs.get(joint).and_then(|rec| rec.edge).is_some_and(|(p0, p1)| {
            g.group.get(&p0) == Some(&gi) && !arrived.contains(&p0) && !arrived.contains(&p1)
        })
    }) {
        return None;
    }
    let mut boundary = None;
    for &part in arrived.iter().filter(|p| g.group.get(*p) == Some(&gi)) {
        if anchored(d, part) {
            return None;
        }
        for &neighbor in g.rigid.get(&part).into_iter().flatten() {
            if !arrived.contains(&neighbor) {
                if boundary.is_some_and(|previous| previous != neighbor) {
                    return None;
                }
                boundary = Some(neighbor);
            }
        }
    }
    boundary.map(|part| vec![part])
}

/// Breadth-first from `starts` (held where they are) along the rigid
/// joints, posing each part from the one it was reached by; with `only`,
/// into those parts alone (the rest keep their poses).
fn pose_walk(
    d: &Document,
    g: &Graph,
    edits: &HashMap<Ref, JointPoseEdit>,
    starts: Vec<Ref>,
    only: Option<&HashSet<Ref>>,
    posed: &mut HashSet<Ref>,
    writes: &mut Vec<(Ref, Xform)>,
) {
    use rustudio_core::body::joint_frames;
    let mut queue = VecDeque::new();
    for root in starts {
        posed.insert(root);
        if let Some(frame) = xf(d, root, "CFrame") {
            queue.push_back((root, frame, frame));
        }
    }
    let mut walked = 0u64;
    while let Some((part, before, after)) = queue.pop_front() {
        let Some(joints) = g.joints.get(&part) else { continue };
        for j in joints {
            let Some((p0, p1)) = g.recs.get(j).and_then(|rec| rec.edge) else { continue };
            let forward = part == p0;
            let child = if forward { p1 } else { p0 };
            if only.is_some_and(|t| !t.contains(&child)) {
                continue;
            }
            // A leaf (no other rigid joint) carried unchanged by an
            // unedited joint is neither written nor walked on from: a
            // weld into a map of thousands welded to one base walked
            // every one of them per piece.
            if before == after
                && !edits.contains_key(j)
                && g.rigid.get(&child).is_some_and(|n| n.len() == 1)
            {
                continue;
            }
            if !posed.insert(child) {
                continue;
            }
            let Some(child_before) = xf(d, child, "CFrame") else { continue };
            let mut child_after = child_before;
            if let Some((edit, (_, _, c0, c1))) = edits.get(j).zip(joint_frames(d, *j)) {
                let (a, b) = if forward { (before, child_before) } else { (child_before, before) };
                let relative = |a: Xform, b: Xform| Xform {
                    pos: a.rot.transpose() * (b.pos - a.pos),
                    rot: a.rot.transpose() * b.rot,
                };
                let offset = match edit {
                    JointPoseEdit::Activate => cf_mul(&c0, &cf_inv(&c1)),
                    JointPoseEdit::C0(old) => cf_mul(&cf_mul(&c0, &cf_inv(old)), &relative(a, b)),
                    JointPoseEdit::C1(old) => cf_mul(&relative(a, b), &cf_mul(old, &cf_inv(&c1))),
                };
                child_after = cf_mul(&after, &if forward { offset } else { cf_inv(&offset) });
            } else if before != after {
                child_after = Xform {
                    pos: after.apply(before.rot.transpose() * (child_before.pos - before.pos)),
                    rot: after.rot * before.rot.transpose() * child_before.rot,
                };
            }
            if child_before != child_after {
                child_after = child_after.orthonormalized();
                writes.push((child, child_after));
            }
            queue.push_back((child, child_before, child_after));
            walked += 1;
        }
    }
    rustudio_core::bench::add("count: jp_walked", walked as f64, 1);
}

pub(crate) fn joint_property_moves(
    d: &Document,
    r: Ref,
    name: &str,
    old: Option<&Variant>,
) -> Vec<(Ref, Xform)> {
    if !in_workspace(d, r) || name == "Anchored" && anchored(d, r) {
        return Vec::new();
    }
    with_graph(d, |g| {
        let edits = if name == "Anchored" {
            if !g.grounded(d, r) {
                return Vec::new();
            }
            let Some(joints) = g.joints.get(&r) else { return Vec::new() };
            joints.iter().filter(|j| d.class_of(**j).is_some_and(|c| poses_immediately(c.as_str())))
                .map(|j| (*j, JointPoseEdit::Activate)).collect()
        } else {
            let edit = match (name, old) {
                ("C0", Some(Variant::CFrame(old))) => JointPoseEdit::C0(Xform::from_cframe(old)),
                ("C1", Some(Variant::CFrame(old))) => JointPoseEdit::C1(Xform::from_cframe(old)),
                _ => JointPoseEdit::Activate,
            };
            HashMap::from([(r, edit)])
        };
        joint_pose_moves(d, g, &edits, None)
    })
}

/// How a subtree entering the Workspace is posed by its joints.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum EnterPose {
    /// A script's or the engine's parenting: the assembly is posed from its roots.
    Full,
    /// Replication brought it (already posed by the sender): only the new
    /// parts are posed, against the parts that were there (`joint_pose_moves`).
    Replicated,
}

pub(crate) fn entering_joint_moves(d: &Document, tree: &[Ref], how: EnterPose) -> Vec<(Ref, Xform)> {
    if !tree.iter().any(|r| d.class_of(*r).is_some_and(|class| {
        doc::is_a(&class, "BasePart") || poses_immediately(class.as_str())
    })) {
        return Vec::new();
    }
    with_graph(d, |g| {
        let mut joints = HashSet::new();
        for &r in tree {
            if g.recs.contains_key(&r) {
                joints.insert(r);
            }
            if let Some(incident) = g.joints.get(&r) {
                joints.extend(incident.iter().copied());
            }
        }
        let edits = joints.into_iter()
            .filter(|j| d.class_of(*j).is_some_and(|c| poses_immediately(c.as_str())))
            .map(|j| (j, JointPoseEdit::Activate))
            .collect();
        let arrived: Option<HashSet<Ref>> = (how == EnterPose::Replicated).then(|| tree.iter().copied().collect());
        joint_pose_moves(d, g, &edits, arrived.as_ref())
    })
}

/// A part's effective mass (0 for a Massless part that isn't the root).
fn eff_mass(d: &Document, g: &Graph, r: Ref) -> f32 {
    if boolp(d, r, "Massless", false) && g.root(d, r) != r && !anchored(d, r) {
        return 0.0;
    }
    rustudio_physics::physics::part_mass(d, r).mass
}

/// Assembly mass, centre of mass (world) and world inertia about it.
pub fn assembly_mass(d: &Document, r: Ref) -> (f32, Vec3, Mat3) {
    with_graph(d, |g| {
        let parts = g.assembly(r);
        let mut m = 0.0;
        let mut c = Vec3::ZERO;
        let mut info = Vec::new();
        for p in &parts {
            let pm = rustudio_physics::physics::part_mass(d, *p);
            let em = eff_mass(d, g, *p);
            let x = xf(d, *p, "CFrame").unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
            let wc = x.apply(pm.com);
            m += em;
            c += wc * em;
            info.push((em, pm, x, wc));
        }
        let com = if m > 0.0 {
            c / m
        } else {
            xf(d, r, "CFrame").map(|x| x.pos).unwrap_or(Vec3::ZERO)
        };
        let mut i = Mat3::ZERO;
        for (em, pm, x, wc) in info {
            if em <= 0.0 || pm.mass <= 0.0 {
                continue;
            }
            let k = em / pm.mass;
            let local = x.rot * Mat3::from_diagonal(pm.inertia * k) * x.rot.transpose();
            let o = wc - com;
            let shift = (Mat3::IDENTITY * o.length_squared()) - outer(o, o);
            i += local + shift * em;
        }
        (m, com, i)
    })
}

fn outer(a: Vec3, b: Vec3) -> Mat3 {
    Mat3::from_cols(a * b.x, a * b.y, a * b.z)
}

// ------------------------------------------------------ network ownership

#[derive(Clone, Copy)]
struct Owner {
    player: Ref,
    auto: bool,
}

thread_local! {
    /// (document id, assembly root) → what SetNetworkOwner* last said.
    static OWNERS: RefCell<HashMap<(u64, Ref), Owner>> = RefCell::new(HashMap::new());
    /// (document id, model) → SetIdentityOrientation's rotation.
    static IDENTITY: RefCell<HashMap<(u64, Ref), Mat3>> = RefCell::new(HashMap::new());
}

/// The assembly roots a script gave to a player with SetNetworkOwner (the
/// client simulates them: physics_humanoid.rs `set_owned_movers`).
pub fn player_owned_roots(doc_id: u64) -> Vec<Ref> {
    if rustudio_core::doc::doc_id_server_authority(doc_id) {
        return Vec::new();
    }
    OWNERS.with(|o| o.borrow().iter().filter(|((d, _), w)| *d == doc_id && !w.auto && w.player.is_some()).map(|((_, r), _)| *r).collect())
}

/// The assembly roots a script gave `player` (SetNetworkOwner(player)).
pub fn player_owned_roots_of(doc_id: u64, player: Ref) -> Vec<Ref> {
    if rustudio_core::doc::doc_id_server_authority(doc_id) {
        return Vec::new();
    }
    OWNERS.with(|o| o.borrow().iter().filter(|((d, _), w)| *d == doc_id && !w.auto && w.player == player).map(|((_, r), _)| *r).collect())
}

/// The assembly roots a script kept on the server with SetNetworkOwner(nil).
pub fn server_owned_roots(doc_id: u64) -> Vec<Ref> {
    OWNERS.with(|o| o.borrow().iter().filter(|((d, _), w)| *d == doc_id && !w.auto && w.player.is_none()).map(|((_, r), _)| *r).collect())
}

const NO_WS: &str = "Can only call Network Ownership API on a part that is descendent of Workspace";
const NO_ANCHORED: &str =
    "Network Ownership API cannot be called on Anchored parts or parts welded to Anchored parts.";
const NO_SERVER_AUTHORITY: &str =
    "Network ownership cannot be modified when Workspace.AuthorityMode is Server";

/// Studio's checks before any ownership call: Err(message).
fn ownership_check(d: &Document, r: Ref) -> Result<Ref, &'static str> {
    if !in_workspace(d, r) {
        return Err(NO_WS);
    }
    with_graph(d, |g| if g.grounded(d, r) { Err(NO_ANCHORED) } else { Ok(g.root(d, r)) })
}

thread_local! {
    /// (document id, player) → the run time it was first seen with a character.
    static JOINED: RefCell<HashMap<(u64, Ref), f64>> = RefCell::new(HashMap::new());
}

/// Automatic ownership (Studio, Play): each player simulates loose
/// assemblies within its SimulationRadius of its character, the closest
/// player winning; the radius grows from 0 after joining to
/// MaximumSimulationRadius (1000). Studio's growth adapts to the client's
/// connection (50 studs reached 16.7 s and 27.5 s after joining in two
/// runs, 100 at 30.8 s, 1000 by 152 s): rustudio grows it 4 studs/s.
fn auto_owner(w: &World, d: &Document, root: Ref) -> Option<Ref> {
    let at = xf(d, root, "CFrame")?.pos;
    let players = d.find_child(d.dom.root_ref(), "Players")?;
    let now = w.time;
    let mut best: Option<(f32, Ref)> = None;
    for p in d.dom.get_by_ref(players)?.children() {
        let Some(c) = refp(d, *p, "Character") else { continue };
        let Some(hrp) = d.dom.get_by_ref(c).and_then(|i| i.children().iter().copied().find(|k| d.dom.get_by_ref(*k).is_some_and(|x| x.name == "HumanoidRootPart"))) else { continue };
        let Some(hx) = xf(d, hrp, "CFrame") else { continue };
        let since = JOINED.with(|j| *j.borrow_mut().entry((d.id, *p)).or_insert(now));
        let radius = ((now - since) * 4.0).min(1000.0) as f32;
        let dist = (hx.pos - at).length();
        if dist <= radius && best.is_none_or(|b| dist < b.0) {
            best = Some((dist, *p));
        }
    }
    best.map(|b| b.1)
}

/// The player whose character holds `r`, if any.
fn character_owner(d: &Document, r: Ref) -> Option<Ref> {
    let players = d.find_child(d.dom.root_ref(), "Players")?;
    for p in d.dom.get_by_ref(players)?.children() {
        if let Some(c) = refp(d, *p, "Character") {
            if d.is_ancestor(c, r) {
                return Some(*p);
            }
        }
    }
    None
}

/// Whether `r` is in a character whose Humanoid is dead. Studio Play (probe
/// T14srv_parts, lane DEATH): GetNetworkOwner on the server is nil for every part
/// of the dead character from the frame its Humanoid dies there (the loose parts
/// are the server's; the client only shows the server's copy from then on).
fn in_dead_character(d: &Document, r: Ref) -> bool {
    let mut m = d.dom.get_by_ref(r).map(|i| i.parent()).unwrap_or_else(Ref::none);
    while let Some(i) = d.dom.get_by_ref(m) {
        if i.class == "Model" {
            let dead = i.children().iter().any(|h| {
                d.dom.get_by_ref(*h).is_some_and(|x| x.class == "Humanoid")
                    && matches!(d.prop(*h, "Health"), Some(Variant::Float32(x)) if x <= 0.0)
            });
            if dead {
                return true;
            }
        }
        m = i.parent();
    }
    false
}

// ------------------------------------------------------------------ hooks

pub fn call(lua: &Lua, name: &str, this: Ref, class: &str, args: &MultiValue) -> Option<mlua::Result<MultiValue>> {
    let part = doc::is_a(class, "BasePart");
    Some(match name {
        "GetMass" if part => {
            let m = {
                let w = world(lua).ok()?;
                let d = w.d();
                with_graph(d, |g| eff_mass(d, g, this))
            };
            one(Value::Number(m as f64))
        }
        "AngularAccelerationToTorque" | "TorqueToAngularAcceleration" if part => {
            (|| {
                let v = vec3_arg(args, 1)?;
                let wv = match arg(args, 2) {
                    Value::Nil => Vec3::ZERO,
                    x => ud::<LVector3>(&x).map(|v| v.0).ok_or_else(|| rt_err("Unable to cast value to Vector3"))?,
                };
                let (grounded, inertia) = {
                    let w = world(lua)?;
                    let d = w.d();
                    (with_graph(d, |g| g.grounded(d, this)), assembly_mass(d, this).2)
                };
                let gyro = wv.cross(inertia * wv);
                let out = if name == "AngularAccelerationToTorque" {
                    if grounded { Vec3::splat(f32::INFINITY) } else { inertia * v + gyro }
                } else if grounded {
                    Vec3::ZERO
                } else {
                    inertia.inverse() * (v - gyro)
                };
                one(vec3(lua, out)?)
            })()
        }
        "IsGrounded" if part => {
            let g = {
                let w = world(lua).ok()?;
                let d = w.d();
                with_graph(d, |g| g.grounded(d, this))
            };
            one(Value::Boolean(g))
        }
        "GetRootPart" if part => {
            let r = {
                let w = world(lua).ok()?;
                let d = w.d();
                with_graph(d, |g| g.root(d, this))
            };
            inst_value(lua, r).and_then(one)
        }
        "GetConnectedParts" if part => {
            let recursive = matches!(arg(args, 1), Value::Boolean(true));
            let list_refs = {
                let w = world(lua).ok()?;
                let d = w.d();
                with_graph(d, |g| {
                    if recursive {
                        g.assembly(this)
                    } else {
                        let mut v = vec![this];
                        for p in g.rigid.get(&this).into_iter().flatten() {
                            if !v.contains(p) {
                                v.push(*p);
                            }
                        }
                        v
                    }
                })
            };
            list(lua, list_refs).map(Value::Table).and_then(one)
        }
        "GetJoints" if part => {
            let js = {
                let w = world(lua).ok()?;
                let d = w.d();
                with_graph(d, |g| g.joints_of(this))
            };
            list(lua, js).map(Value::Table).and_then(one)
        }
        "ApplyImpulse" | "ApplyAngularImpulse" | "ApplyImpulseAtPosition" if part => {
            (|| {
                let j = vec3_arg(args, 1)?;
                let at = if name == "ApplyImpulseAtPosition" { Some(vec3_arg(args, 2)?) } else { None };
                let mut w = world(lua)?;
                let (m, com, inertia, grounded, root, doc_id) = {
                    let d = w.d();
                    let (m, com, i) = assembly_mass(d, this);
                    let (gr, root) = with_graph(d, |g| (g.grounded(d, this), g.root(d, this)));
                    (m, com, i, gr, root, d.id)
                };
                if grounded || m <= 0.0 {
                    return none();
                }
                let (lin, ang) = match (name, at) {
                    ("ApplyAngularImpulse", _) => (Vec3::ZERO, j),
                    (_, Some(p)) => (j, (p - com).cross(j)),
                    _ => (j, Vec3::ZERO),
                };
                if lin != Vec3::ZERO {
                    // Pending requests this frame stack, as impulses do.
                    let v = w
                        .velocity_requests
                        .iter()
                        .rev()
                        .find(|(r, _)| *r == root || *r == this)
                        .map(|(_, v)| *v)
                        .or_else(|| w.velocities.get(&this).copied())
                        .unwrap_or(Vec3::ZERO);
                    w.velocity_requests.push((this, v + lin / m));
                }
                if ang != Vec3::ZERO && inertia.determinant().abs() > 1e-12 {
                    rustudio_physics::physics::live::queue_spin(doc_id, this, inertia.inverse() * ang);
                }
                none()
            })()
        }
        "GetVelocityAtPosition" if part => {
            (|| {
                let p = vec3_arg(args, 1)?;
                let w = world(lua)?;
                let d = w.d();
                let v = w.velocities.get(&this).copied().unwrap_or(Vec3::ZERO);
                let (spin, com) = rustudio_physics::physics::live::with_stats(d.id, |s| s.spin.get(&this).copied())
                    .flatten()
                    .unwrap_or((Vec3::ZERO, Vec3::ZERO));
                one(vec3(lua, v + spin.cross(p - com))?)
            })()
        }
        "SetNetworkOwner" if part => {
            (|| {
                let who = match arg(args, 1) {
                    Value::Nil => Ref::none(),
                    v => opt_inst(&v).ok_or_else(|| rt_err("Unable to cast value to Object"))?,
                };
                let w = world(lua)?;
                let d = w.d();
                if rustudio_core::doc::workspace_server_authority(d) {
                    return Err(rt_err(NO_SERVER_AUTHORITY));
                }
                let root = ownership_check(d, this).map_err(rt_err)?;
                let player = if d.class_of(who).is_some_and(|c| c == "Player") { who } else { Ref::none() };
                OWNERS.with(|o| o.borrow_mut().insert((d.id, root), Owner { player, auto: false }));
                none()
            })()
        }
        "SetNetworkOwnershipAuto" if part => {
            (|| {
                let w = world(lua)?;
                let d = w.d();
                if rustudio_core::doc::workspace_server_authority(d) {
                    return Err(rt_err(NO_SERVER_AUTHORITY));
                }
                let root = ownership_check(d, this).map_err(rt_err)?;
                OWNERS.with(|o| o.borrow_mut().insert((d.id, root), Owner { player: Ref::none(), auto: true }));
                none()
            })()
        }
        "GetNetworkOwner" | "GetNetworkOwnershipAuto" if part => {
            (|| {
                let (owner, doc_id, root, server_auth) = {
                    let w = world(lua)?;
                    let d = w.d();
                    let root = ownership_check(d, this).map_err(rt_err)?;
                    let server_auth = rustudio_core::doc::workspace_server_authority(d);
                    let owner = if server_auth {
                        Ref::none()
                    } else {
                        let set = OWNERS.with(|o| o.borrow().get(&(d.id, root)).copied());
                        match set {
                            Some(o) if !o.auto => o.player,
                            _ if in_dead_character(d, this) => Ref::none(),
                            _ => character_owner(d, this)
                                .or_else(|| auto_owner(&w, d, root))
                                .unwrap_or_else(Ref::none),
                        }
                    };
                    (owner, d.id, root, server_auth)
                };
                if name == "GetNetworkOwner" {
                    inst_value(lua, owner).and_then(one)
                } else if server_auth {
                    one(Value::Boolean(false))
                } else {
                    let auto = OWNERS.with(|o| o.borrow().get(&(doc_id, root)).is_none_or(|o| o.auto));
                    one(Value::Boolean(auto))
                }
            })()
        }
        "CanSetNetworkOwnership" if part => {
            let w = world(lua).ok()?;
            let d = w.d();
            if rustudio_core::doc::workspace_server_authority(d) {
                lua.create_string(NO_SERVER_AUTHORITY)
                    .map(|s| MultiValue::from_iter([Value::Boolean(false), Value::String(s)]))
            } else {
                match ownership_check(d, this) {
                    Ok(_) => Ok(MultiValue::from_iter([Value::Boolean(true), Value::Nil])),
                    Err(m) => lua
                        .create_string(m)
                        .map(|s| MultiValue::from_iter([Value::Boolean(false), Value::String(s)])),
                }
            }
        }
        // A connection that Studio never calls back in a Run session
        // (collision summaries come from replicated client contacts).
        "BindToCollisionSummaries" if part => (|| {
            let f = match arg(args, 1) {
                Value::Function(f) => f,
                Value::Nil => return Err(missing(1)),
                _ => return Err(rt_err("Unable to cast value to function")),
            };
            let sig: mlua::Function = lua.globals().get("__rs_new_signal")?;
            let s: mlua::AnyUserData = sig.call((inst_value(lua, this)?, "__CollisionSummaries"))?;
            let connect: mlua::Function = lua.load("return function(s, f) return s:Connect(f) end").eval()?;
            let conn: Value = connect.call((s, f))?;
            one(conn)
        })(),

        // ------------------------------------------------------- Model
        "ScaleTo" if doc::is_a(class, "Model") => scale_to(lua, this, args),
        "GetScale" if doc::is_a(class, "Model") => {
            let s = world(lua).ok()?.d().prop(this, "Scale");
            one(Value::Number(rustudio_render::scene::f32_of(s).unwrap_or(1.0) as f64))
        }
        "SetIdentityOrientation" if doc::is_a(class, "Model") => (|| {
            let w = world(lua)?;
            let d = w.d();
            let rot = model_pivot(&w, this).rot;
            IDENTITY.with(|m| m.borrow_mut().insert((d.id, this), rot));
            none()
        })(),
        "ResetOrientationToIdentity" if doc::is_a(class, "Model") => (|| {
            let (id, p) = {
                let w = world(lua)?;
                let id = IDENTITY.with(|m| m.borrow().get(&(w.d().id, this)).copied());
                (id, model_pivot(&w, this))
            };
            if let Some(rot) = id {
                pivot_to(lua, this, Xform { pos: p.pos, rot })?;
            }
            none()
        })(),
        "AddPersistentPlayer" | "RemovePersistentPlayer" if doc::is_a(class, "Model") => (|| {
            let mut w = world(lua)?;
            let player = opt_inst(&arg(args, 1)).filter(|&p| w.d().class_of(p).is_some_and(|c| c == "Player"))
                .ok_or_else(|| rt_err("PersistentPerPlayer player not specified."))?;
            if w.side == Side::Client || !w.has_peer || !crate::replicate_streaming::enabled(w.d()) {
                return none();
            }
            let add = name == "AddPersistentPlayer";
            let players = w.persistent_players.entry(this).or_default();
            let changed = if add { players.insert(player) } else { players.remove(&player) };
            if changed {
                w.record(RepOp::Persistence(this, player, add));
            }
            none()
        })(),
        "GetPersistentPlayers" if doc::is_a(class, "Model") => (|| {
            let w = world(lua)?;
            let players = w.persistent_players.get(&this).into_iter().flatten()
                .filter(|&&p| w.d().class_of(p).is_some_and(|c| c == "Player"))
                .copied().collect::<Vec<_>>();
            drop(w);
            list(lua, players).map(Value::Table).and_then(one)
        })(),

        // --------------------------------------------- WorldRoot / Workspace
        "GetStreamingEnabled" if class == "Workspace" => {
            world(lua).and_then(|w| one(Value::Boolean(crate::replicate_streaming::enabled(w.d()))))
        }
        "ArePartsTouchingOthers" if doc::is_a(class, "WorldRoot") => touching_others(lua, args),
        "IsRegion3Empty" | "IsRegion3EmptyWithIgnoreList" if doc::is_a(class, "WorldRoot") => (|| {
            let reg = match arg(args, 1) {
                Value::Nil => return Err(missing(1)),
                v => ud::<LRegion3>(&v).ok_or_else(|| rt_err("Unable to cast value to Region3"))?,
            };
            let ignore: HashSet<Ref> = match arg(args, 2) {
                Value::Table(t) => t.sequence_values::<Value>().flatten().filter_map(|v| opt_inst(&v)).collect(),
                v => opt_inst(&v).into_iter().collect(),
            };
            let empty = {
                let w = world(lua)?;
                let d = w.d();
                !parts_overlapping_box(d, reg.min, reg.max, &ignore)
            };
            one(Value::Boolean(empty))
        })(),
        "GetNumAwakeParts" if class == "Workspace" => {
            let n = world(lua)
                .ok()
                .and_then(|w| rustudio_physics::physics::live::with_stats(w.d().id, |s| s.awake_parts))
                .unwrap_or(0);
            one(Value::Number(n as f64))
        }
        // The environmental throttle's stepped share (rustudio-physics throttle.rs).
        "GetPhysicsThrottling" if class == "Workspace" => {
            let pct = world(lua)
                .ok()
                .and_then(|w| rustudio_physics::physics::live::with_stats(w.d().id, |s| s.throttle_pct))
                .flatten()
                .unwrap_or(100.0);
            one(Value::Number(pct))
        }
        "PGSIsEnabled" if class == "Workspace" => one(Value::Boolean(true)),
        "JoinToOutsiders" if class == "Workspace" => join_outsiders(lua, args),
        "UnjoinFromOutsiders" if class == "Workspace" => unjoin_outsiders(lua, args),
        _ => return None,
    })
}

pub fn prop_get(lua: &Lua, r: Ref, class: &str, key: &str) -> mlua::Result<Option<Value>> {
    if doc::is_a(class, "BasePart") {
        return Ok(Some(match key {
            "Mass" => {
                let w = world(lua)?;
                let d = w.d();
                Value::Number(with_graph(d, |g| eff_mass(d, g, r)) as f64)
            }
            "AssemblyMass" => {
                let w = world(lua)?;
                Value::Number(assembly_mass(w.d(), r).0 as f64)
            }
            "AssemblyCenterOfMass" => {
                let c = assembly_mass(world(lua)?.d(), r).1;
                vec3(lua, c)?
            }
            "CenterOfMass" => {
                let w = world(lua)?;
                let d = w.d();
                let p = rustudio_physics::physics::part_mass(d, r);
                let x = xf(d, r, "CFrame").unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
                vec3(lua, x.apply(p.com))?
            }
            "AssemblyRootPart" => {
                let root = {
                    let w = world(lua)?;
                    let d = w.d();
                    if !in_workspace(d, r) {
                        Ref::none()
                    } else {
                        with_graph(d, |g| g.root(d, r))
                    }
                };
                inst_value(lua, root)?
            }
            "AssemblyAngularVelocity" | "RotVelocity" => {
                let w = world(lua)?;
                let s = rustudio_physics::physics::live::with_stats(w.d().id, |s| s.spin.get(&r).map(|x| x.0))
                    .flatten()
                    .unwrap_or(Vec3::ZERO);
                vec3(lua, s)?
            }
            "CurrentPhysicalProperties" => {
                let p = rustudio_physics::physics::phys_props(world(lua)?.d(), r);
                Value::UserData(lua.create_userdata(LPhysicalProperties(p))?)
            }
            "SpecificGravity" => Value::Number(rustudio_physics::physics::phys_props(world(lua)?.d(), r).density as f64),
            // The server simulates everything in Studio: no replicated age.
            "ReceiveAge" => Value::Number(0.0),
            "ResizeIncrement" => Value::Number(if class == "TrussPart" { 2.0 } else { 1.0 }),
            "ResizeableFaces" => Value::UserData(lua.create_userdata(LFaces(0b11_1111))?),
            _ => return Ok(None),
        }));
    }
    if class == "Workspace" {
        return Ok(Some(match key {
            // Always on (the property is deprecated; plugins alone may write it).
            "FilteringEnabled" => Value::Boolean(true),
            "InsertPoint" => vec3(lua, v3p(world(lua)?.d(), r, "InsertPoint").unwrap_or(Vec3::ZERO))?,
            "InterpolationThrottling" => enum_item(lua, "InterpolationThrottlingMode", "Default")?,
            "ReplicationFrequency" | "ReplicationThroughput" => {
                let v = rustudio_render::scene::enum_u32(world(lua)?.d().prop(r, key)).unwrap_or(0);
                match LEnumItem::from_value("ReplicationMode", v) {
                    Some(e) => enum_value(lua, e)?,
                    None => enum_item(lua, "ReplicationMode", "Automatic")?,
                }
            }
            "SignalBehavior" => return Err(not_member(lua, r, class, key)?),
            _ => return Ok(None),
        }));
    }
    // NotScriptable in Studio: reading them fails the same way.
    if doc::is_a(class, "PVInstance") && matches!(key, "Origin" | "Pivot Offset") {
        return Err(not_member(lua, r, class, key)?);
    }
    Ok(None)
}

fn not_member(lua: &Lua, r: Ref, class: &str, key: &str) -> mlua::Result<mlua::Error> {
    let full = world(lua)?.full_name(r);
    Ok(rt_err(format!("{key} is not a valid member of {class} \"{full}\"")))
}

pub fn newindex(lua: &Lua, r: Ref, class: &str, key: &str, value: &Value) -> mlua::Result<bool> {
    match (class, key) {
        ("Workspace", "InsertPoint") => {
            let v = ud::<LVector3>(value).ok_or_else(|| rt_err(format!(
                "Unable to assign property InsertPoint. Vector3 expected, got {}",
                value.type_name()
            )))?;
            store_prop(lua, r, "InsertPoint", Variant::Vector3(rbx_dom_weak::types::Vector3::new(v.0.x, v.0.y, v.0.z)))?;
            Ok(true)
        }
        ("Workspace", "ReplicationFrequency" | "ReplicationThroughput") => {
            let v = enum_of(value, "ReplicationMode").ok_or_else(|| {
                rt_err(format!("Unable to assign property {key}. EnumItem expected, got {}", value.type_name()))
            })?;
            store_prop(lua, r, key, Variant::Enum(rbx_dom_weak::types::Enum::from_u32(v)))?;
            Ok(true)
        }
        _ if doc::is_a(class, "PVInstance") && matches!(key, "Origin" | "Pivot Offset") => {
            Err(not_member(lua, r, class, key)?)
        }
        // The simulation takes the new spin; the property is stored as
        // well (falls through: an anchored part's spin moves what touches it).
        _ if doc::is_a(class, "BasePart") && matches!(key, "AssemblyAngularVelocity" | "RotVelocity") => {
            if let Some(v) = ud::<LVector3>(value) {
                let id = world(lua)?.d().id;
                rustudio_physics::physics::live::queue_spin_set(id, r, v.0);
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

// ------------------------------------------------------------------ Model

/// Model:ScaleTo(s): parts' sizes and offsets from the pivot, attachments,
/// joint offsets and the rest scaled by s / GetScale() (Studio: s must be
/// positive; NaN warns and is ignored).
fn scale_to(lua: &Lua, model: Ref, args: &MultiValue) -> mlua::Result<MultiValue> {
    let s = num_arg(args, 1).ok_or_else(|| missing(1))? as f32;
    if s.is_nan() {
        world(lua)?.output.push((
            rustudio_core::log::Level::Warn,
            "Ignoring ScaleTo(NaN) call, check your code for divide by zero errors".into(),
        ));
        return none();
    }
    if s <= 0.0 {
        return Err(rt_err("Only positive non-zero scale values are allowed."));
    }
    let (writes, old) = {
        let w = world(lua)?;
        let d = w.d();
        let old = rustudio_render::scene::f32_of(d.prop(model, "Scale")).unwrap_or(1.0);
        let k = s / old;
        let pivot = model_pivot(&w, model);
        let mut writes: Vec<(Ref, &'static str, Variant)> = Vec::new();
        let scale_xf = |x: Xform| Xform { pos: x.pos * k, rot: x.rot };
        let v3 = |v: Vec3| Variant::Vector3(rbx_dom_weak::types::Vector3::new(v.x, v.y, v.z));
        for inst in d.dom.descendants_of(model) {
            let r = inst.referent();
            let c = inst.class.as_str();
            if doc::is_a(c, "BasePart") {
                if let (Some(x), Some(size)) = (xf(d, r, "CFrame"), v3p(d, r, "Size")) {
                    let pos = pivot.pos + (x.pos - pivot.pos) * k;
                    writes.push((r, "Size", v3((size * k).clamp(Vec3::splat(0.001), Vec3::splat(2048.0)))));
                    writes.push((r, "CFrame", Variant::CFrame(Xform { pos, rot: x.rot }.to_cframe())));
                }
            } else if c == "Attachment" || c == "Bone" {
                if let Some(x) = xf(d, r, "CFrame") {
                    writes.push((r, "CFrame", Variant::CFrame(scale_xf(x).to_cframe())));
                }
            } else if doc::is_a(c, "JointInstance") {
                for key in ["C0", "C1"] {
                    if let Some(x) = xf(d, r, key) {
                        writes.push((r, key, Variant::CFrame(scale_xf(x).to_cframe())));
                    }
                }
            } else if c == "SpecialMesh" {
                if let Some(v) = v3p(d, r, "Scale") {
                    writes.push((r, "Scale", v3(v * k)));
                }
                if let Some(v) = v3p(d, r, "Offset") {
                    writes.push((r, "Offset", v3(v * k)));
                }
            } else {
                let lengths: &[&'static str] = match c {
                    "RopeConstraint" => &["Length", "Thickness"],
                    "RodConstraint" => &["Length", "Thickness"],
                    "SpringConstraint" => &["FreeLength", "MinLength", "MaxLength", "Radius", "Thickness"],
                    "PrismaticConstraint" | "CylindricalConstraint" => &["LowerLimit", "UpperLimit", "Size"],
                    "Humanoid" => &["HipHeight"],
                    "Beam" => &["Width0", "Width1", "CurveSize0", "CurveSize1"],
                    "PointLight" | "SpotLight" | "SurfaceLight" => &["Range"],
                    _ => &[],
                };
                for key in lengths {
                    if let Some(f) = rustudio_render::scene::f32_of(d.prop(r, key)) {
                        writes.push((r, key, Variant::Float32(f * k)));
                    }
                }
            }
        }
        (writes, old)
    };
    for (r, key, v) in writes {
        store_prop(lua, r, key, v)?;
    }
    store_prop(lua, model, "Scale", Variant::Float32(s))?;
    let _ = old;
    none()
}

// -------------------------------------------------------------- WorldRoot

fn part_obb(d: &Document, r: Ref) -> Option<(Xform, Vec3)> {
    Some((xf(d, r, "CFrame")?, v3p(d, r, "Size")?))
}

/// Separating-axis test between two boxes, `pad` shrinking both (positive)
/// or growing them (negative).
fn obb_overlap(a: &(Xform, Vec3), b: &(Xform, Vec3), pad: f32) -> bool {
    let ha = (a.1 * 0.5 - Vec3::splat(pad)).max(Vec3::ZERO);
    let hb = (b.1 * 0.5 - Vec3::splat(pad)).max(Vec3::ZERO);
    let ax = [a.0.rot.x_axis, a.0.rot.y_axis, a.0.rot.z_axis];
    let bx = [b.0.rot.x_axis, b.0.rot.y_axis, b.0.rot.z_axis];
    let t = b.0.pos - a.0.pos;
    let proj = |axis: Vec3, h: Vec3, xs: &[Vec3; 3]| {
        h.x * xs[0].dot(axis).abs() + h.y * xs[1].dot(axis).abs() + h.z * xs[2].dot(axis).abs()
    };
    let mut axes: Vec<Vec3> = Vec::with_capacity(15);
    axes.extend(ax);
    axes.extend(bx);
    for i in ax {
        for j in bx {
            let c = i.cross(j);
            if c.length_squared() > 1e-8 {
                axes.push(c.normalize());
            }
        }
    }
    axes.iter().all(|axis| t.dot(*axis).abs() <= proj(*axis, ha, &ax) + proj(*axis, hb, &bx))
}

fn parts_overlapping_box(d: &Document, lo: Vec3, hi: Vec3, ignore: &HashSet<Ref>) -> bool {
    let Some(ws) = d.workspace() else { return false };
    let probe = (Xform { pos: (lo + hi) * 0.5, rot: Mat3::IDENTITY }, hi - lo);
    d.dom.descendants_of(ws).any(|i| {
        let r = i.referent();
        doc::is_a(&i.class, "BasePart")
            && i.class != "Terrain"
            && !ignore.iter().any(|g| *g == r || d.is_ancestor(*g, r))
            && part_obb(d, r).is_some_and(|b| obb_overlap(&probe, &b, 0.0))
    })
}

/// WorldRoot:ArePartsTouchingOthers(parts, overlapIgnored = 0.000001):
/// whether any of `parts` overlaps a part that isn't in the list.
fn touching_others(lua: &Lua, args: &MultiValue) -> mlua::Result<MultiValue> {
    let t = match arg(args, 1) {
        Value::Table(t) => t,
        Value::Nil => return Err(missing(1)),
        _ => return Err(rt_err("Unable to cast value to Objects")),
    };
    let pad = num_arg(args, 2).unwrap_or(0.000001) as f32;
    let w = world(lua)?;
    let d = w.d();
    let mut set: Vec<Ref> = Vec::new();
    for v in t.sequence_values::<Value>() {
        let v = v?;
        let r = opt_inst(&v);
        match r.filter(|r| is_part(d, *r)) {
            Some(r) => set.push(r),
            None => {
                let what = r.and_then(|r| d.class_of(r)).map(|c| c.to_string()).unwrap_or_else(|| v.type_name().to_string());
                return Err(rt_err(format!(
                    "All objects passed to ArePartsTouchingOthers must be BaseParts, got a {what}."
                )));
            }
        }
    }
    let Some(ws) = d.workspace() else { return one(Value::Boolean(false)) };
    let others: Vec<(Xform, Vec3)> = d
        .dom
        .descendants_of(ws)
        .filter(|i| doc::is_a(&i.class, "BasePart") && i.class != "Terrain" && !set.contains(&i.referent()))
        .filter_map(|i| part_obb(d, i.referent()))
        .collect();
    let hit = set.iter().filter_map(|r| part_obb(d, *r)).any(|a| others.iter().any(|b| obb_overlap(&a, b, pad)));
    one(Value::Boolean(hit))
}

// --------------------------------------------------------------- Workspace

const JOINABLE: &[u32] = &[1, 2, 3, 4, 5, 6]; // Glue, Weld, Studs, Inlet, Universal, Hinge…

/// Surfaces of `a` and `b` that touch face to face: (face of a, face of b).
fn touching_faces(a: &(Xform, Vec3), b: &(Xform, Vec3)) -> Option<(usize, usize)> {
    let faces = |x: &(Xform, Vec3)| {
        let h = x.1 * 0.5;
        [
            (x.0.rot.x_axis, h.x),
            (x.0.rot.y_axis, h.y),
            (x.0.rot.z_axis, h.z),
            (-x.0.rot.x_axis, h.x),
            (-x.0.rot.y_axis, h.y),
            (-x.0.rot.z_axis, h.z),
        ]
    };
    let fa = faces(a);
    let fb = faces(b);
    for (i, (na, da)) in fa.iter().enumerate() {
        for (j, (nb, db)) in fb.iter().enumerate() {
            if na.dot(*nb) > -0.999 {
                continue;
            }
            let pa = a.0.pos + *na * *da;
            let pb = b.0.pos + *nb * *db;
            if (pb - pa).dot(*na).abs() > 0.01 {
                continue;
            }
            if obb_overlap(a, b, -0.01) {
                return Some((i, j));
            }
        }
    }
    None
}

/// Face index (0 +X, 1 +Y, 2 +Z, 3 −X, 4 −Y, 5 −Z) → its surface property.
fn surface_prop(i: usize) -> &'static str {
    ["RightSurface", "TopSurface", "BackSurface", "LeftSurface", "BottomSurface", "FrontSurface"][i]
}

/// The parts at or under `objs`.
fn parts_of(d: &Document, objs: &[Ref]) -> Vec<Ref> {
    let mut set: Vec<Ref> = Vec::new();
    for o in objs {
        if is_part(d, *o) && !set.contains(o) {
            set.push(*o);
        }
        for i in d.dom.descendants_of(*o) {
            if doc::is_a(&i.class, "BasePart") && !set.contains(&i.referent()) {
                set.push(i.referent());
            }
        }
    }
    set
}

/// Welds parts of `set` to the `others` whose faces they sit on (mode 0
/// All: any touching faces; 1 Surface: a joinable surface on either side).
fn weld_touching(lua: &Lua, set: &[Ref], others: &[Ref], mode: u32) -> mlua::Result<()> {
    let pairs: Vec<(Ref, Ref)> = {
        let w = world(lua)?;
        let d = w.d();
        let mut v = Vec::new();
        for a in set {
            let Some(oa) = part_obb(d, *a) else { continue };
            for b in others {
                if set.contains(b) {
                    continue;
                }
                let Some(ob) = part_obb(d, *b) else { continue };
                if let Some((fa, fb)) = touching_faces(&oa, &ob) {
                    let st = |r: Ref, f: usize| rustudio_render::scene::enum_u32(d.prop(r, surface_prop(f))).unwrap_or(0);
                    if mode == 0 || JOINABLE.contains(&st(*a, fa)) || JOINABLE.contains(&st(*b, fb)) {
                        v.push((*a, *b));
                    }
                }
            }
        }
        v
    };
    for (a, b) in pairs {
        let j = crate::runtime::ext::create_any(lua, "Weld")?;
        let c1 = {
            let w = world(lua)?;
            let d = w.d();
            let id = Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY };
            let xa = xf(d, a, "CFrame").unwrap_or(id);
            let xb = xf(d, b, "CFrame").unwrap_or(id);
            mul(&xb.inverse(), &xa)
        };
        store_prop(lua, j, "Part0", Variant::Ref(a))?;
        store_prop(lua, j, "Part1", Variant::Ref(b))?;
        store_prop(lua, j, "C1", Variant::CFrame(c1.to_cframe()))?;
        set_parent(lua, j, a)?;
    }
    Ok(())
}

/// JointsService's join-after-move: `inst`'s parts welded (surface rules)
/// to `target`'s, or to anything under Workspace when there's no target.
pub fn join_between(lua: &Lua, inst: Ref, target: Option<Ref>) -> mlua::Result<()> {
    let (set, others) = {
        let w = world(lua)?;
        let d = w.d();
        let set = parts_of(d, &[inst]);
        let others = match target {
            Some(t) => parts_of(d, &[t]),
            None => d.workspace().map(|ws| parts_of(d, &[ws])).unwrap_or_default(),
        };
        (set, others)
    };
    weld_touching(lua, &set, &others, 1)
}

/// Workspace:JoinToOutsiders(objects, jointType): welds the given parts to
/// parts outside them whose surfaces they sit on.
fn join_outsiders(lua: &Lua, args: &MultiValue) -> mlua::Result<MultiValue> {
    let objs: Vec<Ref> = match arg(args, 1) {
        Value::Table(t) => t.sequence_values::<Value>().flatten().filter_map(|v| opt_inst(&v)).collect(),
        Value::Nil => return Err(missing(1)),
        _ => return Err(rt_err("Unable to cast value to Objects")),
    };
    let mode = enum_of(&arg(args, 2), "JointCreationMode").ok_or_else(|| missing(2))?;
    if mode == 2 {
        return none(); // JointCreationMode.None
    }
    let (set, others) = {
        let w = world(lua)?;
        let d = w.d();
        let set = parts_of(d, &objs);
        let others: Vec<Ref> = d
            .workspace()
            .map(|ws| parts_of(d, &[ws]))
            .unwrap_or_default()
            .into_iter()
            .filter(|r| !set.contains(r) && d.class_of(*r).is_some_and(|c| c != "Terrain"))
            .collect();
        (set, others)
    };
    weld_touching(lua, &set, &others, mode)?;
    none()
}

/// Workspace:UnjoinFromOutsiders(objects): removes joints between the
/// given parts and parts outside them.
fn unjoin_outsiders(lua: &Lua, args: &MultiValue) -> mlua::Result<MultiValue> {
    let objs: Vec<Ref> = match arg(args, 1) {
        Value::Table(t) => t.sequence_values::<Value>().flatten().filter_map(|v| opt_inst(&v)).collect(),
        Value::Nil => return Err(missing(1)),
        _ => return Err(rt_err("Unable to cast value to Objects")),
    };
    let doomed: Vec<Ref> = {
        let w = world(lua)?;
        let d = w.d();
        let mut set: HashSet<Ref> = HashSet::new();
        for o in &objs {
            if is_part(d, *o) {
                set.insert(*o);
            }
            set.extend(d.dom.descendants_of(*o).filter(|i| doc::is_a(&i.class, "BasePart")).map(|i| i.referent()));
        }
        let mut v = Vec::new();
        with_graph(d, |g| {
            for p in &set {
                for j in g.joints_of(*p) {
                    let c = d.class_of(j).map(|c| c.to_string()).unwrap_or_default();
                    if !rigid_joint(&c) {
                        continue;
                    }
                    let (a, b) = (refp(d, j, "Part0"), refp(d, j, "Part1"));
                    let inside = |x: Option<Ref>| x.is_some_and(|x| set.contains(&x));
                    if inside(a) != inside(b) && !v.contains(&j) {
                        v.push(j);
                    }
                }
            }
        });
        v
    };
    for j in doomed {
        destroy(lua, j)?;
    }
    none()
}

fn destroy(lua: &Lua, r: Ref) -> mlua::Result<()> {
    destroy_inst(lua, r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{RunMode, Runtime, World};

    #[test]
    fn moving_a_joint_changes_member_order_and_the_anchored_root() {
        use rbx_dom_weak::InstanceBuilder;
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let model = d.dom.insert(ws, InstanceBuilder::new("Model"));
        let a = d.dom.insert(model, InstanceBuilder::new("Part").with_property("Anchored", true));
        let b = d.dom.insert(model, InstanceBuilder::new("Part"));
        let c = d.dom.insert(model, InstanceBuilder::new("Part").with_property("Anchored", true));
        let weld = |part: Ref| InstanceBuilder::new("WeldConstraint").with_property("Part0", part).with_property("Part1", b);
        let ab = d.dom.insert(model, weld(a));
        d.dom.insert(model, weld(c));
        let mut graph = build(&d);
        assert_eq!(graph.assembly(b), vec![a, b, c]);
        assert_eq!(graph.root(&d, b), a);
        let edits = HashMap::from([(ab, JointPoseEdit::Activate)]);
        assert!(arrival_seeds(&d, &graph, &edits, &HashSet::from([b]), b).is_none());
        d.dom.transfer_within(ab, a);
        graph.update(&d, &[doc::Mark::Tree(ab)]);
        assert_eq!(graph.assembly(b), vec![c, b, a]);
        assert_eq!(graph.root(&d, b), c);
        assert_eq!(graph.root(&d, a), a);
        assert!(graph.diff(&build(&d)).is_empty());
        d.dom.transfer_within(ab, Ref::none());
        graph.update(&d, &[doc::Mark::Tree(ab)]);
        assert_eq!(graph.assembly(b), vec![c, b]);
        assert!(graph.diff(&build(&d)).is_empty());
    }

    /// The journal-driven graph (merges in place when joints are only
    /// added, regroups otherwise) equals a full build after every edit of
    /// a seeded mix: parts welded on as they arrive, models built outside
    /// and parented in, welds made, disabled and re-enabled, parts moved
    /// out and back, destroyed, anchored and unanchored.
    #[test]
    fn incremental_graph_matches_full_build() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            local s = 12345
            local function rnd(n) s = (s * 1103515245 + 12345) % 2147483648 return s % n + 1 end
            local parts, welds = {}, {}
            local holders = {workspace}
            for i = 1, 3 do local m = Instance.new('Model') m.Name = 'M' .. i m.Parent = workspace table.insert(holders, m) end
            local function pick(t) return t[rnd(#t)] end
            local function weld(a, b)
                local w = Instance.new(if rnd(2) == 1 then 'Weld' else 'WeldConstraint')
                if rnd(2) == 1 then w.Part0 = a w.Part1 = b else w.Part0 = b w.Part1 = a end
                w.Parent = if rnd(2) == 1 then a else b
                table.insert(welds, w)
            end
            local function part()
                local p = Instance.new('Part')
                p.Anchored = rnd(8) == 1
                p.Size = Vector3.new(rnd(4), 1, 1)
                table.insert(parts, p)
                return p
            end
            _G.step = function()
                local k = rnd(10)
                _G.last = k
                if k <= 4 or #parts < 4 then
                    local p = part()
                    if #parts > 1 and rnd(4) ~= 1 then weld(pick(parts), p) end
                    p.Parent = pick(holders)
                elseif k == 5 then
                    local a, b = pick(parts), pick(parts)
                    if a ~= b then weld(a, b) end
                elseif k == 6 then
                    local w = pick(welds) w.Enabled = not w.Enabled
                elseif k == 7 then
                    local p = pick(parts)
                    p.Parent = if p.Parent == game.ReplicatedStorage then pick(holders) else game.ReplicatedStorage
                elseif k == 8 then
                    pick(parts):Destroy()
                elseif k == 9 then
                    local m = Instance.new('Model')
                    local first = part() first.Parent = m
                    for _ = 1, rnd(6) do local p = part() weld(if rnd(2) == 1 then first else pick(parts), p) p.Parent = m end
                    m.Parent = pick(holders)
                else
                    local p = pick(parts) p.Anchored = not p.Anchored
                end
            end
        "#).exec().unwrap();
        let step: mlua::Function = rt.lua.globals().get("step").unwrap();
        for i in 0..600 {
            let _ = step.call::<()>(());
            let w = rt.world_mut().unwrap();
            let d = w.d();
            let diff = with_graph(d, |g| g.diff(&build(d)));
            let last: i64 = rt.lua.globals().get("last").unwrap_or(0);
            assert!(diff.is_empty(), "step {i} (kind {last}): {}", diff.join("\n"));
        }
    }

    #[test]
    fn server_authority_enforces_server_network_ownership() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let ws = doc.workspace().unwrap();
        let players = doc.find_child(root, "Players").unwrap();
        let player = doc.dom.insert(players, rbx_dom_weak::InstanceBuilder::new("Player").with_name("Alice"));
        let character = doc.dom.insert(ws, rbx_dom_weak::InstanceBuilder::new("Model").with_name("Alice"));
        let hrp = doc.dom.insert(
            character,
            rbx_dom_weak::InstanceBuilder::new("Part")
                .with_name("HumanoidRootPart")
                .with_property("Anchored", Variant::Bool(false)),
        );
        doc.dom.get_by_ref_mut(player).unwrap().properties.insert(
            rbx_dom_weak::ustr("Character"),
            Variant::Ref(character),
        );
        let loose = doc.dom.insert(
            ws,
            rbx_dom_weak::InstanceBuilder::new("Part")
                .with_name("LoosePart")
                .with_property("Anchored", Variant::Bool(false)),
        );

        let rt = Runtime::new().unwrap();
        let doc_id = doc.id;
        rt.enter(World::new(doc, RunMode::Play));
        rt.bind_globals().unwrap();

        // Default mode: character part belongs to Alice, loose part can be assigned to Alice.
        rt.lua.load(r#"
            local alice = game.Players.Alice
            local hrp = workspace.Alice.HumanoidRootPart
            local loose = workspace.LoosePart
            assert(hrp:GetNetworkOwner() == alice)
            local can, msg = loose:CanSetNetworkOwnership()
            assert(can == true and msg == nil)
            loose:SetNetworkOwner(alice)
            assert(loose:GetNetworkOwner() == alice)
        "#).exec().unwrap();
        assert_eq!(player_owned_roots(doc_id), vec![loose]);
        assert_eq!(player_owned_roots_of(doc_id, player), vec![loose]);

        // Enable Server Authority via Document (as Studio Properties does):
        {
            let mut w = rt.world_mut().unwrap();
            let ws = w.d().workspace().unwrap();
            w.dm().set_props(
                "Enable Server Authority",
                vec![(ws, ustr("AuthorityMode"), Variant::Enum(rbx_dom_weak::types::Enum::from_u32(0)))],
                None,
            );
            assert!(rustudio_core::doc::workspace_server_authority(w.d()));
        }

        // Under Server Authority: GetNetworkOwner() == nil, CanSetNetworkOwnership() == (false, ...),
        // SetNetworkOwner / SetNetworkOwnershipAuto error, and player_owned_roots* return empty.
        rt.lua.load(r#"
            local alice = game.Players.Alice
            local hrp = workspace.Alice.HumanoidRootPart
            local loose = workspace.LoosePart
            assert(hrp:GetNetworkOwner() == nil, "character part must be server-owned under Server Authority")
            assert(loose:GetNetworkOwner() == nil, "loose part must be server-owned under Server Authority")
            assert(loose:GetNetworkOwnershipAuto() == false)
            local can, msg = loose:CanSetNetworkOwnership()
            assert(can == false and msg == "Network ownership cannot be modified when Workspace.AuthorityMode is Server",
                "unexpected CanSetNetworkOwnership: " .. tostring(can) .. " / " .. tostring(msg))
            local ok1, err1 = pcall(function() loose:SetNetworkOwner(alice) end)
            assert(not ok1 and string.find(tostring(err1), "Workspace.AuthorityMode is Server", 1, true))
            local ok2, err2 = pcall(function() loose:SetNetworkOwnershipAuto() end)
            assert(not ok2 and string.find(tostring(err2), "Workspace.AuthorityMode is Server", 1, true))
        "#).exec().unwrap();
        assert!(player_owned_roots(doc_id).is_empty());
        assert!(player_owned_roots_of(doc_id, player).is_empty());
        let _ = hrp;
        rt.leave();
    }
}

pub(super) fn clear_doc(doc_id: u64) {
    GRAPHS.with(|m| m.borrow_mut().retain(|(d, _)| *d != doc_id));
    OWNERS.with(|m| m.borrow_mut().retain(|(d, _), _| *d != doc_id));
    IDENTITY.with(|m| m.borrow_mut().retain(|(d, _), _| *d != doc_id));
    JOINED.with(|m| m.borrow_mut().retain(|(d, _), _| *d != doc_id));
}
