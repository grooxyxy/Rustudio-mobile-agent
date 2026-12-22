//! Which rows Studio's Properties panel shows for a class, in which
//! category and order (checks/ui/studio/props-*.png: a Part, a Model, a
//! Script, a ScreenGui and Lighting in an offline Studio).
//!
//! From Studio's own data: each property's category (the API dump), hidden
//! ones (tags Hidden / NotBrowsable / Deprecated, ReflectionMetadata
//! Browsable = false, read security beyond Plugin), and the order within a
//! category: ReflectionMetadata PropertyOrder first (Archivable 990,
//! Anchored 900, CanCollide / CanQuery / CanTouch 1000 / 1001 / 1002,
//! AssemblyLinear / AngularVelocity 1000 / 1010…), then the rest A–Z
//! ignoring case (ResizeableFaces before ResizeIncrement).
//!
//! From the captures (Studio's Properties is a Luau plugin whose rules
//! aren't in its data), as noted per item below: the category order,
//! Archivable under Data, the rows it leaves out, the Transform / Pivot
//! composite rows, CanQuery hidden while CanCollide is on, Permissions only
//! for Models and scripts, and Surface starting collapsed.

/// Studio's category order (captured); others follow A–Z, Permissions last.
const CATEGORY_ORDER: &[&str] = &[
    "Appearance", "Data", "Transform", "Pivot", "Behavior", "Collision", "Part", "Assembly", "Surface Inputs",
    "Surface",
];

/// Left out of Studio's panel although its data lists them (captured).
fn left_out(class: &str, prop: &str) -> bool {
    let is = |b: &str| rustudio_core::doc::is_a(class, b);
    matches!(prop, "PredictionMode" | "Capabilities" | "Sandboxed" | "ExtendLightRangeTo120" | "ExtentsCFrame" | "ExtentsSize" | "Pivot Offset")
        || (prop == "Rotation" && is("BasePart"))
        || (prop == "Disabled" && is("BaseScript"))
        || (prop == "Source" && is("LuaSourceContainer"))
        || (prop.starts_with("SelectionBehavior") && is("LayerCollector"))
        // Studio 0.748 shows Asset -> AudioContent (with Preview child) instead
        // of legacy SoundId / Asset in Properties.
        || (prop == "SoundId" && is("Sound"))
        || (prop == "Asset" && is("AudioPlayer"))
        // shown as composite rows instead
        || (matches!(prop, "CFrame" | "PivotOffset" | "Origin" | "Position" | "Orientation") && is("BasePart"))
        || (matches!(prop, "Origin" | "WorldPivot") && is("Model"))
}

/// One row of the panel.
#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    /// A property: (name, read-only).
    Prop(String, bool),
    /// A CFrame shown as Position / Orientation children: (label, which).
    Frame(&'static str, Frame),
}

/// Where a composite Transform / Pivot row reads and writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Frame {
    /// BasePart.CFrame.
    PartCFrame,
    /// A part's pivot (CFrame × PivotOffset); setting it moves the part.
    PartOrigin,
    /// BasePart.PivotOffset.
    PivotOffset,
    /// A Model's pivot; setting it moves the model.
    ModelOrigin,
    /// Model.WorldPivotData (the pivot alone).
    WorldPivot,
}

#[derive(Clone, Debug)]
pub struct Category {
    pub name: String,
    pub rows: Vec<Row>,
    /// Studio opens Surface collapsed (captured).
    pub collapsed: bool,
}

fn category_rank(c: &str) -> (u8, String) {
    match CATEGORY_ORDER.iter().position(|x| *x == c) {
        Some(i) => (0, format!("{i:03}")),
        None if c == "Permissions" => (2, String::new()),
        None => (1, c.to_lowercase()),
    }
}

