//! The live CloudEdit DataModel a client builds from the replicator stream.
//!
//! [`LiveModel`] holds an `rbx_dom_weak::WeakDom` (the same tree type the app
//! edits) and applies [`RepOp`]s to it. It resolves parents that arrive
//! before their children by parking orphans until the parent exists. This is
//! the read-only target for Phase 1: feed it the stream and hand the `WeakDom`
//! to the app for the Explorer and the 3D view.

use crate::replicator::{NetAssetId, PropValue, RefMap, RepOp};
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::{InstanceBuilder, WeakDom};
use std::collections::HashMap;

pub struct LiveModel {
    dom: WeakDom,
    refs: RefMap,
    /// Children whose parent referent hasn't arrived yet.
    pending: HashMap<u64, Vec<PendingInstance>>,
    /// Server referent of the DataModel root, once known.
    root_server_id: Option<u64>,
    pending_refs: HashMap<u64, Vec<(Ref, String)>>,
    pending_ref_targets: HashMap<(Ref, String), u64>,
    /// Union geometry from the 0xa5 channel, by net asset id.
    net_assets: HashMap<NetAssetId, rbx_types::NetAssetRef>,
    /// Holder properties whose net asset hasn't arrived yet.
    waiting_assets: HashMap<NetAssetId, Vec<(Ref, String)>>,
    waiting_asset_targets: HashMap<(Ref, String), NetAssetId>,
    /// Unions given their geometry since the last `take_resolved`.
    resolved: Vec<Ref>,
    /// SET_GLOBALS' top-level services by server referent (class names).
    services: HashMap<u64, String>,
    /// Referents the server sent for two different instances, with both
    /// instances: neither can be edited or deleted safely by referent.
    conflicts: Vec<(u64, Ref, Ref)>,
}

struct PendingInstance {
    id: u64,
    class: String,
    props: Vec<(String, PropValue)>,
}

impl Default for LiveModel {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveModel {
    pub fn new() -> Self {
        // The root stands in for the server's DataModel.
        let dom = WeakDom::new(InstanceBuilder::new("DataModel").with_name("game"));
        LiveModel {
            dom,
            refs: RefMap::new(),
            pending: HashMap::new(),
            root_server_id: None,
            pending_refs: HashMap::new(),
            pending_ref_targets: HashMap::new(),
            net_assets: HashMap::new(),
            waiting_assets: HashMap::new(),
            waiting_asset_targets: HashMap::new(),
            resolved: Vec::new(),
            services: HashMap::new(),
            conflicts: Vec::new(),
        }
    }

    pub fn dom(&self) -> &WeakDom {
        &self.dom
    }
    pub fn dom_mut(&mut self) -> &mut WeakDom {
        &mut self.dom
    }
    pub fn server_id(&self, reference: Ref) -> Option<u64> {
        self.refs.server_id(reference)
    }
    /// Bind a locally created DOM instance before its server echo arrives.
    pub fn bind_local(&mut self, id: u64, reference: Ref) {
        self.refs.insert(id, reference);
    }
    /// Whether `reference` was on the server but no longer has a referent
    /// rustudio can name it by: another instance took it (an id handed out
    /// twice, or two instances sent with one referent). Edits of it can't be
    /// sent, and must be reported rather than dropped.
    pub fn lost_referent(&self, reference: Ref) -> bool {
        self.refs.lost(reference)
    }
    /// Referents the server sent for two different instances since the last
    /// call: (referent, the first instance, the second).
    pub fn take_conflicts(&mut self) -> Vec<(u64, Ref, Ref)> {
        std::mem::take(&mut self.conflicts)
    }
    /// Forget a local instance's server referent (its server copy was
    /// deleted): putting it back into the place creates a new one.
    pub fn unbind(&mut self, reference: Ref) {
        self.refs.remove_ref(reference);
    }
    /// The server referent of a top-level service of `class` that the server
    /// listed but no live instance holds yet: a service the editor created
    /// locally (a plugin's GetService) binds to it instead of being local.
    pub fn unbound_service(&self, class: &str) -> Option<u64> {
        self.services.iter().find_map(|(&id, c)| (c == class && self.refs.get(id).is_none()).then_some(id))
    }
    /// Unions that got their geometry since the last call (for change marks).
    pub fn take_resolved(&mut self) -> Vec<Ref> {
        std::mem::take(&mut self.resolved)
    }

    pub fn reference(&self, id: u64) -> Option<Ref> {
        self.refs.get(id)
    }
    pub fn instance_count(&self) -> usize {
        self.refs.len()
    }
    /// Instances that arrived before their parent and are still waiting for
    /// it (not in the DOM, not counted by `instance_count`). Some left at
    /// the end of a join mean the place came over incomplete.
    pub fn parked_count(&self) -> usize {
        self.pending.values().map(Vec::len).sum()
    }
    /// A few of the parked instances, for a notice: `Class "Name" (parent
    /// 0x…)`.
    pub fn parked_sample(&self, n: usize) -> Vec<String> {
        let mut out = Vec::new();
        for (parent, children) in &self.pending {
            for c in children {
                if out.len() >= n {
                    return out;
                }
                let name = c
                    .props
                    .iter()
                    .find_map(|(k, v)| match (k.as_str(), v) {
                        ("Name", PropValue::String(s)) => Some(s.clone()),
                        _ => None,
                    })
                    .unwrap_or_else(|| c.class.clone());
                out.push(format!("{} \"{name}\" (parent {parent:#x})", c.class));
            }
        }
        out
    }

    /// Sets one attribute from a ChangeAttributeItem body (type byte +
    /// value); an empty body removes it. Parsed by wrapping it as a
    /// one-entry `Attributes` blob (u32 count, u32 name length, name, body).
    fn change_attribute(&mut self, r: Ref, name: &str, value: &[u8]) {
        let Some(inst) = self.dom.get_by_ref_mut(r) else { return };
        let mut attributes = match inst.properties.get(&rbx_dom_weak::ustr("Attributes")) {
            Some(Variant::Attributes(a)) => a.clone(),
            _ => rbx_types::Attributes::new(),
        };
        // Removed: an empty body, or the nil type alone (Studio's
        // SetAttribute(name, nil) sends `01`).
        if value.is_empty() || value == [0x01] {
            attributes.remove(name);
        } else {
            let mut blob = Vec::with_capacity(value.len() + name.len() + 8);
            blob.extend_from_slice(&1u32.to_le_bytes());
            blob.extend_from_slice(&(name.len() as u32).to_le_bytes());
            blob.extend_from_slice(name.as_bytes());
            blob.extend_from_slice(value);
            match rbx_types::Attributes::from_reader(blob.as_slice()) {
                Ok(one) => {
                    for (key, v) in one {
                        attributes.insert(key, v);
                    }
                }
                Err(error) => {
                    log::warn!("Team Create: attribute {name:?} not read: {error}");
                    return;
                }
            }
        }
        inst.properties.insert("Attributes".into(), Variant::Attributes(attributes));
    }

    /// Apply one op. Unknown/undecoded ops are ignored safely.
    pub fn apply(&mut self, op: RepOp) {
        match op {
            RepOp::JoinDataBegin => {}
            RepOp::NewInstance {
                id,
                class,
                parent,
                props,
            } => self.new_instance(id, class, parent, props),
            RepOp::ChangeProperty { id, name, value } => {
                if let Some(r) = self.refs.get(id) {
                    self.apply_props(r, &[(name, value)]);
                }
            }
            RepOp::ChangeAttribute { id, name, value } => {
                if let Some(r) = self.refs.get(id) {
                    self.change_attribute(r, &name, &value);
                }
            }
            RepOp::DeleteInstance { id } => {
                self.pending.remove(&id);
                if let Some(r) = self.refs.get(id) {
                    if r != self.dom.root_ref() && self.dom.get_by_ref(r).is_some() {
                        let mut doomed = vec![r];
                        doomed.extend(self.dom.descendants_of(r).map(|i| i.referent()));
                        for d in &doomed {
                            self.refs.remove_ref(*d);
                        }
                        self.dom.destroy(r);
                    } else {
                        self.refs.remove_ref(r);
                    }
                }
            }
            RepOp::Reparent { id, parent } => {
                if let (Some(r), Some(p)) = (
                    self.refs.get(id).filter(|r| self.dom.get_by_ref(*r).is_some()),
                    if parent == 0 {
                        Some(self.dom.root_ref())
                    } else {
                        self.refs.get(parent).filter(|p| self.dom.get_by_ref(*p).is_some())
                    },
                ) {
                    if r != self.dom.root_ref() && r != p && !self.is_ancestor(r, p) {
                        self.dom.transfer_within(r, p);
                    }
                }
            }
            RepOp::NetAsset { key, data } => {
                let asset = rbx_types::NetAssetRef::new(data);
                for target in self.waiting_assets.remove(&key).unwrap_or_default() {
                    if self.waiting_asset_targets.get(&target) != Some(&key) { continue; }
                    self.waiting_asset_targets.remove(&target);
                    let (r, name) = target;
                    if let Some(inst) = self.dom.get_by_ref_mut(r) {
                        inst.properties.insert(name.into(), Variant::NetAssetRef(asset.clone()));
                        self.resolved.push(r);
                    }
                }
                self.net_assets.insert(key, asset);
            }
            RepOp::Services(list) => {
                for (id, class) in &list {
                    self.services.insert(*id, class.clone());
                }
                // Every listed service exists, as in Studio's DataModel: the
                // server never sends an empty one (ReplicatedFirst), and
                // children that arrived before the table attach to theirs.
                // One the server does send later fills this instance.
                for (id, _) in list {
                    self.service_instance(id);
                }
            }
            RepOp::Presence { .. } | RepOp::Event { .. } | RepOp::Unhandled { .. } | RepOp::Terrain { .. } => {}
        }
    }

