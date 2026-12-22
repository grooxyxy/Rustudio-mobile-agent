//! Web API helpers for the Asset Manager: universe places, user/group
//! inventories and creations, single-asset lookup, and file upload.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use rustudio_account::cloud::{CloudApi, CloudPlace, CreatePlaceOutcome, Endpoints, PlaceConfig, PlaceUpdate};
use rustudio_account::session::Session;

use super::{AssetEntry, AssetKind, ImportItem, ImportStatus};
use crate::toolbox::api::{self as tb_api, Failure, Filters, Http, ListReq, Source};

/// Fetches all places belonging to `universe_id`.
pub fn fetch_places(session: &Session, universe_id: u64) -> Result<Vec<CloudPlace>, String> {
    let api = CloudApi { session: session.downloader(), ep: Endpoints::default() };
    api.places(universe_id).map_err(|e| e.0)
}

/// Creates a new subplace in `universe_id`.
pub fn create_place(
    session: &Session,
    universe_id: u64,
    name: &str,
    description: &str,
) -> Result<CreatePlaceOutcome, String> {
    let api = CloudApi { session: session.downloader(), ep: Endpoints::default() };
    api.create_place_with_outcome(universe_id, name, description).map_err(|e| e.0)
}

/// Fetches editable configuration for a single place.
pub fn fetch_place_config(session: &Session, place_id: u64) -> Result<PlaceConfig, String> {
    let api = CloudApi { session: session.downloader(), ep: Endpoints::default() };
    api.get_place_config(place_id).map_err(|e| e.0)
}

/// Updates editable configuration fields on a single place.
pub fn update_place(
    session: &Session,
    place_id: u64,
    patch: &PlaceUpdate,
) -> Result<(), String> {
    let api = CloudApi { session: session.downloader(), ep: Endpoints::default() };
    api.update_place(place_id, patch).map_err(|e| e.0)
}

