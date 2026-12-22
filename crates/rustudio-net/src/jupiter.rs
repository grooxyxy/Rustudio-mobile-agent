//! Jupiter Operational Transform (OT) client state machine and
//! `RemoteCursorService` wire JSON codec for Roblox Team Create Live Scripting.
//!
//! Wire format matches Studio's `LiveScriptingService` (`SendOperation`,
//! `SendAtomicOperation`, `BeginEdit`, `OpenedWithSource`, `EndEdit`) and
//! `RemoteCursorService` (`UpdateClientRemoteCursorPosition`,
//! `BroadcastRemoteCursorPositions`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Single atomic operation kind inside a `JupiterOp` payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtomKind {
    Insert = 0,
    Delete = 1,
}

/// One char-indexed insert or delete atom.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Atom {
    pub kind: AtomKind,
    /// Zero-based Unicode scalar (char) offset in the document.
    pub position: usize,
    pub contents: String,
}

impl Atom {
    pub fn insert(position: usize, contents: impl Into<String>) -> Self {
        Self {
            kind: AtomKind::Insert,
            position,
            contents: contents.into(),
        }
    }

    pub fn delete(position: usize, contents: impl Into<String>) -> Self {
        Self {
            kind: AtomKind::Delete,
            position,
            contents: contents.into(),
        }
    }

    pub fn char_len(&self) -> usize {
        self.contents.chars().count()
    }
}

/// Jupiter 2-component state vector (`local` client ops, `remote` server ops).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Timestamps {
    pub local: u64,
    pub remote: u64,
}

/// One wire `JupiterOperation` message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JupiterOp {
    pub atoms: Vec<Atom>,
    pub timestamps: Timestamps,
}

impl JupiterOp {
    pub fn to_json(&self) -> String {
        let atoms: Vec<Value> = self
            .atoms
            .iter()
            .filter(|a| !a.contents.is_empty())
            .map(|a| {
                serde_json::json!({
                    "type": a.kind as u8,
                    "position": a.position,
                    "contents": a.contents,
                })
            })
            .collect();
        serde_json::json!({
            "payload": { "atoms": atoms },
            "timestamps": {
                "local": self.timestamps.local,
                "remote": self.timestamps.remote,
            }
        })
        .to_string()
    }

    pub fn from_json(input: &str) -> Result<Self, String> {
        let root: Value = serde_json::from_str(input).map_err(|e| format!("invalid JupiterOp JSON: {e}"))?;
        let payload = root
            .get("payload")
            .and_then(Value::as_object)
            .ok_or_else(|| "missing payload object".to_string())?;
        let raw_atoms = payload
            .get("atoms")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing payload.atoms array".to_string())?;
        let mut atoms = Vec::with_capacity(raw_atoms.len());
        for a in raw_atoms {
            let ty = a
                .get("type")
                .and_then(Value::as_u64)
                .ok_or_else(|| "atom missing numeric type".to_string())?;
            let kind = match ty {
                0 => AtomKind::Insert,
                1 => AtomKind::Delete,
                other => return Err(format!("unknown Jupiter atom type {other}")),
            };
            let position = a
                .get("position")
                .and_then(Value::as_u64)
                .ok_or_else(|| "atom missing numeric position".to_string())?
                as usize;
            let contents = a
                .get("contents")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if !contents.is_empty() {
                atoms.push(Atom {
                    kind,
                    position,
                    contents,
                });
            }
        }
        let ts_obj = root
            .get("timestamps")
            .and_then(Value::as_object)
            .ok_or_else(|| "missing timestamps object".to_string())?;
        let local = ts_obj.get("local").and_then(Value::as_u64).unwrap_or(0);
        let remote = ts_obj.get("remote").and_then(Value::as_u64).unwrap_or(0);
        Ok(Self {
            atoms,
            timestamps: Timestamps { local, remote },
        })
    }
}

