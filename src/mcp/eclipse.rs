//! Eclipse Animator tools for the MCP server: a port of VuxSussy/Eclipse-Animator-MCP.
//!
//! The original is a Node server plus a Studio plugin that long-polls it over
//! HTTP. Here rustudio already is the MCP server and can run Luau in the edit
//! DataModel, so each `eclipse_*` tool is the plugin's handler (eclipse.luau)
//! called through the same path as `run_luau`: no Node, no plugin, no port.

use serde_json::{json, Value as J};

use super::settings::Group;
use super::tools::ToolDef;

/// The handlers, as one Luau chunk that leaves `Eclipse` in scope.
const LUAU: &str = include_str!("eclipse.luau");

/// Longest preview, in seconds. Plus the 20s slack in `luau_args` this stays
/// at or under 50s, below the ~55-60s HTTP ceiling of the remote relay.
const MAX_PREVIEW_SECONDS: f64 = 30.0;

pub static TOOLS: &[ToolDef] = &[
    ToolDef {
        name: "eclipse_list_rigs",
        group: Group::Read,
        write: false,
        doc_write: false,
        description: "Eclipse Animator: lists the animatable rigs in Workspace with their animatable parts, bones (skinned creatures) and animations (the rig's AnimSaves folder, which Eclipse Animator opens, plus clips kept in the model). r6 is true for six-part R6 rigs. Start here.",
        props: "{}",
        required: &[],
    },
    ToolDef {
        name: "eclipse_get_animation",
        group: Group::Read,
        write: false,
        doc_write: false,
        description: "Eclipse Animator: reads a saved animation as JSON keyframes ({time, name, poses: {part: {pos, rot, easing, direction, weight}}, markers}). rot is degrees, XYZ, around the joint's own axes (they differ between rigs: read an existing clip to learn them). Poses no joint drives are left out and named in `ignored`.",
        props: r#"{"rig": {"type": "string", "description": "Rig full name from eclipse_list_rigs, e.g. \"Workspace.Rig\" (a short name works when unique)"}, "name": {"type": "string"}}"#,
        required: &["rig", "name"],
    },
    ToolDef {
        name: "eclipse_save_animation",
        group: Group::Edit,
        write: true,
        doc_write: true,
        description: "Eclipse Animator: saves keyframes into the rig's AnimSaves folder as a KeyframeSequence (Eclipse Animator lists and opens it). Keys are keyed by part or bone name from eclipse_list_rigs; parts left out of a keyframe are not keyed there. An existing clip needs overwrite: true. Preview it afterwards with eclipse_preview_animation.",
        props: r#"{"rig": {"type": "string", "description": "Rig full name from eclipse_list_rigs, e.g. \"Workspace.Rig\" (a short name works when unique)"}, "name": {"type": "string"}, "overwrite": {"type": "boolean", "description": "Replace an existing clip of this name (default false)"},
            "loop": {"type": "boolean"},
            "priority": {"enum": ["Core", "Idle", "Movement", "Action", "Action2", "Action3", "Action4"], "description": "Default Action"},
            "keyframes": {"type": "array", "minItems": 1, "description": "[{\"time\": seconds, \"name\": optional, \"markers\": [{\"name\": \"Hit\", \"value\": \"\"}], \"poses\": {\"Head\": {\"pos\": [0,0,0], \"rot\": [0,0,0], \"easing\": \"Linear|Constant|Elastic|Cubic|Bounce|CubicV2\", \"direction\": \"In|Out|InOut\", \"weight\": 1}}}]", "items": {"type": "object"}}}"#,
        required: &["rig", "name", "keyframes"],
    },
    ToolDef {
        name: "eclipse_enhance_animation",
        group: Group::Edit,
        write: true,
        doc_write: true,
        description: "Eclipse Animator: makes a saved animation feel more alive (bigger poses, smooth ease-in-out, overshoot-and-settle on big moves, seamless loop, speed) and saves it as a new clip, \"<name> Enhanced\" by default.",
        props: r#"{"rig": {"type": "string", "description": "Rig full name from eclipse_list_rigs, e.g. \"Workspace.Rig\" (a short name works when unique)"}, "name": {"type": "string", "description": "Animation to enhance"}, "new_name": {"type": "string"}, "overwrite": {"type": "boolean"},
            "exaggerate": {"type": "number", "minimum": 0.5, "maximum": 2, "description": "Pose strength, 1 = unchanged, default 1.15"},
            "ease": {"type": "boolean", "description": "Turn linear moves into smooth ease-in-out (default true)"},
            "overshoot": {"type": "number", "minimum": 0, "maximum": 0.5, "description": "How far big moves swing past the target before settling (default 0.15)"},
            "speed": {"type": "number", "minimum": 0.25, "maximum": 4, "description": "Playback speed (default 1)"},
            "fix_loop": {"type": "boolean", "description": "On looping clips, every part ends where it starts (default true)"}}"#,
        required: &["rig", "name"],
    },
    ToolDef {
        name: "eclipse_preview_animation",
        group: Group::Edit,
        write: true,
        doc_write: true,
        description: "Eclipse Animator: plays a saved clip on the rig in the viewport for `seconds` (or holds the pose at `at`), then restores the rig's pose. The call returns when the preview ends. Look at the rustudio viewport (or take a screenshot) meanwhile. Previews are capped at 30 seconds so the call stays under the remote relay's HTTP time limit.",
        props: r#"{"rig": {"type": "string", "description": "Rig full name from eclipse_list_rigs, e.g. \"Workspace.Rig\" (a short name works when unique)"}, "name": {"type": "string"},
            "seconds": {"type": "number", "minimum": 1, "maximum": 30, "description": "Seconds to play or hold (default 6, max 30)"},
            "at": {"type": "number", "minimum": 0, "description": "Hold the pose at this time in seconds"}}"#,
        required: &["rig", "name"],
    },
    ToolDef {
        name: "eclipse_import_pack",
        group: Group::Edit,
        write: true,
        doc_write: true,
        description: "Eclipse Animator: copies a Roblox animation pack (bundle ID) or a single animation (asset ID) onto the rig, saving each clip into AnimSaves. Only packs made for the rig's own body type: an R15 pack on an R6 rig is reported as failed (retargeting isn't included). Large packs can take a while: over a remote relay with a ~60s HTTP limit, import big packs in smaller chunks (single animation asset IDs) so the call returns in time.",
        props: r#"{"rig": {"type": "string", "description": "Rig full name from eclipse_list_rigs, e.g. \"Workspace.Rig\" (a short name works when unique)"}, "id": {"type": "integer", "description": "Bundle ID (the number in roblox.com/bundles/<id>) or animation asset ID"}, "overwrite": {"type": "boolean"}}"#,
        required: &["rig", "id"],
    },
];