/// The property order from ReflectionMetadata (nearest class in the chain).
fn property_order(chain: &[String], prop: &str) -> Option<i32> {
    let meta = crate::studio_panels::member_meta();
    chain.iter().find_map(|c| meta.get(&(c.clone(), prop.to_string())).and_then(|m| m.0))
}

fn browsable(chain: &[String], prop: &str) -> bool {
    let meta = crate::studio_panels::member_meta();
    chain
        .iter()
        .find_map(|c| meta.get(&(c.clone(), prop.to_string())).map(|m| m.1))
        .unwrap_or(true)
}

/// The panel's categories and rows for `class` (`can_collide`: whether the
/// selected part has CanCollide on, which hides CanQuery).
/// Returns `true` when `prop` on `class` is inherently read-only in Roblox
/// Studio (either by canonical name or via `rbx_reflection::PropertyTag::ReadOnly`),
/// even when `api-dump.json` is not loaded yet.
pub(crate) fn is_known_read_only_prop(class: &str, prop: &str) -> bool {
    if matches!(
        prop,
        "ClassName"
            | "DataCost"
            | "UniqueId"
            | "IsInSandbox"
            | "AbsolutePosition"
            | "AbsoluteSize"
            | "AbsoluteRotation"
            | "AbsoluteCanvasSize"
            | "AbsoluteWindowSize"
            | "AbsoluteContentSize"
            | "AbsoluteCellCount"
            | "AbsoluteCellSize"
            | "TextBounds"
            | "TextFits"
            | "CurrentPhysicalProperties"
            | "CenterOfMass"
            | "Mass"
            | "AssemblyCenterOfMass"
            | "AssemblyMass"
            | "AssemblyRootPart"
            | "ResizeableFaces"
            | "ResizeIncrement"
            | "ReceiveAge"
            | "TriangleCount"
    ) {
        return true;
    }
    let db = rustudio_core::doc::db();
    let mut cur = Some(class);
    while let Some(c) = cur {
        if let Some(desc) = db.classes.get(c) {
            if let Some(pdesc) = desc.properties.get(prop) {
                return pdesc.tags.contains(&rbx_reflection::PropertyTag::ReadOnly);
            }
            cur = desc.superclass.as_deref();
        } else {
            break;
        }
    }
    false
}