/// Computes minimal char-indexed delete/insert atoms transforming `old` into `new`.
pub fn diff_to_atoms(old: &str, new: &str) -> Vec<Atom> {
    if old == new {
        return Vec::new();
    }
    let old_chars: Vec<char> = old.chars().collect();
    let new_chars: Vec<char> = new.chars().collect();

    let mut prefix = 0;
    while prefix < old_chars.len()
        && prefix < new_chars.len()
        && old_chars[prefix] == new_chars[prefix]
    {
        prefix += 1;
    }

    let mut old_end = old_chars.len();
    let mut new_end = new_chars.len();
    while old_end > prefix
        && new_end > prefix
        && old_chars[old_end - 1] == new_chars[new_end - 1]
    {
        old_end -= 1;
        new_end -= 1;
    }

    let mut atoms = Vec::new();
    if old_end > prefix {
        let deleted: String = old_chars[prefix..old_end].iter().collect();
        atoms.push(Atom::delete(prefix, deleted));
    }
    if new_end > prefix {
        let inserted: String = new_chars[prefix..new_end].iter().collect();
        atoms.push(Atom::insert(prefix, inserted));
    }
    atoms
}

/// Applies `atoms` sequentially to `text` using safe char-index clamping.
pub fn apply_atoms(text: &str, atoms: &[Atom]) -> String {
    if atoms.is_empty() {
        return text.to_string();
    }
    let mut chars: Vec<char> = text.chars().collect();
    for atom in atoms {
        if atom.contents.is_empty() {
            continue;
        }
        let pos = atom.position.min(chars.len());
        match atom.kind {
            AtomKind::Insert => {
                let ins: Vec<char> = atom.contents.chars().collect();
                chars.splice(pos..pos, ins);
            }
            AtomKind::Delete => {
                let len = atom.char_len();
                let end = (pos + len).min(chars.len());
                chars.drain(pos..end);
            }
        }
    }
    chars.into_iter().collect()
}

/// Transforms a single char cursor offset through a sequence of applied atoms.
pub fn transform_char_offset(mut offset: usize, atoms: &[Atom]) -> usize {
    for atom in atoms {
        let len = atom.char_len();
        if len == 0 {
            continue;
        }
        match atom.kind {
            AtomKind::Insert => {
                if atom.position <= offset {
                    offset += len;
                }
            }
            AtomKind::Delete => {
                let end = atom.position + len;
                if offset >= end {
                    offset -= len;
                } else if offset > atom.position {
                    offset = atom.position;
                }
            }
        }
    }
    offset
}

fn char_slice(s: &str, start: usize, end: usize) -> String {
    s.chars().skip(start).take(end.saturating_sub(start)).collect()
}