    fn new_instance(
        &mut self,
        id: u64,
        class: String,
        parent: Option<u64>,
        props: Vec<(String, PropValue)>,
    ) {
        if let Some(reference) = self
            .refs
            .get(id)
            .filter(|r| self.dom.get_by_ref(*r).is_some())
        {
            // The same referent for an instance of another class: the server
            // holds two instances under one referent (a peer handed out an id
            // a saved instance already had). Which one an edit by that
            // referent reaches is unknown, so neither keeps it.
            let known = self.dom.get_by_ref(reference).map(|i| i.class.to_string());
            if known.as_deref().is_some_and(|c| c != class) {
                let parent_ref = parent.and_then(|p| self.refs.get(p)).filter(|p| self.dom.get_by_ref(*p).is_some()).unwrap_or(self.dom.root_ref());
                let second = self.insert_child(parent_ref, id, &class, &props);
                self.refs.mark_lost(second);
                self.refs.mark_lost(reference);
                self.conflicts.push((id, reference, second));
                return;
            }
            // A listed service made early for its children still names the
            // DataModel's referent when it arrives (see below).
            if let Some(pid) = parent.filter(|&p| class == "Workspace" && self.root_server_id.is_none() && self.refs.get(p).is_none()) {
                self.root_server_id = Some(pid);
                self.refs.insert(pid, self.dom.root_ref());
                self.drain_pending(pid);
            }
            self.apply_props(reference, &props);
            if let Some(parent) = parent
                .and_then(|p| self.refs.get(p))
                .filter(|p| self.dom.get_by_ref(*p).is_some())
            {
                if reference != self.dom.root_ref()
                    && reference != parent
                    && !self.is_ancestor(reference, parent)
                {
                    self.dom.transfer_within(reference, parent);
                }
            }
            return;
        }
        // The first parent-less instance is the DataModel root itself.
        let parent_ref = match parent {
            None => {
                if self.root_server_id.is_none() && class == "DataModel" {
                    self.root_server_id = Some(id);
                    self.refs.insert(id, self.dom.root_ref());
                    self.resolve_pending_refs(id, self.dom.root_ref());
                    self.apply_props(self.dom.root_ref(), &props);
                    self.drain_pending(id);
                    return;
                }
                self.dom.root_ref()
            }
            // (A referent whose instance was deleted since counts as not here:
            // inserting under it panicked the editor in a live join.)
            Some(pid) => match self.refs.get(pid).filter(|r| self.dom.get_by_ref(*r).is_some()) {
                Some(r) => r,
                // The wire never sends the DataModel itself: services arrive
                // with its referent as their parent (13 in the captured join).
                // Workspace's parent is always the DataModel, so bind it there.
                None if class == "Workspace" && self.root_server_id.is_none() => {
                    self.root_server_id = Some(pid);
                    self.refs.insert(pid, self.dom.root_ref());
                    self.drain_pending(pid);
                    self.dom.root_ref()
                }
                // A listed service the server never sends (ReplicatedFirst):
                // made here, as the native client makes its services.
                None if self.services.contains_key(&pid) => {
                    self.service_instance(pid)
                }
                None => {
                    // Parent not here yet: park it.
                    self.pending
                        .entry(pid)
                        .or_default()
                        .push(PendingInstance { id, class, props });
                    return;
                }
            },
        };
        let r = self.insert_child(parent_ref, id, &class, &props);
        self.drain_pending_into(id, r);
    }

    fn insert_child(
        &mut self,
        parent: Ref,
        id: u64,
        class: &str,
        props: &[(String, PropValue)],
    ) -> Ref {
        // Replication omits Name when it matches the native constructor default.
        // Native defaults can differ from the class name used by InstanceBuilder.
        let safe_class = if class.is_empty() { "Folder" } else { class };
        let default_name = default_instance_name(safe_class);
        let mut builder = InstanceBuilder::new(safe_class).with_name(default_name);
        // An explicit wire Name always wins, including an empty name.
        if let Some((_, PropValue::String(name))) = props.iter().find(|(k, _)| k == "Name") {
            builder = builder.with_name(name.clone());
        }
        let r = self.dom.insert(parent, builder);
        self.refs.insert(id, r);
        self.resolve_pending_refs(id, r);
        self.apply_props(r, props);
        r
    }

    fn apply_props(&mut self, r: Ref, props: &[(String, PropValue)]) {
        for (wire_name, value) in props {
            // Content properties (MeshContent, TextureContent …) keep their
            // own name for every class, MeshPart's too: Document::prop gives
            // the legacy name (TextureID) the twin's id as a string, as
            // Studio reads it. (Stored under TextureID, MeshPart.TextureID
            // read a Content and TextureContent the empty default: captured
            // run r1.) A legacy value kept beside it would win in readers.
            if wire_name.ends_with("Content") {
                if let Some(inst) = self.dom.get_by_ref_mut(r) {
                    for legacy in content_legacy_names(wire_name) {
                        inst.properties.remove(&rbx_dom_weak::ustr(legacy));
                    }
                }
            }
            let name = match wire_name.as_str() {
                "size" => "Size",
                "shape" => "Shape",
                "formFactorRaw" => "FormFactor",
                "Color3uint8" => "Color",
                "MaterialVariantSerialized" => "MaterialVariant",
                "CollisionGroupReplicate" => "CollisionGroup",
                "AttributesReplicate" => "Attributes",
                "RenderFidelityReplicate" => "RenderFidelity",
                _ => wire_name.as_str(),
            };
            let name = &name.to_owned();
            if let PropValue::Ref(id) = value {
                // A later update supersedes any unresolved earlier reference.
                self.pending_ref_targets.remove(&(r, name.clone()));
                let resolved = id.and_then(|id| self.refs.get(id));
                if let Some(id) = id.filter(|_| resolved.is_none()) {
                    self.pending_refs
                        .entry(id)
                        .or_default()
                        .push((r, name.clone()));
                    self.pending_ref_targets.insert((r, name.clone()), id);
                }
                if let Some(inst) = self.dom.get_by_ref_mut(r) {
                    inst.properties.insert(
                        name.clone().into(),
                        Variant::Ref(resolved.unwrap_or_else(Ref::none)),
                    );
                }
            } else if let Some(inst) = self.dom.get_by_ref_mut(r) {
                if name == "Name" {
                    if let PropValue::String(value) = value {
                        inst.name = value.clone();
                        continue;
                    }
                }
                // A union's geometry handle: its contents if they've arrived
                // on the 0xa5 channel, else wait for them. A later value
                // supersedes an earlier unresolved one.
                if let PropValue::NetAssetHandle(handle) = value {
                    let target = (r, name.clone());
                    self.waiting_asset_targets.remove(&target);
                    match handle.map(|id| (id, self.net_assets.get(&id))) {
                        Some((_, Some(asset))) => {
                            inst.properties.insert(name.clone().into(), Variant::NetAssetRef(asset.clone()));
                        }
                        Some((id, None)) => {
                            inst.properties.remove(&rbx_dom_weak::ustr(name));
                            self.waiting_asset_targets.insert(target.clone(), id);
                            self.waiting_assets.entry(id).or_default().push(target);
                        }
                        None => {
                            inst.properties.remove(&rbx_dom_weak::ustr(name));
                        }
                    }
                    continue;
                }
                if let Some(value) = to_variant(value, name) {
                    // Studio keeps one time of day and the wire carries only
                    // TimeOfDay: a ClockTime kept beside it locally would
                    // win over the server's new value in every reader.
                    if name == "TimeOfDay" && inst.class.as_str() == "Lighting" {
                        inst.properties.remove(&rbx_dom_weak::ustr("ClockTime"));
                    }
                    inst.properties.insert(name.clone().into(), value);
                }
            }
        }
    }

    fn resolve_pending_refs(&mut self, id: u64, referent: Ref) {
        if let Some(waiting) = self.pending_refs.remove(&id) {
            for (target, name) in waiting {
                if self.pending_ref_targets.get(&(target, name.clone())) != Some(&id) {
                    continue;
                }
                self.pending_ref_targets.remove(&(target, name.clone()));
                if let Some(inst) = self.dom.get_by_ref_mut(target) {
                    inst.properties.insert(name.into(), Variant::Ref(referent));
                }
            }
        }
    }