fn fallback_rows_from_reflection(class: &str) -> Vec<Category> {
    let db = rustudio_core::doc::db();
    let is = |b: &str| rustudio_core::doc::is_a(class, b);
    let has_part_pivot = is("BasePart") && class != "Workspace" && class != "Terrain";
    let has_model_pivot = is("Model") && class != "Workspace" && class != "Terrain";
    let mut chain: Vec<&str> = Vec::new();
    let mut cur = Some(class);
    while let Some(name) = cur {
        chain.push(name);
        cur = db.classes.get(name).and_then(|c| c.superclass.as_deref());
    }
    let mut props: Vec<(String, bool)> = Vec::new();
    for c in &chain {
        let Some(desc) = db.classes.get(*c) else { continue };
        for (pname, pdesc) in &desc.properties {
            let pname: &str = pname.as_ref();
            if props.iter().any(|(x, _)| x == pname) || left_out(class, pname) {
                continue;
            }
            if matches!(class, "Workspace" | "Terrain")
                && matches!(pname, "PrimaryPart" | "Scale" | "Size")
            {
                continue;
            }
            let is_deprecated = pdesc.tags.contains(&rbx_reflection::PropertyTag::Deprecated);
            let is_hidden = pdesc.tags.contains(&rbx_reflection::PropertyTag::Hidden);
            let is_ro = pdesc.tags.contains(&rbx_reflection::PropertyTag::ReadOnly)
                || is_known_read_only_prop(class, pname);
            let always_camera = class == "Camera" && matches!(pname, "FieldOfView" | "FieldOfViewMode" | "CameraType" | "CameraSubject" | "CFrame" | "Focus" | "HeadScale" | "HeadLocked");
            if always_camera || (!is_deprecated && !is_hidden) {
                props.push((pname.to_string(), is_ro));
            }
        }
    }
    let mut cats: Vec<Category> = Vec::new();
    if has_part_pivot {
        props.retain(|(p, _)| p != "Size");
        cats.push(Category {
            name: "Transform".to_string(),
            rows: vec![
                Row::Prop("Size".into(), false),
                Row::Frame("CFrame", Frame::PartCFrame),
                Row::Frame("Origin", Frame::PartOrigin),
            ],
            collapsed: false,
        });
        cats.push(Category {
            name: "Pivot".to_string(),
            rows: vec![Row::Frame("PivotOffset", Frame::PivotOffset)],
            collapsed: false,
        });
    } else if has_model_pivot {
        let mut transform_rows = vec![Row::Frame("Origin", Frame::ModelOrigin)];
        if let Some(pos) = props.iter().position(|(p, _)| p == "Grip") {
            let (_, ro) = props.remove(pos);
            transform_rows.push(Row::Prop("Grip".into(), ro));
        }
        props.retain(|(p, _)| p != "PrimaryPart" && p != "Scale");
        cats.push(Category {
            name: "Transform".to_string(),
            rows: transform_rows,
            collapsed: false,
        });
        cats.push(Category {
            name: "Pivot".to_string(),
            rows: vec![
                Row::Prop("PrimaryPart".into(), false),
                Row::Prop("Scale".into(), false),
                Row::Frame("WorldPivot", Frame::WorldPivot),
            ],
            collapsed: false,
        });
    }
    props.sort_by_key(|(p, _)| p.to_lowercase());
    if !props.is_empty() {
        cats.push(Category {
            name: "Data".to_string(),
            rows: props.into_iter().map(|(p, ro)| Row::Prop(p, ro)).collect(),
            collapsed: false,
        });
    }
    cats.sort_by_key(|c| category_rank(&c.name));
    cats
}