/// Operational transform of concurrent atoms `(a, b)` generated from the same
/// document state. Returns `(a', b')` such that:
/// `apply(apply(doc, a), b') == apply(apply(doc, b), a')`.
/// When both insert at the exact same position, `a_wins` places `a` before `b`.
pub fn transform_atom_pair(a: &Atom, b: &Atom, a_wins: bool) -> (Vec<Atom>, Vec<Atom>) {
    let al = a.char_len();
    let bl = b.char_len();
    if al == 0 {
        return (Vec::new(), vec![b.clone()]);
    }
    if bl == 0 {
        return (vec![a.clone()], Vec::new());
    }

    match (a.kind, b.kind) {
        (AtomKind::Insert, AtomKind::Insert) => {
            if a.position < b.position || (a.position == b.position && a_wins) {
                (
                    vec![a.clone()],
                    vec![Atom::insert(b.position + al, b.contents.clone())],
                )
            } else {
                (
                    vec![Atom::insert(a.position + bl, a.contents.clone())],
                    vec![b.clone()],
                )
            }
        }
        (AtomKind::Insert, AtomKind::Delete) => {
            let b_end = b.position + bl;
            if a.position <= b.position {
                (
                    vec![a.clone()],
                    vec![Atom::delete(b.position + al, b.contents.clone())],
                )
            } else if a.position >= b_end {
                (
                    vec![Atom::insert(a.position - bl, a.contents.clone())],
                    vec![b.clone()],
                )
            } else {
                // Insert falls strictly inside Delete range: split Delete around Insert.
                let split = a.position - b.position;
                let left = char_slice(&b.contents, 0, split);
                let right = char_slice(&b.contents, split, bl);
                let mut b_prime = Vec::new();
                if !left.is_empty() {
                    b_prime.push(Atom::delete(b.position, left));
                }
                if !right.is_empty() {
                    // After deleting `left` at b.position, `a` sits at b.position..b.position+al,
                    // so `right` begins at b.position + al.
                    b_prime.push(Atom::delete(b.position + al, right));
                }
                (vec![Atom::insert(b.position, a.contents.clone())], b_prime)
            }
        }
        (AtomKind::Delete, AtomKind::Insert) => {
            let (b_prime, a_prime) = transform_atom_pair(b, a, !a_wins);
            (a_prime, b_prime)
        }
        (AtomKind::Delete, AtomKind::Delete) => {
            let a_start = a.position;
            let a_end = a.position + al;
            let b_start = b.position;
            let b_end = b.position + bl;

            if a_end <= b_start {
                (
                    vec![a.clone()],
                    vec![Atom::delete(b_start - al, b.contents.clone())],
                )
            } else if b_end <= a_start {
                (
                    vec![Atom::delete(a_start - bl, a.contents.clone())],
                    vec![b.clone()],
                )
            } else {
                // Overlapping deletes: remove overlap from both sides.
                let ov_start = a_start.max(b_start);
                let ov_end = a_end.min(b_end);
                let mut a_prime = Vec::new();
                let mut b_prime = Vec::new();

                if a_start < ov_start {
                    let pre = char_slice(&a.contents, 0, ov_start - a_start);
                    if !pre.is_empty() {
                        a_prime.push(Atom::delete(a_start, pre));
                    }
                }
                if a_end > ov_end {
                    let post = char_slice(&a.contents, ov_end - a_start, al);
                    if !post.is_empty() {
                        a_prime.push(Atom::delete(b_start.min(a_start), post));
                    }
                }

                if b_start < ov_start {
                    let pre = char_slice(&b.contents, 0, ov_start - b_start);
                    if !pre.is_empty() {
                        b_prime.push(Atom::delete(b_start, pre));
                    }
                }
                if b_end > ov_end {
                    let post = char_slice(&b.contents, ov_end - b_start, bl);
                    if !post.is_empty() {
                        b_prime.push(Atom::delete(a_start.min(b_start), post));
                    }
                }
                (a_prime, b_prime)
            }
        }
    }
}

/// Transforms two sequential atom lists `(a_list, b_list)` generated from the
/// same base document state.
pub fn transform_lists(a_list: &[Atom], b_list: &[Atom], a_wins: bool) -> (Vec<Atom>, Vec<Atom>) {
    let mut b_cur: Vec<Atom> = b_list.to_vec();
    let mut a_out: Vec<Atom> = Vec::new();

    for a in a_list {
        let mut a_parts = vec![a.clone()];
        let mut next_b = Vec::new();
        for b in &b_cur {
            let mut b_parts = vec![b.clone()];
            let mut next_a_parts = Vec::new();
            for ap in &a_parts {
                let mut cur_ap = vec![ap.clone()];
                let mut next_b_parts = Vec::new();
                for bp in &b_parts {
                    let mut step_a = Vec::new();
                    let mut cur_bp = vec![bp.clone()];
                    for x in &cur_ap {
                        let mut step_b = Vec::new();
                        let mut cur_x = vec![x.clone()];
                        for y in &cur_bp {
                            let mut next_x = Vec::new();
                            for xi in &cur_x {
                                let (xp, yp) = transform_atom_pair(xi, y, a_wins);
                                next_x.extend(xp);
                                step_b.extend(yp);
                            }
                            cur_x = next_x;
                        }
                        step_a.extend(cur_x);
                        cur_bp = step_b;
                    }
                    cur_ap = step_a;
                    next_b_parts.extend(cur_bp);
                }
                next_a_parts.extend(cur_ap);
                b_parts = next_b_parts;
            }
            a_parts = next_a_parts;
            next_b.extend(b_parts);
        }
        a_out.extend(a_parts);
        b_cur = next_b;
    }

    (a_out, b_cur)
}