/// Fetches the first page of a user's or group's creations + inventory across
/// the core Asset Manager asset kinds.
pub fn fetch_inventory_first_page(
    h: &dyn Http,
    group_id: Option<u64>,
    cancel: &dyn Fn() -> bool,
) -> (Vec<AssetEntry>, HashMap<(AssetKind, bool), Option<String>>, Option<Failure>) {
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    let mut cursors = HashMap::new();
    let mut first_err: Option<Failure> = None;

    let modes: &[bool] = if group_id.is_some() { &[true] } else { &[true, false] };
    for &kind in &AssetKind::INVENTORY_KINDS {
        let Some(tb_kind) = kind.to_toolbox_kind() else { continue };
        for &is_creation in modes {
            if cancel() {
                return (items, cursors, Some(Failure::Cancelled));
            }
            let source = if is_creation {
                Source::Creations { group: group_id }
            } else {
                Source::Inventory { group: group_id }
            };
            let req = ListReq {
                source,
                kind: tb_kind,
                query: String::new(),
                category_path: None,
                sub_type: None,
                filters: Filters::default(),
            };
            match tb_api::fetch_page(h, &req, None, cancel) {
                Ok(page) => {
                    cursors.insert((kind, is_creation), page.next);
                    for a in &page.assets {
                        if seen.insert(a.id) {
                            items.push(AssetEntry::from_toolbox_asset(a, kind, is_creation));
                        }
                    }
                }
                Err(Failure::SignedOut) => return (items, cursors, Some(Failure::SignedOut)),
                Err(Failure::Cancelled) => return (items, cursors, Some(Failure::Cancelled)),
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
    }

    let err = if items.is_empty() { first_err } else { None };
    (items, cursors, err)
}

/// Fetches the next page for any `(kind, is_creation)` pair that still has a cursor.
pub fn fetch_inventory_next_page(
    h: &dyn Http,
    group_id: Option<u64>,
    prev_cursors: &HashMap<(AssetKind, bool), Option<String>>,
    cancel: &dyn Fn() -> bool,
) -> (Vec<AssetEntry>, HashMap<(AssetKind, bool), Option<String>>, Option<Failure>) {
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    let mut next_cursors = prev_cursors.clone();
    let mut first_err = None;

    for (&(kind, is_creation), cursor) in prev_cursors {
        let Some(cur) = cursor.as_deref() else { continue };
        let Some(tb_kind) = kind.to_toolbox_kind() else { continue };
        if cancel() {
            return (items, next_cursors, Some(Failure::Cancelled));
        }
        let source = if is_creation {
            Source::Creations { group: group_id }
        } else {
            Source::Inventory { group: group_id }
        };
        let req = ListReq {
            source,
            kind: tb_kind,
            query: String::new(),
            category_path: None,
            sub_type: None,
            filters: Filters::default(),
        };
        match tb_api::fetch_page(h, &req, Some(cur), cancel) {
            Ok(page) => {
                next_cursors.insert((kind, is_creation), page.next);
                for a in &page.assets {
                    if seen.insert(a.id) {
                        items.push(AssetEntry::from_toolbox_asset(a, kind, is_creation));
                    }
                }
            }
            Err(e) => {
                next_cursors.insert((kind, is_creation), None);
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
    }

    let err = if items.is_empty() { first_err } else { None };
    (items, next_cursors, err)
}

/// Looks up a single asset by numeric ID.
pub fn lookup_asset(h: &dyn Http, id: u64) -> Result<Option<AssetEntry>, Failure> {
    let list = tb_api::fetch_details(h, &[id], &|| false)?;
    Ok(list.into_iter().next().map(|a| {
        let kind = AssetKind::from_type_id(a.type_id);
        AssetEntry::from_toolbox_asset(&a, kind, false)
    }))
}

/// User-selectable Roblox asset types for Bulk Import & Publish.
pub const IMPORT_ASSET_TYPES: [&str; 5] = ["Model", "Animation", "Decal", "Image", "Audio"];

/// Maps a chosen Roblox upload `asset_type` string back to its `AssetKind`
/// for UI icons and Recent Uploads entries.
pub fn kind_for_asset_type(asset_type: &str, path: &Path) -> AssetKind {
    match asset_type {
        "Animation" => AssetKind::Animation,
        "Decal" | "Image" => AssetKind::Image,
        "Audio" => AssetKind::Audio,
        "Model" => {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
                .unwrap_or_default();
            if matches!(ext.as_str(), "fbx" | "obj" | "gltf" | "glb") {
                AssetKind::MeshPart
            } else {
                AssetKind::Model
            }
        }
        _ => AssetKind::Model,
    }
}

/// Returns whether a local file can be inserted directly into the open place.
pub fn is_local_model_path(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(ext.as_str(), "rbxm" | "rbxmx" | "obj" | "fbx" | "glb" | "gltf")
}

/// Inspects a local file path and prepares an `ImportItem` with Roblox asset
/// type and MIME type.
pub fn classify_import_file(path: &Path) -> Option<ImportItem> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Asset")
        .to_string();
    let is_anim = stem.to_ascii_lowercase().contains("anim");
    let (asset_type, kind, mime): (&'static str, AssetKind, &'static str) = match ext.as_str() {
        "png" => ("Decal", AssetKind::Image, "image/png"),
        "jpg" | "jpeg" => ("Decal", AssetKind::Image, "image/jpeg"),
        "bmp" => ("Decal", AssetKind::Image, "image/bmp"),
        "tga" => ("Decal", AssetKind::Image, "image/tga"),
        "mp3" => ("Audio", AssetKind::Audio, "audio/mpeg"),
        "ogg" => ("Audio", AssetKind::Audio, "audio/ogg"),
        "wav" => ("Audio", AssetKind::Audio, "audio/wav"),
        "flac" => ("Audio", AssetKind::Audio, "audio/flac"),
        "rbxm" if is_anim => ("Animation", AssetKind::Animation, "model/x-rbxm"),
        "rbxmx" if is_anim => ("Animation", AssetKind::Animation, "model/x-rbxmx"),
        "rbxm" => ("Model", AssetKind::Model, "model/x-rbxm"),
        "rbxmx" => ("Model", AssetKind::Model, "model/x-rbxmx"),
        "fbx" => ("Model", AssetKind::MeshPart, "model/fbx"),
        "obj" => ("Model", AssetKind::MeshPart, "model/obj"),
        "gltf" => ("Model", AssetKind::MeshPart, "model/gltf+json"),
        "glb" => ("Model", AssetKind::MeshPart, "model/gltf-binary"),
        _ => return None,
    };
    let size_bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    Some(ImportItem {
        path: path.to_path_buf(),
        display_name: stem,
        description: String::new(),
        asset_type,
        kind,
        mime,
        size_bytes,
        status: ImportStatus::Pending,
    })
}

/// Uploads one `ImportItem` to Roblox using the signed-in session.
pub fn upload_import_item(
    session: &Session,
    item: &ImportItem,
    group_id: Option<u64>,
) -> Result<u64, String> {
    let bytes = std::fs::read(&item.path).map_err(|e| format!("Could not read file: {e}"))?;
    let filename = item
        .path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("asset");
    let api = CloudApi { session: session.downloader(), ep: Endpoints::default() };
    api.upload_asset(
        item.asset_type,
        &item.display_name,
        &item.description,
        group_id,
        filename,
        item.mime,
        &bytes,
    )
    .map_err(|e| e.0)
}