pub fn rows(class: &str, can_collide: bool) -> Vec<Category> {
    let Some(api) = rustudio_core::api::get() else {
        return fallback_rows_from_reflection(class);
    };
    let mut chain: Vec<String> = Vec::new();
    let mut cur = Some(class.to_string());
    while let Some(c) = cur {
        let next = api.classes.get(&c).and_then(|k| k.superclass.clone());
        chain.push(c);
        cur = next;
    }
    let is = |b: &str| rustudio_core::doc::is_a(class, b);
    let mut found: Vec<(String, String, Option<i32>, bool)> = Vec::new();
    for c in &chain {
        let Some(k) = api.classes.get(c) else { continue };
        for name in &k.order {
            let m = &k.members[name];
            if m.kind != rustudio_core::api::Kind::Property || found.iter().any(|f| f.1 == *name) {
                continue;
            }
            let shown_security = matches!(m.security.as_str(), "None" | "PluginSecurity")
                || name == "UniqueId"
                || (c == "StyleQuery" && m.category == "Conditions")
                || (c == "Path2D" && name == "Transparency")
                || (c == "MaterialService" && (name == "Use2022Materials" || name.ends_with("Name")))
                || (c == "Workspace" && name == "AuthorityMode")
                || (c == "StarterPlayer" && name == "CreateDefaultPlayerModule")
                || (matches!(c.as_str(), "SurfaceAppearance" | "Decal")
                    && matches!(name.as_str(), "TexturePack" | "TexturePackContent"))
                || (matches!(c.as_str(), "AudioEmitter" | "AudioListener")
                    && matches!(name.as_str(), "DistanceAttenuation" | "AngleAttenuation"))
                || (c == "TextChatService" && name == "ChatVersion")
                || (c == "Chat" && name == "LoadDefaultChat")
                || (c == "AudioDeviceInput" && matches!(name.as_str(), "Active" | "AccessType"))
                || (c == "GamepadService" && name == "GamepadCursorEnabled");
            let always_camera = class == "Camera" && matches!(name.as_str(), "FieldOfView" | "FieldOfViewMode" | "CameraType" | "CameraSubject" | "CFrame" | "Focus" | "HeadScale" | "HeadLocked");
            if !always_camera && (m.hidden || m.deprecated || !shown_security || !browsable(&chain, name) || left_out(class, name)) {
                continue;
            }
            if name == "CanQuery" && can_collide {
                continue;
            }
            // Studio lists Archivable under Data (captured; the dump says Behavior).
            let mut category = if name == "Archivable" { "Data".to_string() } else { m.category.clone() };
            if category.is_empty() {
                category = "Data".into();
            }
            if category == "Permissions" && name == "IsInSandbox" && !(is("Model") || is("LuaSourceContainer")) {
                continue;
            }
            if matches!(class, "Workspace" | "Terrain") && matches!(category.as_str(), "Transform" | "Pivot") {
                continue;
            }
            found.push((category, name.clone(), property_order(&chain, name), m.read_only || is_known_read_only_prop(class, name)));
        }
    }
    let has_part_pivot = is("BasePart") && class != "Workspace" && class != "Terrain";
    let has_model_pivot = is("Model") && class != "Workspace" && class != "Terrain";
    let mut cats: Vec<Category> = Vec::new();
    let mut names: Vec<String> = found.iter().map(|f| f.0.clone()).collect();
    if has_part_pivot || has_model_pivot {
        names.push("Transform".into());
        names.push("Pivot".into());
    }
    names.sort_by_key(|c| category_rank(c));
    names.dedup();
    for cat in names {
        let mut props: Vec<&(String, String, Option<i32>, bool)> = found.iter().filter(|f| f.0 == cat).collect();
        props.sort_by(|a, b| {
            a.2.unwrap_or(i32::MAX).cmp(&b.2.unwrap_or(i32::MAX)).then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
        });
        let mut rows: Vec<Row> = props.iter().map(|f| Row::Prop(f.1.clone(), f.3)).collect();
        // Composite rows (captured): a part's Transform is Size, CFrame and
        // Origin; its Pivot is PivotOffset. A Model's Transform starts with
        // Origin (preserving subclass Transform rows such as Tool.Grip);
        // its Pivot is PrimaryPart, Scale and WorldPivot.
        if has_part_pivot && cat == "Transform" {
            rows = vec![Row::Prop("Size".into(), false), Row::Frame("CFrame", Frame::PartCFrame), Row::Frame("Origin", Frame::PartOrigin)];
        }
        if has_part_pivot && cat == "Pivot" {
            rows = vec![Row::Frame("PivotOffset", Frame::PivotOffset)];
        }
        if has_model_pivot && cat == "Transform" {
            rows.retain(|r| !matches!(r, Row::Prop(n, _) if n == "Origin"));
            rows.insert(0, Row::Frame("Origin", Frame::ModelOrigin));
        }
        if has_model_pivot && cat == "Pivot" {
            rows.retain(|r| matches!(r, Row::Prop(n, _) if n == "PrimaryPart" || n == "Scale"));
            rows.push(Row::Frame("WorldPivot", Frame::WorldPivot));
        }
        if rows.is_empty() {
            continue;
        }
        // Studio starts "Surface" and "Surface Inputs" collapsed, the rest
        // open, unless toggled before (,
        // the set built).
        cats.push(Category { collapsed: matches!(cat.as_str(), "Surface" | "Surface Inputs"), name: cat, rows });
    }
    cats
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(class: &str) -> Vec<(String, Vec<String>)> {
        rows(class, true)
            .into_iter()
            .map(|c| {
                let r = c
                    .rows
                    .iter()
                    .map(|r| match r {
                        Row::Prop(n, _) => n.clone(),
                        Row::Frame(l, _) => l.to_string(),
                    })
                    .collect();
                (c.name, r)
            })
            .collect()
    }

    fn want(spec: &[(&str, &[&str])]) -> Vec<(String, Vec<String>)> {
        spec.iter().map(|(c, r)| (c.to_string(), r.iter().map(|s| s.to_string()).collect())).collect()
    }

    /// The five classes captured from Studio's Properties panel.
    #[test]
    fn matches_studio_captures() {
        if crate::studio_panels::member_meta().is_empty() {
            return; // (no Studio install to read ReflectionMetadata from)
        }
        assert_eq!(names("Part"), want(&[
            ("Appearance", &["BrickColor", "CastShadow", "Color", "Material", "MaterialVariant", "Reflectance", "Transparency"]),
            ("Data", &["Archivable", "ClassName", "Locked", "Name", "Parent", "ResizeableFaces", "ResizeIncrement", "UniqueId"]),
            ("Transform", &["Size", "CFrame", "Origin"]),
            ("Pivot", &["PivotOffset"]),
            ("Behavior", &["EnableFluidForces"]),
            ("Collision", &["CanCollide", "CanTouch", "AudioCanCollide", "CollisionGroup"]),
            ("Part", &["Anchored", "CenterOfMass", "CurrentPhysicalProperties", "CustomPhysicalProperties", "Mass", "Massless", "RootPriority", "Shape"]),
            ("Assembly", &["AssemblyLinearVelocity", "AssemblyAngularVelocity", "AssemblyCenterOfMass", "AssemblyMass", "AssemblyRootPart"]),
            ("Surface", &["BackSurface", "BottomSurface", "FrontSurface", "LeftSurface", "RightSurface", "TopSurface"]),
        ]));
        assert_eq!(names("Model"), want(&[
            ("Appearance", &["LevelOfDetail"]),
            ("Data", &["Archivable", "ClassName", "Name", "Parent", "UniqueId"]),
            ("Transform", &["Origin"]),
            ("Pivot", &["PrimaryPart", "Scale", "WorldPivot"]),
            ("Behavior", &["ModelStreamingMode"]),
            ("Permissions", &["IsInSandbox"]),
        ]));
        assert_eq!(names("Script"), want(&[
            ("Data", &["Archivable", "ClassName", "Name", "Parent", "UniqueId"]),
            ("Behavior", &["Enabled", "RunContext"]),
            ("Permissions", &["IsInSandbox"]),
        ]));
        assert_eq!(names("ScreenGui"), want(&[
            ("Appearance", &["ClipToDeviceSafeArea", "SafeAreaCompatibility", "ScreenInsets"]),
            ("Data", &["Archivable", "AbsolutePosition", "AbsoluteRotation", "AbsoluteSize", "ClassName", "DisplayOrder", "Enabled", "IgnoreGuiInset", "Name", "Parent", "ResetOnSpawn", "UniqueId", "ZIndexBehavior"]),
            ("Localization", &["AutoLocalize", "RootLocalizationTable"]),
            ("Selection", &["SelectionGroup"]),
        ]));
        assert_eq!(names("Lighting"), want(&[
            ("Appearance", &["Ambient", "Brightness", "ColorShift_Bottom", "ColorShift_Top", "EnvironmentDiffuseScale", "EnvironmentSpecularScale", "GlobalShadows", "LightingStyle", "OutdoorAmbient", "PrioritizeLightingQuality", "ShadowSoftness"]),
            ("Data", &["Archivable", "ClassName", "ClockTime", "GeographicLatitude", "Name", "Parent", "TimeOfDay", "UniqueId"]),
            ("Exposure", &["ExposureCompensation"]),
            ("Fog", &["FogColor", "FogEnd", "FogStart"]),
        ]));
    }

    #[test]
    fn studio_layout_parity_rules() {
        let tool = names("Tool");
        let tool_transform = tool
            .iter()
            .find(|(c, _)| c == "Transform")
            .expect("Tool should have a Transform category");
        assert!(
            tool_transform.1.iter().any(|r| r == "Origin"),
            "Tool.Transform should include Origin"
        );
        assert!(
            tool_transform.1.iter().any(|r| r == "Grip"),
            "Tool.Transform should preserve Grip"
        );

        for excluded in ["Workspace", "Terrain"] {
            let cats = names(excluded);
            assert!(
                !cats.iter().any(|(c, _)| c == "Transform" || c == "Pivot"),
                "{excluded} should not show Transform or Pivot categories"
            );
        }

        let model = names("Model");
        assert!(
            model
                .iter()
                .flat_map(|(_, r)| r.iter())
                .any(|r| r == "ModelStreamingMode"),
            "ModelStreamingMode should be visible on Model"
        );
        let model_pivot = model
            .iter()
            .find(|(c, _)| c == "Pivot")
            .expect("Model should have a Pivot category");
        assert_eq!(model_pivot.1, vec!["PrimaryPart", "Scale", "WorldPivot"]);

        let part_fb = fallback_rows_from_reflection("Part");
        assert!(part_fb.iter().any(|c| c.name == "Transform" && c.rows.len() == 3));
        assert!(part_fb.iter().any(|c| c.name == "Pivot" && c.rows == vec![Row::Frame("PivotOffset", Frame::PivotOffset)]));

        let model_fb = fallback_rows_from_reflection("Model");
        assert!(model_fb.iter().any(|c| c.name == "Transform" && c.rows.contains(&Row::Frame("Origin", Frame::ModelOrigin))));
        assert!(model_fb.iter().any(|c| c.name == "Pivot" && c.rows.contains(&Row::Frame("WorldPivot", Frame::WorldPivot))));
    }

    #[test]
    fn read_only_properties_marked_in_layout_and_fallback() {
        for (class, prop) in [
            ("Part", "ClassName"),
            ("Part", "DataCost"),
            ("Part", "UniqueId"),
            ("Part", "Mass"),
            ("Part", "CenterOfMass"),
            ("Part", "AssemblyMass"),
            ("Part", "AssemblyCenterOfMass"),
            ("Part", "AssemblyRootPart"),
            ("Part", "CurrentPhysicalProperties"),
            ("Part", "ResizeableFaces"),
            ("Part", "ResizeIncrement"),
            ("ScreenGui", "AbsolutePosition"),
            ("ScreenGui", "AbsoluteSize"),
            ("ScreenGui", "AbsoluteRotation"),
            ("TextLabel", "TextBounds"),
            ("TextLabel", "TextFits"),
            ("Script", "IsInSandbox"),
        ] {
            assert!(
                is_known_read_only_prop(class, prop),
                "{class}.{prop} must be flagged read-only"
            );
        }
        for (class, prop) in [
            ("Part", "Name"),
            ("Part", "Anchored"),
            ("Part", "Transparency"),
            ("Part", "Size"),
            ("ScreenGui", "Enabled"),
        ] {
            assert!(
                !is_known_read_only_prop(class, prop),
                "{class}.{prop} should remain editable"
            );
        }

        // Fallback reflection layout must also mark ReadOnly properties as read-only.
        let part_fb = fallback_rows_from_reflection("Part");
        let find_ro = |cats: &[Category], prop: &str| -> Option<bool> {
            cats.iter().flat_map(|c| c.rows.iter()).find_map(|r| match r {
                Row::Prop(n, ro) if n == prop => Some(*ro),
                _ => None,
            })
        };
        if let Some(ro) = find_ro(&part_fb, "ClassName") {
            assert!(ro, "fallback Part.ClassName must be read-only");
        }
        if let Some(ro) = find_ro(&part_fb, "Mass") {
            assert!(ro, "fallback Part.Mass must be read-only");
        }
        assert_eq!(find_ro(&part_fb, "Name"), Some(false));
    }
}