    /// A parent `id` now exists at `parent_ref`: attach any parked children.
    fn drain_pending_into(&mut self, id: u64, parent_ref: Ref) {
        if let Some(children) = self.pending.remove(&id) {
            for c in children {
                // Its referent already names an instance of its class: a
                // listed service made early for children that came first.
                // The server has one; its record fills that one (a second
                // copy held the properties while lookups by name found the
                // first: Lighting without its TimeOfDay).
                let existing = self.refs.get(c.id).filter(|r| self.dom.get_by_ref(*r).is_some_and(|i| i.class == c.class.as_str()));
                let r = match existing {
                    Some(r) => {
                        self.apply_props(r, &c.props);
                        if r != self.dom.root_ref()
                            && r != parent_ref
                            && !self.is_ancestor(r, parent_ref)
                        {
                            self.dom.transfer_within(r, parent_ref);
                        }
                        r
                    }
                    None => self.insert_child(parent_ref, c.id, &c.class, &c.props),
                };
                self.drain_pending_into(c.id, r);
            }
        }
    }
    /// The live instance of listed service `id`, made under the root (or an
    /// existing unbound one of its class bound) on first use.
    fn service_instance(&mut self, id: u64) -> Ref {
        if let Some(r) = self.refs.get(id).filter(|r| self.dom.get_by_ref(*r).is_some()) {
            return r;
        }
        let class = self.services[&id].clone();
        let root = self.dom.root_ref();
        let existing = self.dom.root().children().iter().copied().find(|&c| {
            self.refs.server_id(c).is_none() && self.dom.get_by_ref(c).is_some_and(|i| i.class == class.as_str())
        });
        let r = match existing {
            Some(r) => {
                self.refs.insert(id, r);
                self.resolve_pending_refs(id, r);
                r
            }
            None => self.insert_child(root, id, &class, &[("Name".into(), PropValue::String(class.clone()))]),
        };
        self.drain_pending_into(id, r);
        r
    }

    fn drain_pending(&mut self, id: u64) {
        let r = self.refs.get(id).unwrap_or(self.dom.root_ref());
        self.drain_pending_into(id, r);
    }

    /// True when `ancestor` is `node` or an ancestor of `node` in the DOM.
    /// Guards `WeakDom::transfer_within` against cyclic parent references in
    /// corrupted replication streams.
    fn is_ancestor(&self, ancestor: Ref, mut node: Ref) -> bool {
        let mut hops = 0usize;
        while let Some(inst) = self.dom.get_by_ref(node) {
            if node == ancestor {
                return true;
            }
            let parent = inst.parent();
            if parent.is_none() || parent == node || hops > 4096 {
                break;
            }
            node = parent;
            hops += 1;
        }
        false
    }

    /// Recovers any instances still parked because their parent never arrived
    /// (for example when a parent record was corrupted or skipped) by attaching
    /// them under Workspace (or the DataModel root if Workspace does not exist).
    /// Returns the number of instances attached.
    pub fn recover_orphans(&mut self) -> usize {
        if self.pending.is_empty() {
            return 0;
        }
        let fallback_parent = self
            .dom
            .root()
            .children()
            .iter()
            .copied()
            .find(|&c| self.dom.get_by_ref(c).is_some_and(|i| i.class == "Workspace"))
            .unwrap_or_else(|| self.dom.root_ref());
        let pending = std::mem::take(&mut self.pending);
        let mut recovered = 0usize;
        let mut queue: Vec<PendingInstance> = Vec::new();
        for (_missing_parent, children) in pending {
            queue.extend(children);
        }
        for c in queue {
            if self.refs.get(c.id).is_some_and(|r| self.dom.get_by_ref(r).is_some()) {
                continue;
            }
            let r = self.insert_child(fallback_parent, c.id, &c.class, &c.props);
            recovered += 1;
            self.drain_pending_into(c.id, r);
        }
        recovered
    }
}

/// The legacy names whose Content twin is `twin` (the inverse of
/// `rustudio_core::doc::content_twin`, which this crate can't depend on).
fn content_legacy_names(twin: &str) -> &'static [&'static str] {
    match twin {
        "MeshContent" => &["MeshId"],
        "TextureContent" => &["TextureID", "TextureId", "Texture"],
        "VideoContent" => &["Video"],
        "CursorIconContent" => &["CursorIcon"],
        "ActivatedCursorIconContent" => &["ActivatedCursorIcon"],
        "ShirtTemplateContent" => &["ShirtTemplate"],
        "PantsTemplateContent" => &["PantsTemplate"],
        "GraphicContent" => &["Graphic"],
        "ImageContent" => &["Image"],
        "ColorMapContent" => &["ColorMap"],
        "NormalMapContent" => &["NormalMap"],
        "MetalnessMapContent" => &["MetalnessMap"],
        "RoughnessMapContent" => &["RoughnessMap"],
        "AudioContent" => &["SoundId", "Asset"],
        "AnimationContent" => &["AnimationId"],
        "SkyboxBackContent" => &["SkyboxBk"],
        "SkyboxDownContent" => &["SkyboxDn"],
        "SkyboxFrontContent" => &["SkyboxFt"],
        "SkyboxLeftContent" => &["SkyboxLf"],
        "SkyboxRightContent" => &["SkyboxRt"],
        "SkyboxUpContent" => &["SkyboxUp"],
        "SunTextureContent" => &["SunTextureId"],
        "MoonTextureContent" => &["MoonTextureId"],
        _ => &[],
    }
}

/// The Name an instance has when the wire leaves it out: the class's
/// constructor default (Studio 0.748; the same table as
/// `rustudio_core::doc::default_instance_name`, which this crate can't
/// depend on: the app crate's test keeps the two equal).
pub fn default_instance_name(class: &str) -> &str {
    match class {
        "BindableEvent" => "Event",
        "BindableFunction" => "Function",
        "WedgePart" => "Wedge",
        "CornerWedgePart" => "CornerWedge",
        "UnionOperation" => "Union",
        "BloomEffect" => "Bloom",
        "BlurEffect" => "Blur",
        "ColorCorrectionEffect" => "ColorCorrection",
        "ColorGradingEffect" => "ColorGrading",
        "DepthOfFieldEffect" => "DepthOfField",
        "SunRaysEffect" => "SunRays",
        "TouchTransmitter" => "TouchInterest",
        // Measured 2026-11-21: Instance.new(class).Name in Studio for every
        // creatable class (measured in Studio).
        "AnimationGraphDefinition" | "AnimationNodeDefinition" | "AnimationValueNodeDefinition" |
        "AnimationValueOutputDefinition" | "Annotation" | "AudioSearchParams" |
        "BubbleChatMessageProperties" | "CompositeValueCurve" | "CurveAnimation" |
        "DataStoreGetOptions" | "DataStoreIncrementOptions" | "DataStoreOptions" |
        "DataStoreSetOptions" | "EulerRotationCurve" | "ExperienceInviteOptions" | "FloatCurve" |
        "GetTextBoundsParams" | "HiddenSurfaceRemovalAsset" | "HumanoidController" | "MarkerCurve" |
        "PartOperationAsset" | "PluginAction" | "ReflectionMetadata" | "ReflectionMetadataCallbacks" |
        "ReflectionMetadataClass" | "ReflectionMetadataClasses" | "ReflectionMetadataEnum" |
        "ReflectionMetadataEnumItem" | "ReflectionMetadataEnums" | "ReflectionMetadataEvents" |
        "ReflectionMetadataFunctions" | "ReflectionMetadataMember" | "ReflectionMetadataProperties" |
        "ReflectionMetadataYieldFunctions" | "RotationCurve" | "StateMachineTransitionDefinition" |
        "TeleportOptions" | "TextChatMessageProperties" | "ValueCurve" | "Vector3Curve" |
        "VehicleController" | "VisualizationMode" | "VisualizationModeCategory" | "WorkspaceAnnotation" => "Instance",
        "BinaryStringValue" | "BoolValue" | "BrickColorValue" | "CFrameValue" | "Color3Value" |
        "IntValue" | "NumberValue" | "ObjectValue" | "RayValue" | "StringValue" | "Vector3Value" => "Value",
        "BlockMesh" | "FileMesh" | "SpecialMesh" => "Mesh",
        "Pants" | "Shirt" => "Clothing",
        "BodyColors" => "Body Colors",
        "GeneratedFolder" => "Folder",
        "IntersectOperation" => "Intersection",
        "NegateOperation" => "NegativePart",
        "NumberPose" => "Pose",
        "ShirtGraphic" => "Shirt Graphic",
        "TrussPart" => "Truss",
        _ => class,
    }
}