/// Client-side Jupiter OT session for one open live-editing script document.
#[derive(Clone, Debug)]
pub struct JupiterClient {
    pub session_id: i32,
    pub script_guid: String,
    pub opened: bool,
    pub text: String,
    pub local_ts: u64,
    pub remote_ts: u64,
    pub outgoing: Vec<JupiterOp>,
}

impl JupiterClient {
    pub fn new(session_id: i32, script_guid: String) -> Self {
        Self {
            session_id,
            script_guid,
            opened: false,
            text: String::new(),
            local_ts: 0,
            remote_ts: 0,
            outgoing: Vec::new(),
        }
    }

    /// Server acknowledged `BeginEdit` with `OpenedWithSource(id, source)`.
    pub fn on_opened(&mut self, source: String) {
        self.opened = true;
        self.text = source;
        self.local_ts = 0;
        self.remote_ts = 0;
        self.outgoing.clear();
    }

    /// Records a local edit to `new_text` and returns the `JupiterOp` to transmit
    /// via `LiveScriptingService.SendOperation`, or `None` if text is unchanged.
    pub fn local_edit(&mut self, new_text: &str) -> Option<JupiterOp> {
        let atoms = diff_to_atoms(&self.text, new_text);
        if atoms.is_empty() {
            return None;
        }
        self.text = new_text.to_string();
        let op = JupiterOp {
            atoms,
            timestamps: Timestamps {
                local: self.local_ts,
                remote: self.remote_ts,
            },
        };
        self.local_ts += 1;
        self.outgoing.push(op.clone());
        Some(op)
    }

    /// Integrates a remote `SendOperation` from the Team Create server.
    /// Returns `(updated_text, transformed_atoms)` so the editor can adjust the
    /// user's local caret/selection offsets cleanly.
    pub fn receive_remote(&mut self, remote_op: &JupiterOp) -> (String, Vec<Atom>) {
        // Drop local ops already acknowledged by the server's remote clock.
        self.outgoing
            .retain(|op| op.timestamps.local >= remote_op.timestamps.remote);

        let mut incoming = remote_op.atoms.clone();
        for queued in &mut self.outgoing {
            // Server wins tiebreaks (`a_wins = false` for local queued op).
            let (local_prime, remote_prime) = transform_lists(&queued.atoms, &incoming, false);
            queued.atoms = local_prime;
            incoming = remote_prime;
        }

        self.text = apply_atoms(&self.text, &incoming);
        self.remote_ts += 1;
        (self.text.clone(), incoming)
    }

    pub fn timestamps(&self) -> Timestamps {
        Timestamps {
            local: self.local_ts,
            remote: self.remote_ts,
        }
    }
}

/// One remote collaborator caret/selection span inside a script document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CursorSpan {
    pub anchor_line: usize,
    pub anchor_col: usize,
    pub pos_line: usize,
    pub pos_col: usize,
}

/// Remote collaborator cursor set matching Studio's `RemoteCursorService` wire format.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UserCursors {
    pub owner_user_id: i64,
    pub player_name: String,
    pub cursors: Vec<CursorSpan>,
    /// Wire key is intentionally spelled `"maybeOudated"` to match Studio.
    pub maybe_outdated: bool,
}

/// Encodes a client's cursor/selection update for
/// `RemoteCursorService.UpdateClientRemoteCursorPosition`.
///
/// Wire format uses 0-based line/column indices (`anchorLineIndex`,
/// `anchorCursorIndex`, `positionLineIndex`, `positionCursorIndex`), top-level
/// `"cursors"`, and `"serializedTimestamps"` as a JSON string.
pub fn encode_remote_cursor(cursors: &[CursorSpan], ts: Timestamps) -> String {
    let items: Vec<Value> = cursors
        .iter()
        .map(|c| {
            serde_json::json!({
                "anchorLineIndex": c.anchor_line.saturating_sub(1),
                "anchorCursorIndex": c.anchor_col.saturating_sub(1),
                "positionLineIndex": c.pos_line.saturating_sub(1),
                "positionCursorIndex": c.pos_col.saturating_sub(1),
            })
        })
        .collect();
    let ts_str = serde_json::json!({
        "local": ts.local,
        "remote": ts.remote,
    })
    .to_string();
    serde_json::json!({
        "cursors": items,
        "serializedTimestamps": ts_str,
    })
    .to_string()
}