/// `run_luau` arguments that run one Eclipse tool in the edit DataModel.
pub fn luau_args(tool: &str, a: &J) -> Result<J, String> {
    let handler = tool.strip_prefix("eclipse_").filter(|h| TOOLS.iter().any(|t| t.name.strip_prefix("eclipse_") == Some(*h))).ok_or_else(|| format!("Unknown Eclipse tool {tool}"))?;
    let json = serde_json::to_string(a).map_err(|e| e.to_string())?;
    // A long-bracket level the JSON can't close early.
    let mut eq = String::from("=");
    while json.contains(&format!("]{eq}]")) {
        eq.push('=');
    }
    let code = format!(
        "{LUAU}\nreturn Eclipse.call({handler:?}, game:GetService(\"HttpService\"):JSONDecode([{eq}[{json}]{eq}]))\n"
    );
    // Previews play for their length; the rest are quick (imports download assets).
    let timeout = match handler {
        "preview_animation" => a.get("seconds").and_then(|s| s.as_f64()).unwrap_or(6.0).clamp(1.0, MAX_PREVIEW_SECONDS) + 20.0,
        "import_pack" => 300.0,
        _ => 60.0,
    };
    Ok(json!({ "code": code, "target": "edit", "timeout": timeout }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_build_luau_that_carries_the_arguments() {
        let a = json!({ "rig": "Workspace.Rig", "name": "x]=]y" });
        let args = luau_args("eclipse_get_animation", &a).unwrap();
        let code = args["code"].as_str().unwrap();
        assert!(code.contains("Eclipse.call(\"get_animation\""));
        // The JSON holds "]=]", so the bracket level is raised past it.
        assert!(code.contains("[==["));
        assert_eq!(args["target"], "edit");
        assert!(luau_args("eclipse_nope", &a).is_err());
        assert!(luau_args("list_rigs", &a).is_err());
    }

    #[test]
    fn preview_waits_for_its_length() {
        let args = luau_args("eclipse_preview_animation", &json!({ "rig": "r", "name": "n", "seconds": 10 })).unwrap();
        assert_eq!(args["timeout"], 30.0);
    }

    #[test]
    fn preview_length_is_capped_for_the_relay() {
        let args = luau_args("eclipse_preview_animation", &json!({ "rig": "r", "name": "n", "seconds": 60 })).unwrap();
        assert_eq!(args["timeout"], 50.0);
    }

    #[test]
    fn preview_requires_live_write_permission() {
        let t = TOOLS.iter().find(|t| t.name == "eclipse_preview_animation").unwrap();
        assert!(t.write && t.doc_write);
    }
}