/// The wire value for an editor value whose wire form isn't one of the plain
/// `PropValue`s: the inverse of [`typed_variant`] (plus Content, BrickColor,
/// OptionalCFrame and Tags), so these edits reach a Team Create server. The
/// writer picks the bytes' framing from the server's schema type.
pub fn typed_value(v: &Variant) -> Option<PropValue> {
    let mut b = Vec::new();
    let mut f = |x: f32| b.extend_from_slice(&x.to_le_bytes());
    let typed = |ty: u8, bytes: Vec<u8>| Some(PropValue::Typed { ty, bytes });
    match v {
        Variant::UDim(u) => {
            f(u.scale);
            b.extend_from_slice(&u.offset.to_le_bytes());
            typed(0x0d, b)
        }
        Variant::UDim2(u) => {
            for d in [u.x, u.y] {
                b.extend_from_slice(&d.scale.to_le_bytes());
                b.extend_from_slice(&d.offset.to_le_bytes());
            }
            typed(0x0e, b)
        }
        Variant::Ray(r) => {
            for x in [
                r.origin.x,
                r.origin.y,
                r.origin.z,
                r.direction.x,
                r.direction.y,
                r.direction.z,
            ] {
                f(x);
            }
            typed(0x0f, b)
        }
        Variant::Faces(faces) => {
            b.extend_from_slice(&u32::from(faces.bits()).to_le_bytes());
            typed(0x10, b)
        }
        Variant::Axes(axes) => {
            b.extend_from_slice(&u32::from(axes.bits()).to_le_bytes());
            typed(0x11, b)
        }
        Variant::BrickColor(c) => {
            b.extend_from_slice(&(*c as u16).to_le_bytes());
            typed(0x12, b)
        }
        Variant::Vector2int16(v) => {
            for c in [v.x, v.y] {
                b.extend_from_slice(&c.to_le_bytes());
            }
            typed(0x18, b)
        }
        Variant::Vector3int16(v) => {
            for c in [v.x, v.y, v.z] {
                b.extend_from_slice(&c.to_le_bytes());
            }
            typed(0x19, b)
        }
        Variant::NumberSequence(s) => {
            let mut kps: Vec<rbx_types::NumberSequenceKeypoint> = s
                .keypoints
                .iter()
                .map(|k| {
                    let t = if k.time.is_finite() { k.time.clamp(0.0, 1.0) } else { 0.0 };
                    let v = if k.value.is_finite() { k.value } else { 0.0 };
                    let e = if k.envelope.is_finite() { k.envelope.max(0.0) } else { 0.0 };
                    rbx_types::NumberSequenceKeypoint::new(t, v, e)
                })
                .collect();
            kps.sort_by(|a, b| a.time.total_cmp(&b.time));
            if kps.is_empty() {
                kps.push(rbx_types::NumberSequenceKeypoint::new(0.0, 0.0, 0.0));
                kps.push(rbx_types::NumberSequenceKeypoint::new(1.0, 0.0, 0.0));
            } else if kps.len() >= 2 {
                if kps[0].time > 0.0 {
                    let first = kps[0];
                    kps.insert(0, rbx_types::NumberSequenceKeypoint::new(0.0, first.value, first.envelope));
                } else {
                    kps[0].time = 0.0;
                }
                if kps.last().unwrap().time < 1.0 {
                    let last = *kps.last().unwrap();
                    kps.push(rbx_types::NumberSequenceKeypoint::new(1.0, last.value, last.envelope));
                } else {
                    kps.last_mut().unwrap().time = 1.0;
                }
            }
            for k in &kps {
                f(k.time);
                f(k.value);
                f(k.envelope);
            }
            typed(0x23, b)
        }
        Variant::ColorSequence(s) => {
            let mut kps: Vec<rbx_types::ColorSequenceKeypoint> = s
                .keypoints
                .iter()
                .map(|k| {
                    let t = if k.time.is_finite() { k.time.clamp(0.0, 1.0) } else { 0.0 };
                    let c = rbx_types::Color3::new(
                        if k.color.r.is_finite() { k.color.r.clamp(0.0, 1.0) } else { 1.0 },
                        if k.color.g.is_finite() { k.color.g.clamp(0.0, 1.0) } else { 1.0 },
                        if k.color.b.is_finite() { k.color.b.clamp(0.0, 1.0) } else { 1.0 },
                    );
                    rbx_types::ColorSequenceKeypoint::new(t, c)
                })
                .collect();
            kps.sort_by(|a, b| a.time.total_cmp(&b.time));
            if kps.is_empty() {
                let white = rbx_types::Color3::new(1.0, 1.0, 1.0);
                kps.push(rbx_types::ColorSequenceKeypoint::new(0.0, white));
                kps.push(rbx_types::ColorSequenceKeypoint::new(1.0, white));
            } else if kps.len() >= 2 {
                if kps[0].time > 0.0 {
                    let first = kps[0];
                    kps.insert(0, rbx_types::ColorSequenceKeypoint::new(0.0, first.color));
                } else {
                    kps[0].time = 0.0;
                }
                if kps.last().unwrap().time < 1.0 {
                    let last = *kps.last().unwrap();
                    kps.push(rbx_types::ColorSequenceKeypoint::new(1.0, last.color));
                } else {
                    kps.last_mut().unwrap().time = 1.0;
                }
            }
            for k in &kps {
                f(k.time);
                f(k.color.r);
                f(k.color.g);
                f(k.color.b);
                f(0.0);
            }
            typed(0x26, b)
        }
        Variant::NumberRange(r) => {
            f(r.min);
            f(r.max);
            typed(0x25, b)
        }
        Variant::Rect(r) => {
            f(r.min.x);
            f(r.min.y);
            f(r.max.x);
            f(r.max.y);
            typed(0x28, b)
        }
        Variant::PhysicalProperties(rbx_types::PhysicalProperties::Default) => typed(0x29, b),
        Variant::PhysicalProperties(rbx_types::PhysicalProperties::Custom(c)) => {
            for x in [c.density(), c.friction(), c.elasticity(), c.friction_weight(), c.elasticity_weight(), c.acoustic_absorption()] {
                f(x);
            }
            typed(0x29, b)
        }
        Variant::Region3(r) => {
            for x in [r.min.x, r.min.y, r.min.z, r.max.x, r.max.y, r.max.z] {
                f(x);
            }
            typed(0x2a, b)
        }
        Variant::Region3int16(r) => {
            for c in [r.min.x, r.min.y, r.min.z, r.max.x, r.max.y, r.max.z] {
                b.extend_from_slice(&c.to_le_bytes());
            }
            typed(0x2b, b)
        }
        Variant::OptionalCFrame(None) => typed(0x32, b),
        Variant::OptionalCFrame(Some(cf)) => {
            for x in [
                cf.position.x,
                cf.position.y,
                cf.position.z,
                cf.orientation.x.x,
                cf.orientation.x.y,
                cf.orientation.x.z,
                cf.orientation.y.x,
                cf.orientation.y.y,
                cf.orientation.y.z,
                cf.orientation.z.x,
                cf.orientation.z.y,
                cf.orientation.z.z,
            ] {
                f(x);
            }
            typed(0x32, b)
        }
        Variant::UniqueId(id) => {
            b.extend_from_slice(&(id.random() as u64).to_le_bytes());
            b.extend_from_slice(&id.time().to_le_bytes());
            b.extend_from_slice(&id.index().to_le_bytes());
            typed(0x34, b)
        }
        Variant::Font(font) => {
            b.extend_from_slice(&font.weight.as_u16().to_le_bytes());
            b.push(font.style.as_u8());
            b.extend_from_slice(&(font.family.len() as u32).to_le_bytes());
            b.extend_from_slice(font.family.as_bytes());
            let face = font.cached_face_id.as_deref().unwrap_or("");
            b.extend_from_slice(&(face.len() as u32).to_le_bytes());
            b.extend_from_slice(face.as_bytes());
            typed(0x36, b)
        }
        Variant::SecurityCapabilities(caps) => {
            b.extend_from_slice(&caps.bits().to_le_bytes());
            typed(0x37, b)
        }
        Variant::Content(c) => match c.value() {
            rbx_types::ContentType::Uri(u) => Some(PropValue::String(u.clone())),
            rbx_types::ContentType::Object(_) => None,
            _ => Some(PropValue::String(String::new())),
        },
        Variant::ContentId(c) => Some(PropValue::String(c.as_str().to_string())),
        Variant::Tags(t) => Some(PropValue::SharedString(t.encode())),
        Variant::MaterialColors(v) => Some(PropValue::BinaryString(v.encode())),
        _ => None,
    }
}