fn parse_one_user_cursors(obj: &serde_json::Map<String, Value>) -> Option<UserCursors> {
    let owner_user_id = obj
        .get("ownerUserId")
        .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()))?;
    let player_name = obj
        .get("playerName")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let maybe_outdated = obj
        .get("maybeOudated")
        .or_else(|| obj.get("maybeOutdated"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut cursors = Vec::new();
    if let Some(arr) = obj.get("cursors").and_then(Value::as_array) {
        for item in arr {
            let Some(m) = item.as_object() else { continue };
            let to_one_based = |k: &str| -> Option<usize> {
                m.get(k)
                    .and_then(Value::as_i64)
                    .filter(|&v| v >= 0)
                    .map(|v| (v as usize).saturating_add(1))
            };
            let Some(pos_line) = to_one_based("positionLineIndex") else {
                continue;
            };
            let pos_col = to_one_based("positionCursorIndex").unwrap_or(1);
            let anchor_line = to_one_based("anchorLineIndex").unwrap_or(pos_line);
            let anchor_col = to_one_based("anchorCursorIndex").unwrap_or(pos_col);
            cursors.push(CursorSpan {
                anchor_line,
                anchor_col,
                pos_line,
                pos_col,
            });
        }
    }
    Some(UserCursors {
        owner_user_id,
        player_name,
        cursors,
        maybe_outdated,
    })
}

/// Decodes a `RemoteCursorService.BroadcastRemoteCursorPositions` JSON payload.
/// Accepts single-user object, user-id keyed map, or array forms.
pub fn decode_remote_cursors(json: &str) -> Vec<UserCursors> {
    let Ok(root) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let Some(uc_val) = root.get("userCursors").or(Some(&root)) else {
        return out;
    };
    match uc_val {
        Value::Object(map) => {
            if let Some(single) = parse_one_user_cursors(map) {
                out.push(single);
            } else {
                for v in map.values() {
                    if let Some(inner) = v.as_object().and_then(parse_one_user_cursors) {
                        out.push(inner);
                    }
                }
            }
        }
        Value::Array(arr) => {
            for v in arr {
                if let Some(inner) = v.as_object().and_then(parse_one_user_cursors) {
                    out.push(inner);
                }
            }
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jupiter_op_json_roundtrip() {
        let op = JupiterOp {
            atoms: vec![Atom::delete(3, "old"), Atom::insert(3, "new🦊")],
            timestamps: Timestamps { local: 4, remote: 2 },
        };
        let s = op.to_json();
        let parsed = JupiterOp::from_json(&s).unwrap();
        assert_eq!(parsed, op);
    }

    #[test]
    fn unicode_diff_and_apply() {
        let a = "local s = 'héllo 🦊 world'\n";
        let b = "local s = 'héllo 🚀 世界 world'\n";
        let atoms = diff_to_atoms(a, b);
        assert_eq!(apply_atoms(a, &atoms), b);
    }

    #[test]
    fn two_clients_converge_under_concurrent_edits() {
        let initial = "local x = 10\nprint(x)\n";
        let mut client_a = JupiterClient::new(1, "guid-1".into());
        let mut client_b = JupiterClient::new(2, "guid-1".into());
        client_a.on_opened(initial.into());
        client_b.on_opened(initial.into());

        // Simulated server state for each client link (classic Jupiter 2-party).
        let mut server_doc = initial.to_string();
        let mut srv_a_local = 0u64; // server->A ops
        let mut srv_a_remote = 0u64; // A->server ops processed
        let mut srv_a_out: Vec<JupiterOp> = Vec::new();
        let mut srv_b_local = 0u64;
        let mut srv_b_remote = 0u64;
        let mut srv_b_out: Vec<JupiterOp> = Vec::new();

        // Concurrent edits on both clients before either hears from server.
        let op_a1 = client_a.local_edit("local x = 100\nprint(x)\n").unwrap();
        let op_a2 = client_a.local_edit("local x = 100\nprint(x, 'A')\n").unwrap();
        let op_b1 = client_b.local_edit("local value = 10\nprint(x)\n").unwrap();
        let op_b2 = client_b.local_edit("local value = 10\nwarn(x)\n").unwrap();

        let mut deliver_to_server = |from_a: bool, op: JupiterOp| -> JupiterOp {
            if from_a {
                srv_a_out.retain(|q| q.timestamps.local >= op.timestamps.remote);
                let mut inc = op.atoms.clone();
                for q in &mut srv_a_out {
                    let (qp, ip) = transform_lists(&q.atoms, &inc, true);
                    q.atoms = qp;
                    inc = ip;
                }
                server_doc = apply_atoms(&server_doc, &inc);
                srv_a_remote += 1;
                let fwd = JupiterOp {
                    atoms: inc,
                    timestamps: Timestamps {
                        local: srv_b_local,
                        remote: srv_b_remote,
                    },
                };
                srv_b_local += 1;
                srv_b_out.push(fwd.clone());
                fwd
            } else {
                srv_b_out.retain(|q| q.timestamps.local >= op.timestamps.remote);
                let mut inc = op.atoms.clone();
                for q in &mut srv_b_out {
                    let (qp, ip) = transform_lists(&q.atoms, &inc, true);
                    q.atoms = qp;
                    inc = ip;
                }
                server_doc = apply_atoms(&server_doc, &inc);
                srv_b_remote += 1;
                let fwd = JupiterOp {
                    atoms: inc,
                    timestamps: Timestamps {
                        local: srv_a_local,
                        remote: srv_a_remote,
                    },
                };
                srv_a_local += 1;
                srv_a_out.push(fwd.clone());
                fwd
            }
        };

        let b_gets_1 = deliver_to_server(true, op_a1);
        let a_gets_1 = deliver_to_server(false, op_b1);
        let b_gets_2 = deliver_to_server(true, op_a2);
        let a_gets_2 = deliver_to_server(false, op_b2);

        client_b.receive_remote(&b_gets_1);
        client_a.receive_remote(&a_gets_1);
        client_b.receive_remote(&b_gets_2);
        client_a.receive_remote(&a_gets_2);

        assert_eq!(client_a.text, server_doc);
        assert_eq!(client_b.text, server_doc);
    }

    #[test]
    fn caret_offset_transforms_cleanly() {
        let atoms = vec![Atom::insert(2, "hello"), Atom::delete(0, "ab")];
        // offset 4 -> +5 = 9 -> -2 = 7
        assert_eq!(transform_char_offset(4, &atoms), 7);
    }

    #[test]
    fn remote_cursor_json_roundtrip_preserves_wire_spelling() {
        let span = CursorSpan {
            anchor_line: 10,
            anchor_col: 3,
            pos_line: 10,
            pos_col: 9,
        };
        let c2s = encode_remote_cursor(&[span], Timestamps { local: 1, remote: 2 });
        let v: Value = serde_json::from_str(&c2s).unwrap();
        assert_eq!(v["cursors"][0]["anchorLineIndex"], 9);
        assert_eq!(v["cursors"][0]["anchorCursorIndex"], 2);
        assert_eq!(v["cursors"][0]["positionLineIndex"], 9);
        assert_eq!(v["cursors"][0]["positionCursorIndex"], 8);
        assert!(v["serializedTimestamps"].is_string());

        let s2c = serde_json::json!({
            "userCursors": [{
                "ownerUserId": 42,
                "playerName": "Builder",
                "cursors": [{
                    "anchorLineIndex": 9,
                    "anchorCursorIndex": 2,
                    "positionLineIndex": 9,
                    "positionCursorIndex": 8,
                }],
                "maybeOudated": false,
            }],
            "timestamps": "{\"local\":1,\"remote\":2}"
        })
        .to_string();
        let decoded = decode_remote_cursors(&s2c);
        assert_eq!(
            decoded,
            vec![UserCursors {
                owner_user_id: 42,
                player_name: "Builder".into(),
                cursors: vec![span],
                maybe_outdated: false,
            }]
        );
    }
}