/// The Roblox value for a `PropValue:Typed` payload (docs/TEAMCREATE.md "Property
/// value encodings"). Before this, these types were kept raw and dropped, so
/// live instances fell back to class defaults: every ParticleEmitter's
/// Size / Transparency / Color / Lifetime / Speed, every GUI's UDim2, Fonts
/// and CustomPhysicalProperties.
pub(crate) fn typed_variant(ty: u8, b: &[u8]) -> Option<Variant> {
    use rbx_types as t;
    let f = |i: usize| -> Option<f32> { Some(f32::from_le_bytes(b.get(i * 4..i * 4 + 4)?.try_into().ok()?)) };
    let i32_at = |o: usize| -> Option<i32> { Some(i32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?)) };
    let u32_at = |o: usize| -> Option<u32> { Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?)) };
    let i16_at = |o: usize| -> Option<i16> { Some(i16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?)) };
    Some(match ty {
        0x0d => Variant::UDim(t::UDim::new(f(0)?, i32_at(4)?)),
        0x0e => Variant::UDim2(t::UDim2::new(
            t::UDim::new(f(0)?, i32_at(4)?),
            t::UDim::new(f(2)?, i32_at(12)?),
        )),
        0x0f => Variant::Ray(t::Ray::new(
            t::Vector3::new(f(0)?, f(1)?, f(2)?),
            t::Vector3::new(f(3)?, f(4)?, f(5)?),
        )),
        0x10 => Variant::Faces(t::Faces::from_bits((u32_at(0)? as u8) & 0x3f)?),
        0x11 => Variant::Axes(t::Axes::from_bits((u32_at(0)? as u8) & 0x07)?),
        0x12 => {
            let n = u16::from_le_bytes(b.get(0..2)?.try_into().ok()?);
            Variant::BrickColor(t::BrickColor::from_number(n)?)
        }
        0x18 => Variant::Vector2int16(t::Vector2int16::new(i16_at(0)?, i16_at(2)?)),
        0x19 => Variant::Vector3int16(t::Vector3int16::new(i16_at(0)?, i16_at(2)?, i16_at(4)?)),
        0x23 => Variant::NumberSequence(t::NumberSequence {
            keypoints: b
                .chunks_exact(12)
                .map(|k| {
                    let g = |i: usize| f32::from_le_bytes(k[i * 4..i * 4 + 4].try_into().unwrap());
                    t::NumberSequenceKeypoint::new(g(0), g(1), g(2))
                })
                .collect(),
        }),
        0x26 => Variant::ColorSequence(t::ColorSequence {
            keypoints: b
                .chunks_exact(20)
                .map(|k| {
                    let g = |i: usize| f32::from_le_bytes(k[i * 4..i * 4 + 4].try_into().unwrap());
                    t::ColorSequenceKeypoint::new(g(0), t::Color3::new(g(1), g(2), g(3)))
                })
                .collect(),
        }),
        0x25 => Variant::NumberRange(t::NumberRange::new(f(0)?, f(1)?)),
        0x28 => Variant::Rect(t::Rect::new(t::Vector2::new(f(0)?, f(1)?), t::Vector2::new(f(2)?, f(3)?))),
        0x29 => match b.len() {
            0 => Variant::PhysicalProperties(t::PhysicalProperties::Default),
            _ => Variant::PhysicalProperties(t::PhysicalProperties::Custom(
                t::CustomPhysicalProperties::new(
                    f(0)?, f(1)?, f(2)?, f(3)?, f(4)?,
                    // AcousticAbsorption: its own field when sent (flag bit 1), else Roblox's default 1.
                    if b.len() >= 24 { f(5)? } else { 1.0 },
                ),
            )),
        },
        0x2a => Variant::Region3(t::Region3::new(
            t::Vector3::new(f(0)?, f(1)?, f(2)?),
            t::Vector3::new(f(3)?, f(4)?, f(5)?),
        )),
        0x2b => Variant::Region3int16(t::Region3int16::new(
            t::Vector3int16::new(i16_at(0)?, i16_at(2)?, i16_at(4)?),
            t::Vector3int16::new(i16_at(6)?, i16_at(8)?, i16_at(10)?),
        )),
        0x32 => match b.len() {
            0 => Variant::OptionalCFrame(None),
            48 => Variant::OptionalCFrame(Some(t::CFrame::new(
                t::Vector3::new(f(0)?, f(1)?, f(2)?),
                t::Matrix3::new(
                    t::Vector3::new(f(3)?, f(4)?, f(5)?),
                    t::Vector3::new(f(6)?, f(7)?, f(8)?),
                    t::Vector3::new(f(9)?, f(10)?, f(11)?),
                ),
            ))),
            _ => return None,
        },
        0x34 => {
            let random = u64::from_le_bytes(b.get(0..8)?.try_into().ok()?) as i64;
            let time = u32_at(8)?;
            let index = u32_at(12)?;
            Variant::UniqueId(t::UniqueId::new(index, time, random))
        }
        0x36 => {
            let weight = u16::from_le_bytes(b.get(0..2)?.try_into().ok()?);
            let style = *b.get(2)?;
            let n = u32::from_le_bytes(b.get(3..7)?.try_into().ok()?) as usize;
            let family = std::str::from_utf8(b.get(7..7 + n)?).ok()?;
            let o = 7 + n;
            let m = u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?) as usize;
            let face = std::str::from_utf8(b.get(o + 4..o + 4 + m)?).ok()?;
            let mut font = t::Font::new(
                family,
                t::FontWeight::from_u16(weight).unwrap_or_default(),
                t::FontStyle::from_u8(style).unwrap_or_default(),
            );
            if !face.is_empty() {
                font.cached_face_id = Some(face.to_string());
            }
            Variant::Font(font)
        }
        0x37 => {
            let bits = u64::from_le_bytes(b.get(0..8)?.try_into().ok()?);
            Variant::SecurityCapabilities(t::SecurityCapabilities::from_bits(bits))
        }
        _ => return None,
    })
}

fn to_variant(v: &PropValue, name: &str) -> Option<Variant> {
    // The wire interns Tags as a SharedString; the DOM/file type is Tags.
    if name == "Tags" {
        let bytes = match v {
            PropValue::String(text) => text.as_bytes(),
            PropValue::BinaryString(bytes) | PropValue::SharedString(bytes)
            | PropValue::CachedSharedString { bytes, .. } => bytes.as_slice(),
            _ => return None,
        };
        return Some(Variant::Tags(rbx_types::Tags::decode(bytes).ok()?));
    }
    if name.ends_with("Content") || matches!(name, "MeshId" | "TextureID" | "HSRAssetId") {
        if let PropValue::String(uri) = v {
            return Some(Variant::Content(if uri.is_empty() {
                rbx_types::Content::default()
            } else {
                rbx_types::Content::from_uri(uri.clone())
            }));
        }
    }
    if name == "MaterialColors" {
        let bytes = match v {
            PropValue::String(text) => text.as_bytes(),
            PropValue::BinaryString(bytes)
            | PropValue::SharedString(bytes)
            | PropValue::CachedSharedString { bytes, .. } => bytes.as_slice(),
            _ => return None,
        };
        return Some(Variant::BinaryString(bytes.to_vec().into()));
    }
    if name=="Attributes" {
        let bytes=match v {
            PropValue::String(text)=>text.as_bytes(),
            PropValue::BinaryString(bytes) | PropValue::SharedString(bytes) | PropValue::CachedSharedString { bytes, .. }=>bytes.as_slice(),
            _=>return None,
        };
        let attributes=if bytes.is_empty() {rbx_types::Attributes::new()} else {rbx_types::Attributes::from_reader(bytes).ok()?};
        return Some(Variant::Attributes(attributes));
    }
    if let PropValue::Typed { ty, bytes } = v {
        return typed_variant(*ty, bytes);
    }
    let variant = match v {
        PropValue::Bool(b) => Variant::Bool(*b),
        PropValue::Int(i) => i32::try_from(*i).map(Variant::Int32).unwrap_or(Variant::Int64(*i)),
        PropValue::Int64(i) => Variant::Int64(*i),
        PropValue::Float(f) => Variant::Float64(*f),
        PropValue::Float32(f) => Variant::Float32(*f),
        PropValue::String(s) => Variant::String(s.clone()),
        PropValue::BinaryString(bytes)=>Variant::BinaryString(bytes.clone().into()),
        PropValue::SharedString(bytes) | PropValue::CachedSharedString { bytes, .. }
            if name == "Source" =>
        {
            Variant::String(String::from_utf8_lossy(bytes).into_owned())
        }
        PropValue::SharedString(bytes) | PropValue::CachedSharedString { bytes, .. } => {
            Variant::SharedString(rbx_types::SharedString::new(bytes.clone()))
        }
        PropValue::Enum(e) => Variant::Enum(rbx_types::Enum::from_u32(*e)),
        PropValue::Vector2([x, y]) => Variant::Vector2(rbx_types::Vector2::new(*x, *y)),
        PropValue::Vector3([x, y, z]) => Variant::Vector3(rbx_types::Vector3::new(*x, *y, *z)),
        PropValue::Color3([r, g, b]) => Variant::Color3(rbx_types::Color3::new(*r, *g, *b)),
        PropValue::Color3uint8([r, g, b]) => {
            Variant::Color3uint8(rbx_types::Color3uint8::new(*r, *g, *b))
        }
        PropValue::CFrame { pos, rot } => Variant::CFrame(rbx_types::CFrame::new(
            rbx_types::Vector3::new(pos[0], pos[1], pos[2]),
            rbx_types::Matrix3::new(
                rbx_types::Vector3::new(rot[0], rot[1], rot[2]),
                rbx_types::Vector3::new(rot[3], rot[4], rot[5]),
                rbx_types::Vector3::new(rot[6], rot[7], rot[8]),
            ),
        )),
        PropValue::Ref(_) | PropValue::NetAssetHandle(_) | PropValue::Raw(_) | PropValue::Typed { .. } | PropValue::SharedHash(_) | PropValue::Array(_) | PropValue::Dictionary(_) => return None,
    };
    Some(match (name, variant) {
        ("WorldPivotData", Variant::CFrame(cf)) => Variant::OptionalCFrame(Some(cf)),
        (_, value) => value,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A collaborator's new instance naming a parent this client already
    /// deleted is parked, not inserted (inserting under the stale referent
    /// panicked the editor in a live join).
    #[test]
    fn new_instance_under_a_deleted_parent_does_not_panic() {
        let mut m = LiveModel::new();
        m.apply(RepOp::NewInstance { id: 1, class: "DataModel".into(), parent: None, props: vec![] });
        m.apply(RepOp::NewInstance { id: 2, class: "Workspace".into(), parent: Some(1), props: vec![] });
        m.apply(RepOp::NewInstance { id: 3, class: "Folder".into(), parent: Some(2), props: vec![] });
        m.apply(RepOp::DeleteInstance { id: 3 });
        m.apply(RepOp::NewInstance { id: 4, class: "Part".into(), parent: Some(3), props: vec![] });
        assert!(m.dom.descendants().all(|i| i.class.as_str() != "Part"));
    }

    #[test]
    fn live_mesh_group_keeps_the_mesh_child_name() {
        let mut model = LiveModel::new();
        for (id, class, parent, name) in [
            (1, "DataModel", None, None),
            (2, "Model", Some(1), Some("MeshGroup")),
            (3, "Part", Some(2), Some("Handle")),
            (4, "SpecialMesh", Some(3), None),
            (5, "SpecialMesh", Some(3), Some("CustomMesh")),
        ] {
            model.apply(RepOp::NewInstance {
                id,
                class: class.into(),
                parent,
                props: name
                    .map(|name| ("Name".into(), PropValue::String(name.into())))
                    .into_iter()
                    .collect(),
            });
        }

        let mesh_group = model.reference(2).unwrap();
        let mut dom = model.dom;
        let clone = dom.clone_within(mesh_group);
        let handle = dom.get_by_ref(clone).unwrap().children()[0];
        let meshes: Vec<_> = dom
            .get_by_ref(handle)
            .unwrap()
            .children()
            .iter()
            .map(|child| dom.get_by_ref(*child).unwrap().name.as_str())
            .collect();
        assert_eq!(meshes, ["Mesh", "CustomMesh"]);
    }

    #[test]
    fn omitted_names_use_constructor_defaults_and_explicit_names_win() {
        let mut m = LiveModel::new();
        for (class, expected) in [("BindableEvent", "Event"), ("BindableFunction", "Function"), ("WedgePart", "Wedge"), ("CornerWedgePart", "CornerWedge"), ("UnionOperation", "Union"), ("Part", "Part"), ("LocalScript", "LocalScript"), ("IntValue", "Value"), ("SpecialMesh", "Mesh"), ("BodyColors", "Body Colors"), ("TrussPart", "Truss"), ("TeleportOptions", "Instance")] {
            let r = m.insert_child(m.dom.root_ref(), 1, class, &[]);
            assert_eq!(m.dom.get_by_ref(r).unwrap().name, expected);
            let r = m.insert_child(m.dom.root_ref(), 2, class, &[("Name".into(), PropValue::String("".into()))]);
            assert_eq!(m.dom.get_by_ref(r).unwrap().name, "");
        }
    }

    /// MeshPart's TextureContent stays TextureContent (Document::prop reads
    /// TextureID through it, as a string), and replaces a kept TextureID.
    #[test]
    fn mesh_part_content_keeps_its_name() {
        let mut m = LiveModel::new();
        m.apply(RepOp::NewInstance { id: 1, class: "DataModel".into(), parent: None, props: vec![] });
        m.apply(RepOp::NewInstance { id: 2, class: "MeshPart".into(), parent: Some(1), props: vec![] });
        let r = m.reference(2).unwrap();
        m.dom.get_by_ref_mut(r).unwrap().properties.insert(rbx_dom_weak::ustr("TextureID"), Variant::String("old".into()));
        m.apply(RepOp::ChangeProperty { id: 2, name: "TextureContent".into(), value: PropValue::String("rbxassetid://12345678".into()) });
        let props = &m.dom.get_by_ref(r).unwrap().properties;
        assert!(props.get(&rbx_dom_weak::ustr("TextureID")).is_none());
        assert_eq!(
            props.get(&rbx_dom_weak::ustr("TextureContent")),
            Some(&Variant::Content(rbx_types::Content::from_uri("rbxassetid://12345678")))
        );
    }

    /// SetAttribute(name, nil) arrives as the nil type byte alone (captured
    /// run r1, the attributes step): it removes the attribute.
    #[test]
    fn a_nil_attribute_body_removes_it() {
        let mut m = LiveModel::new();
        m.apply(RepOp::NewInstance { id: 1, class: "DataModel".into(), parent: None, props: vec![] });
        m.apply(RepOp::NewInstance { id: 2, class: "Folder".into(), parent: Some(1), props: vec![] });
        let attrs = |m: &LiveModel| match m.dom.get_by_ref(m.reference(2).unwrap()).unwrap().properties.get(&rbx_dom_weak::ustr("Attributes")) {
            Some(Variant::Attributes(a)) => a.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>(),
            _ => vec![],
        };
        m.apply(RepOp::ChangeAttribute { id: 2, name: "a_bool".into(), value: vec![0x03, 1] });
        m.apply(RepOp::ChangeAttribute { id: 2, name: "b".into(), value: vec![0x03, 0] });
        assert_eq!(attrs(&m), ["a_bool", "b"]);
        m.apply(RepOp::ChangeAttribute { id: 2, name: "a_bool".into(), value: vec![0x01] });
        assert_eq!(attrs(&m), ["b"]);
    }

    /// Every listed service exists, as in Studio (the server never sends an
    /// empty ReplicatedFirst); one the server sends later fills that one.
    #[test]
    fn listed_services_exist_and_their_records_fill_them() {
        let mut m = LiveModel::new();
        m.apply(RepOp::Services(vec![(0x20, "ReplicatedFirst".into()), (0x21, "Lighting".into()), (0xe, "Workspace".into())]));
        let count = |m: &LiveModel, class: &str| m.dom.descendants().filter(|i| i.class.as_str() == class).count();
        assert_eq!(count(&m, "ReplicatedFirst"), 1);
        let rf = m.reference(0x20).unwrap();
        assert_eq!(m.dom.get_by_ref(rf).unwrap().name, "ReplicatedFirst");
        assert_eq!(m.dom.get_by_ref(rf).unwrap().parent(), m.dom.root_ref());
        // The services arrive with the DataModel's referent as their parent.
        m.apply(RepOp::NewInstance { id: 0xe, class: "Workspace".into(), parent: Some(0xd), props: vec![] });
        m.apply(RepOp::NewInstance {
            id: 0x21,
            class: "Lighting".into(),
            parent: Some(0xd),
            props: vec![("GlobalShadows".into(), PropValue::Bool(true))],
        });
        m.apply(RepOp::NewInstance { id: 0x30, class: "Folder".into(), parent: Some(0x20), props: vec![] });
        assert_eq!(count(&m, "Lighting"), 1);
        assert_eq!(count(&m, "Workspace"), 1);
        let lighting = m.reference(0x21).unwrap();
        assert_eq!(m.dom.get_by_ref(lighting).unwrap().parent(), m.dom.root_ref());
        assert_eq!(m.dom.get_by_ref(lighting).unwrap().properties.get(&rbx_dom_weak::ustr("GlobalShadows")), Some(&Variant::Bool(true)));
        assert_eq!(m.dom.get_by_ref(m.reference(0x30).unwrap()).unwrap().parent(), rf);
    }

    #[test]
    fn local_create_echo_updates_the_existing_instance() {
        let mut m = LiveModel::new();
        m.apply(RepOp::NewInstance {
            id: 1,
            class: "DataModel".into(),
            parent: None,
            props: vec![],
        });
        let r = m.dom.insert(
            m.dom.root_ref(),
            InstanceBuilder::new("Folder").with_name("Local"),
        );
        let id = (12u64 << 32) | 1;
        m.bind_local(id, r);
        m.apply(RepOp::NewInstance {
            id,
            class: "Folder".into(),
            parent: Some(1),
            props: vec![("Name".into(), PropValue::String("Echo".into()))],
        });
        assert_eq!(m.dom.root().children(), &[r]);
        assert_eq!(m.dom.get_by_ref(r).unwrap().name, "Echo");
        m.bind_local(id + 1, r);
        assert!(m.reference(id).is_none());
        m.apply(RepOp::DeleteInstance { id });
        assert!(m.dom.get_by_ref(r).is_some());
    }

    #[test]
    fn builds_tree_from_ops_including_out_of_order() {
        let mut m = LiveModel::new();
        // Root DataModel (no parent).
        m.apply(RepOp::NewInstance {
            id: 1,
            class: "DataModel".into(),
            parent: None,
            props: vec![],
        });
        // Child arrives BEFORE its parent (Part before Workspace).
        m.apply(RepOp::NewInstance {
            id: 3,
            class: "Part".into(),
            parent: Some(2),
            props: vec![("Name".into(), PropValue::String("Brick".into()))],
        });
        // Now the parent (Workspace under root).
        m.apply(RepOp::NewInstance {
            id: 2,
            class: "Workspace".into(),
            parent: Some(1),
            props: vec![("Name".into(), PropValue::String("Workspace".into()))],
        });
        // The orphan should now be attached.
        assert_eq!(m.instance_count(), 3);

        let root = m.dom().root_ref();
        let ws = m.dom().get_by_ref(root).unwrap().children()[0];
        let ws_inst = m.dom().get_by_ref(ws).unwrap();
        assert_eq!(ws_inst.class, "Workspace");
        assert_eq!(ws_inst.children().len(), 1);
        let part = m.dom().get_by_ref(ws_inst.children()[0]).unwrap();
        assert_eq!(part.class, "Part");
        assert_eq!(part.name, "Brick");
    }

    #[test]
    fn shared_sources_and_forward_object_references_are_preserved() {
        let mut model = LiveModel::new();
        model.apply(RepOp::NewInstance {
            id: 1,
            class: "DataModel".into(),
            parent: None,
            props: vec![],
        });
        model.apply(RepOp::NewInstance {
            id: 2,
            class: "LocalScript".into(),
            parent: Some(1),
            props: vec![
                (
                    "Source".into(),
                    PropValue::SharedString(b"return 42".to_vec()),
                ),
                ("Object".into(), PropValue::Ref(Some(3))),
            ],
        });
        model.apply(RepOp::NewInstance {
            id: 3,
            class: "Part".into(),
            parent: Some(1),
            props: vec![],
        });
        let script = model.refs.get(2).unwrap();
        let part = model.refs.get(3).unwrap();
        let inst = model.dom.get_by_ref(script).unwrap();
        assert_eq!(
            inst.properties.get(&"Source".into()),
            Some(&Variant::String("return 42".into()))
        );
        assert_eq!(
            inst.properties.get(&"Object".into()),
            Some(&Variant::Ref(part))
        );
        model.apply(RepOp::ChangeProperty {
            id: 2,
            name: "Object".into(),
            value: PropValue::Ref(Some(4)),
        });
        model.apply(RepOp::ChangeProperty {
            id: 2,
            name: "Object".into(),
            value: PropValue::Ref(None),
        });
        model.apply(RepOp::NewInstance {
            id: 4,
            class: "Part".into(),
            parent: Some(1),
            props: vec![],
        });
        assert_eq!(
            model
                .dom
                .get_by_ref(script)
                .unwrap()
                .properties
                .get(&"Object".into()),
            Some(&Variant::Ref(Ref::none()))
        );
    }

    #[test]
    fn property_change_and_delete() {
        let mut m = LiveModel::new();
        m.apply(RepOp::NewInstance {
            id: 1,
            class: "DataModel".into(),
            parent: None,
            props: vec![],
        });
        m.apply(RepOp::NewInstance {
            id: 2,
            class: "Part".into(),
            parent: Some(1),
            props: vec![("Name".into(), PropValue::String("P".into()))],
        });
        m.apply(RepOp::ChangeProperty {
            id: 2,
            name: "Anchored".into(),
            value: PropValue::Bool(true),
        });
        let root = m.dom().root_ref();
        let part = m.dom().get_by_ref(root).unwrap().children()[0];
        let anchored = m
            .dom()
            .get_by_ref(part)
            .unwrap()
            .properties
            .iter()
            .find(|(k, _)| k.as_str() == "Anchored")
            .map(|(_, v)| v.clone());
        assert!(matches!(anchored, Some(Variant::Bool(true))));
        m.apply(RepOp::DeleteInstance { id: 2 });
        assert_eq!(m.dom().get_by_ref(root).unwrap().children().len(), 0);
    }

    /// ReplicatedFirst is only in SET_GLOBALS' service table; its children
    /// name it as parent and must not stay parked (Place A: ReplicatedFirst.First
    /// never showed, so a plugin re-added it under a local ReplicatedFirst).
    #[test]
    fn listed_services_hold_their_children_and_bind_local_copies() {
        use crate::replicator::{top_services, SchemaClass};
        let class = |name: &str| SchemaClass { name: name.into(), props: vec![], events: vec![] };
        let schema = crate::replicator::Schema {
            classes: vec![class("Folder"), class("ReplicatedFirst"), class("Workspace"), class("Lighting")],
            ..Default::default()
        };
        // flags, terrain flag, 5 bytes, peer scope 8, u32 0, count 3, then
        // (reference, u16 class, two flags) as in the Place A join capture.
        let mut body = vec![1, 0, 0, 0, 0, 0, 1, 8, 0, 0, 0, 0, 3];
        for (id, class) in [(0x2110u32, 1u16), (0xe, 2), (0x3d6d, 3)] {
            body.push(1);
            body.extend_from_slice(&id.to_le_bytes());
            body.extend_from_slice(&class.to_le_bytes());
            body.extend_from_slice(&[1, 1]);
        }
        let services = top_services(&schema, &body).unwrap();
        assert_eq!(services[0], (0x2110, "ReplicatedFirst".to_string()));
        assert!(top_services(&schema, &body[..body.len() - 1]).is_err());

        let mut m = LiveModel::new();
        m.apply(RepOp::Services(services));
        // A child of ReplicatedFirst before Workspace (and the DataModel) is known.
        m.apply(RepOp::NewInstance { id: 0x2f13, class: "Folder".into(), parent: Some(0x2110), props: vec![("Name".into(), PropValue::String("First".into()))] });
        m.apply(RepOp::NewInstance { id: 0xe, class: "Workspace".into(), parent: Some(0xd), props: vec![] });
        m.apply(RepOp::NewInstance { id: 0x3d6d, class: "Lighting".into(), parent: Some(0xd), props: vec![] });
        let root = m.dom().root_ref();
        let first = m.dom().get_by_ref(m.reference(0x2f13).unwrap()).unwrap();
        let rf = m.dom().get_by_ref(first.parent()).unwrap();
        assert_eq!((rf.class.as_str(), rf.parent()), ("ReplicatedFirst", root));
        assert_eq!(m.dom().get_by_ref(m.reference(0x3d6d).unwrap()).unwrap().parent(), root, "services still bind under the root");
        assert_eq!(m.dom().get_by_ref(root).unwrap().children().len(), 3);
        assert_eq!(m.unbound_service("ReplicatedFirst"), None, "already bound");
        // A locally made copy (GetService before the list) is the one bound.
        let mut m = LiveModel::new();
        let root = m.dom().root_ref();
        let local = m.dom_mut().insert(root, InstanceBuilder::new("ReplicatedFirst"));
        m.apply(RepOp::Services(vec![(0x2110, "ReplicatedFirst".into())]));
        assert_eq!(m.server_id(local), Some(0x2110));
        assert_eq!(m.dom().root().children().len(), 1);
        // Unbound again (its server copy deleted), it is free to bind.
        m.unbind(local);
        assert_eq!(m.server_id(local), None);
        assert_eq!(m.unbound_service("ReplicatedFirst"), Some(0x2110));
        m.bind_local(0x2110, local);
        assert_eq!(m.unbound_service("ReplicatedFirst"), None);
    }

    /// A listed service's own record parked before the DataModel's referent
    /// is known, then a child of it (which makes the service early), then
    /// Workspace: one service, with the server's properties and the child
    /// (a test place join 2026-11-20 had two Lightings, the child
    /// one without TimeOfDay, so the view showed 14:00 for a night place).
    #[test]
    fn a_parked_service_record_fills_the_service_made_for_its_children() {
        let mut m = LiveModel::new();
        m.apply(RepOp::Services(vec![(0x3d6d, "Lighting".into()), (0xe, "Workspace".into())]));
        let tod = vec![("TimeOfDay".to_string(), PropValue::String("02:48:00".into()))];
        m.apply(RepOp::NewInstance { id: 0x3d6d, class: "Lighting".into(), parent: Some(0xd), props: tod });
        m.apply(RepOp::NewInstance { id: 0x4000, class: "Sky".into(), parent: Some(0x3d6d), props: vec![] });
        m.apply(RepOp::NewInstance { id: 0xe, class: "Workspace".into(), parent: Some(0xd), props: vec![] });
        let root = m.dom().root_ref();
        let lightings: Vec<Ref> = m.dom().get_by_ref(root).unwrap().children().iter().copied()
            .filter(|c| m.dom().get_by_ref(*c).unwrap().class == "Lighting").collect();
        assert_eq!(lightings.len(), 1, "one Lighting, as the server has");
        let l = m.dom().get_by_ref(lightings[0]).unwrap();
        assert_eq!(m.reference(0x3d6d), Some(lightings[0]));
        assert_eq!(l.properties.get(&rbx_dom_weak::ustr("TimeOfDay")), Some(&Variant::String("02:48:00".into())));
        assert_eq!(l.children().len(), 1, "the Sky stays under it");
        // A ClockTime kept locally (a script's write) gives way to the
        // server's next TimeOfDay: Studio holds one time of day.
        m.dom_mut().get_by_ref_mut(lightings[0]).unwrap().properties.insert(rbx_dom_weak::ustr("ClockTime"), Variant::Float32(14.0));
        // Later changes reach the same instance.
        m.apply(RepOp::ChangeProperty { id: 0x3d6d, name: "TimeOfDay".into(), value: PropValue::String("21:00:00".into()) });
        let l = m.dom().get_by_ref(lightings[0]).unwrap();
        assert_eq!(l.properties.get(&rbx_dom_weak::ustr("TimeOfDay")), Some(&Variant::String("21:00:00".into())));
        assert_eq!(l.properties.get(&rbx_dom_weak::ustr("ClockTime")), None, "the stale ClockTime is gone");
    }

    #[test]
    fn omitted_effect_names_are_the_constructor_defaults() {
        let mut m = LiveModel::new();
        for (class, expected) in [("BloomEffect", "Bloom"), ("ColorCorrectionEffect", "ColorCorrection"), ("DepthOfFieldEffect", "DepthOfField"), ("SunRaysEffect", "SunRays"), ("BlurEffect", "Blur"), ("TouchTransmitter", "TouchInterest"), ("Atmosphere", "Atmosphere")] {
            let id = 0x9000 + expected.len() as u64 * 7 + class.len() as u64;
            m.apply(RepOp::NewInstance { id, class: class.into(), parent: None, props: vec![] });
            if let Some(r) = m.reference(id).filter(|r| *r != m.dom().root_ref()) {
                assert_eq!(m.dom().get_by_ref(r).unwrap().name, expected, "{class}");
            }
        }
        assert_eq!(default_instance_name("Part"), "Part");
    }

    /// Two instances sent under one referent (a referent handed out twice):
    /// both stay visible, neither keeps the referent, and it is reported.
    #[test]
    fn one_referent_for_two_instances_binds_neither() {
        let mut m = LiveModel::new();
        m.apply(RepOp::NewInstance { id: 1, class: "DataModel".into(), parent: None, props: vec![] });
        m.apply(RepOp::NewInstance { id: 2, class: "Folder".into(), parent: Some(1), props: vec![("Name".into(), PropValue::String("Game".into()))] });
        let x = (5u64 << 32) | 4;
        let named = |n: &str| vec![("Name".to_string(), PropValue::String(n.into()))];
        m.apply(RepOp::NewInstance { id: x, class: "Folder".into(), parent: Some(2), props: named("LocalMapAssets") });
        let folder = m.reference(x).unwrap();
        // The same referent again for the same class is an update, as before.
        m.apply(RepOp::NewInstance { id: x, class: "Folder".into(), parent: Some(2), props: named("LocalMapAssets") });
        assert!(m.take_conflicts().is_empty());
        m.apply(RepOp::NewInstance { id: x, class: "ModuleScript".into(), parent: Some(2), props: named("Audio") });
        let conflicts = m.take_conflicts();
        assert_eq!(conflicts.len(), 1);
        let (id, first, second) = conflicts[0];
        assert_eq!((id, first), (x, folder));
        assert_eq!(m.dom().get_by_ref(first).unwrap().name, "LocalMapAssets", "the folder keeps its own name");
        assert_eq!(m.dom().get_by_ref(second).unwrap().class.as_str(), "ModuleScript");
        assert_eq!((m.server_id(first), m.server_id(second)), (None, None));
        assert!(m.lost_referent(first) && m.lost_referent(second));
    }

    /// The constructor names past the short list (a SpecialMesh left as
    /// "Mesh" comes without a Name); an explicit Name still wins, and a
    /// parked child gets the same treatment.
    #[test]
    fn default_names_apply_to_direct_and_parked_children() {
        let mut m = LiveModel::new();
        m.apply(RepOp::NewInstance { id: 1, class: "DataModel".into(), parent: None, props: vec![] });
        // The mesh arrives before its part: parked, then attached under the part.
        m.apply(RepOp::NewInstance { id: 3, class: "SpecialMesh".into(), parent: Some(2), props: vec![] });
        m.apply(RepOp::NewInstance { id: 4, class: "StringValue".into(), parent: Some(2), props: vec![("Name".into(), PropValue::String("Named".into()))] });
        assert_eq!(m.parked_count(), 2);
        assert_eq!(m.parked_sample(1).len(), 1);
        m.apply(RepOp::NewInstance { id: 2, class: "Part".into(), parent: Some(1), props: vec![("Name".into(), PropValue::String("ring".into()))] });
        m.apply(RepOp::NewInstance { id: 5, class: "WedgePart".into(), parent: Some(1), props: vec![] });
        let part = m.reference(2).unwrap();
        let kids: Vec<(String, String)> = m
            .dom()
            .get_by_ref(part)
            .unwrap()
            .children()
            .iter()
            .map(|c| {
                let i = m.dom().get_by_ref(*c).unwrap();
                (i.class.to_string(), i.name.clone())
            })
            .collect();
        assert_eq!(kids, vec![("SpecialMesh".to_string(), "Mesh".to_string()), ("StringValue".to_string(), "Named".to_string())]);
        assert_eq!(m.dom().get_by_ref(m.reference(5).unwrap()).unwrap().name, "Wedge");
        assert_eq!(m.parked_count(), 0);
    }

    #[test]
    fn cyclic_reparent_is_ignored_without_panicking() {
        let mut m = LiveModel::new();
        m.apply(RepOp::NewInstance { id: 1, class: "DataModel".into(), parent: None, props: vec![] });
        m.apply(RepOp::NewInstance { id: 2, class: "Folder".into(), parent: Some(1), props: vec![] });
        m.apply(RepOp::NewInstance { id: 3, class: "Folder".into(), parent: Some(2), props: vec![] });
        // Attempt to reparent ancestor (2) under its own child (3): must not panic.
        m.apply(RepOp::Reparent { id: 2, parent: 3 });
        let f2 = m.reference(2).unwrap();
        let f3 = m.reference(3).unwrap();
        assert_eq!(m.dom().get_by_ref(f3).unwrap().parent(), f2);
    }

    #[test]
    fn recover_orphans_attaches_parked_instances_under_workspace() {
        let mut m = LiveModel::new();
        m.apply(RepOp::NewInstance { id: 1, class: "DataModel".into(), parent: None, props: vec![] });
        m.apply(RepOp::NewInstance { id: 2, class: "Workspace".into(), parent: Some(1), props: vec![] });
        // Instance whose parent (999) was corrupt/skipped and never arrives.
        m.apply(RepOp::NewInstance {
            id: 10,
            class: "Part".into(),
            parent: Some(999),
            props: vec![("Name".into(), PropValue::String("OrphanPart".into()))],
        });
        assert_eq!(m.parked_count(), 1);
        let recovered = m.recover_orphans();
        assert_eq!(recovered, 1);
        assert_eq!(m.parked_count(), 0);
        let ws = m.reference(2).unwrap();
        let part = m.reference(10).unwrap();
        assert_eq!(m.dom().get_by_ref(part).unwrap().parent(), ws);
    }

    #[test]
    fn invalid_utf8_script_source_recovers_lossily() {
        let mut m = LiveModel::new();
        m.apply(RepOp::NewInstance { id: 1, class: "DataModel".into(), parent: None, props: vec![] });
        m.apply(RepOp::NewInstance {
            id: 2,
            class: "Script".into(),
            parent: Some(1),
            props: vec![("Source".into(), PropValue::SharedString(vec![b'o', b'k', 0xff, b'!']))],
        });
        let r = m.reference(2).unwrap();
        let src = m.dom().get_by_ref(r).unwrap().properties.get(&rbx_dom_weak::ustr("Source"));
        assert!(matches!(src, Some(Variant::String(s)) if s.starts_with("ok") && s.ends_with('!')));
    }
}
