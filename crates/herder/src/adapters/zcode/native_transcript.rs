//! Pure core of the complete ZCode native transcript (port of the validation and
//! document shape in `zcode-native-transcript.ts`). SQLite reads live in
//! `native_transcript_db`; nothing here touches files, databases or clocks.
use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, json};

pub const SCHEMA: &str = "agent-herder/zcode-native-sqlite-transcript@1";
/// Same ceiling as `ZCODE_TRANSCRIPT_MAX_BYTES` in the TS adapter.
pub const MAX_BYTES: usize = 16 * 1024 * 1024;

/// Closed failure codes; the same strings the TS diagnostic carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    SessionNotFound,
    IdentityMismatch,
    RowInvalid,
    Oversize,
    CurrentConversationUnverified,
    SourceMissing,
    SourceUnreadable,
}

impl Failure {
    pub fn code(self) -> &'static str {
        match self {
            Self::SessionNotFound => "session_not_found",
            Self::IdentityMismatch => "native_identity_mismatch",
            Self::RowInvalid => "native_row_invalid",
            Self::Oversize => "native_source_oversize",
            Self::CurrentConversationUnverified => "native_current_conversation_unverified",
            Self::SourceMissing => "native_source_missing",
            Self::SourceUnreadable => "native_source_unreadable",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Measure {
    pub count: i64,
    pub bytes: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MessageRow {
    pub id: String,
    pub session_id: String,
    pub data: String,
    pub sequence: Option<i64>,
    pub time_created: Option<i64>,
    pub time_updated: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PartRow {
    pub id: String,
    pub session_id: String,
    pub message_id: String,
    pub data: String,
    pub sequence: Option<i64>,
    pub time_created: Option<i64>,
    pub time_updated: Option<i64>,
}

/// Native ids are opaque, nonempty, at most 4096 UTF-16 units, no control bytes.
pub fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.encode_utf16().count() <= 4096
        && !value.chars().any(|c| c.is_ascii_control())
}

/// Both transcript tables must exist, or the current-conversation proof is void.
pub fn check_columns(columns: &[String]) -> Result<(), Failure> {
    let has = |name: &str| columns.iter().any(|column| column == name);
    if has("revert") && has("time_deleted") {
        Ok(())
    } else {
        Err(Failure::CurrentConversationUnverified)
    }
}

/// The session row must exist, match the requested id and be neither reverted
/// nor deleted. Reverted or deleted conversations need a branch-aware reader.
pub fn check_session<'a>(
    session_id: &str,
    row: Option<&'a Map<String, Value>>,
) -> Result<&'a Map<String, Value>, Failure> {
    if !valid_id(session_id) {
        return Err(Failure::IdentityMismatch);
    }
    let row = row.ok_or(Failure::SessionNotFound)?;
    if row.get("id").and_then(Value::as_str) != Some(session_id) {
        return Err(Failure::IdentityMismatch);
    }
    let open = |key: &str| !matches!(row.get(key), Some(Value::Null));
    if open("revert") || open("time_deleted") {
        return Err(Failure::CurrentConversationUnverified);
    }
    Ok(row)
}

/// Measured before any full payload is read. Oversize is refused here so a
/// huge conversation never allocates the full export.
pub fn check_size(messages: Measure, parts: Measure, max_bytes: usize) -> Result<(), Failure> {
    if messages.count < 0 || parts.count < 0 {
        return Err(Failure::Oversize);
    }
    let total = messages.bytes.saturating_add(parts.bytes);
    if total > i64::try_from(max_bytes).unwrap_or(i64::MAX) {
        Err(Failure::Oversize)
    } else {
        Ok(())
    }
}

fn native_object(data: &str) -> Result<Map<String, Value>, Failure> {
    match serde_json::from_str::<Value>(data) {
        Ok(Value::Object(object)) => Ok(object),
        _ => Err(Failure::RowInvalid),
    }
}

fn identity(object: &Map<String, Value>, keys: &[&str], expected: &str) -> Result<(), Failure> {
    let mismatch = keys
        .iter()
        .filter_map(|key| object.get(*key))
        .any(|value| value != &json!(expected));
    if mismatch {
        Err(Failure::IdentityMismatch)
    } else {
        Ok(())
    }
}

struct Slot {
    info: Map<String, Value>,
    parts: Vec<Value>,
    part_rows: Vec<Value>,
    native_row: Value,
}

fn provenance(sequence: Option<i64>, created: Option<i64>, updated: Option<i64>) -> Value {
    json!({"sequence": sequence, "time_created": created, "time_updated": updated})
}

/// Builds the canonical document. `counts` are the row counts measured in the
/// same transaction; a mismatch means the snapshot moved and is refused.
pub fn build(
    session_id: &str,
    session: &Map<String, Value>,
    messages: &[MessageRow],
    parts: &[PartRow],
    counts: (i64, i64),
    max_bytes: usize,
) -> Result<Vec<u8>, Failure> {
    if i64::try_from(messages.len()) != Ok(counts.0) || i64::try_from(parts.len()) != Ok(counts.1) {
        return Err(Failure::RowInvalid);
    }
    let mut slots: Vec<Slot> = Vec::with_capacity(messages.len());
    let mut index: HashMap<&str, usize> = HashMap::with_capacity(messages.len());
    for row in messages {
        if !valid_id(&row.id) || row.session_id != session_id || index.contains_key(row.id.as_str())
        {
            return Err(Failure::IdentityMismatch);
        }
        let mut info = native_object(&row.data)?;
        identity(&info, &["messageId", "id"], &row.id)?;
        identity(&info, &["sessionId", "sessionID"], session_id)?;
        if !matches!(
            info.get("role").and_then(Value::as_str),
            Some("user" | "assistant")
        ) {
            return Err(Failure::RowInvalid);
        }
        info.insert("messageId".into(), json!(row.id));
        info.insert("sessionId".into(), json!(session_id));
        index.insert(row.id.as_str(), slots.len());
        slots.push(Slot {
            info,
            parts: vec![],
            part_rows: vec![],
            native_row: provenance(row.sequence, row.time_created, row.time_updated),
        });
    }
    let mut seen_parts: HashSet<&str> = HashSet::with_capacity(parts.len());
    for row in parts {
        let Some(&at) = index.get(row.message_id.as_str()) else {
            return Err(Failure::IdentityMismatch);
        };
        if !valid_id(&row.id) || row.session_id != session_id || !seen_parts.insert(row.id.as_str())
        {
            return Err(Failure::IdentityMismatch);
        }
        let mut part = native_object(&row.data)?;
        identity(&part, &["partId", "id"], &row.id)?;
        identity(&part, &["messageId", "messageID"], &row.message_id)?;
        identity(&part, &["sessionId", "sessionID"], session_id)?;
        part.insert("partId".into(), json!(row.id));
        part.insert("messageId".into(), json!(row.message_id));
        part.insert("sessionId".into(), json!(session_id));
        let slot = &mut slots[at];
        slot.parts.push(Value::Object(part));
        slot.part_rows.push(json!({
            "partId": row.id,
            "sequence": row.sequence,
            "time_created": row.time_created,
            "time_updated": row.time_updated,
        }));
    }
    let mut session = session.clone();
    session.insert("sessionId".into(), json!(session_id));
    let document = json!({
        "schema": SCHEMA,
        "snapshot": {
            "consistency": "sqlite-read-transaction",
            "currentConversation": true,
            "messageCount": messages.len(),
            "partCount": parts.len(),
        },
        "session": session,
        "messages": slots.into_iter().map(|slot| json!({
            "info": slot.info,
            "parts": slot.parts,
            "nativeRow": slot.native_row,
            "nativePartRows": slot.part_rows,
        })).collect::<Vec<Value>>(),
    });
    let bytes = serde_json::to_vec(&document).map_err(|_| Failure::RowInvalid)?;
    if bytes.len() > max_bytes {
        return Err(Failure::Oversize);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session_row(revert: Value, deleted: Value) -> Map<String, Value> {
        let mut row = Map::new();
        row.insert("id".into(), json!("sess"));
        row.insert("revert".into(), revert);
        row.insert("time_deleted".into(), deleted);
        row.insert("directory".into(), json!("/repo"));
        row
    }

    fn message(id: &str, data: &str) -> MessageRow {
        MessageRow {
            id: id.into(),
            session_id: "sess".into(),
            data: data.into(),
            sequence: Some(1),
            time_created: Some(10),
            time_updated: Some(11),
        }
    }

    fn part(id: &str, message_id: &str, data: &str) -> PartRow {
        PartRow {
            id: id.into(),
            session_id: "sess".into(),
            message_id: message_id.into(),
            data: data.into(),
            sequence: Some(2),
            time_created: None,
            time_updated: Some(12),
        }
    }

    #[test]
    fn ids_reject_empty_control_and_oversized_values() {
        let long = "x".repeat(4097);
        for (value, want) in [
            ("a", true),
            ("", false),
            ("a\nb", false),
            ("a\u{7f}", false),
            (long.as_str(), false),
        ] {
            assert_eq!(valid_id(value), want, "{value:?}");
        }
    }

    #[test]
    fn columns_require_both_revert_and_time_deleted() {
        let cols = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        assert!(check_columns(&cols(&["id", "revert", "time_deleted"])).is_ok());
        assert_eq!(
            check_columns(&cols(&["id", "revert"])),
            Err(Failure::CurrentConversationUnverified)
        );
        assert_eq!(
            check_columns(&cols(&["time_deleted"])),
            Err(Failure::CurrentConversationUnverified)
        );
    }

    #[test]
    fn session_must_exist_match_and_be_current() {
        let ok = session_row(Value::Null, Value::Null);
        assert!(check_session("sess", Some(&ok)).is_ok());
        assert_eq!(check_session("sess", None), Err(Failure::SessionNotFound));
        assert_eq!(
            check_session("other", Some(&ok)),
            Err(Failure::IdentityMismatch)
        );
        assert_eq!(check_session("", Some(&ok)), Err(Failure::IdentityMismatch));
        let reverted = session_row(json!("msg-2"), Value::Null);
        assert_eq!(
            check_session("sess", Some(&reverted)),
            Err(Failure::CurrentConversationUnverified)
        );
        let deleted = session_row(Value::Null, json!(5));
        assert_eq!(
            check_session("sess", Some(&deleted)),
            Err(Failure::CurrentConversationUnverified)
        );
        let mut missing_revert = session_row(Value::Null, Value::Null);
        missing_revert.remove("revert");
        assert_eq!(
            check_session("sess", Some(&missing_revert)),
            Err(Failure::CurrentConversationUnverified)
        );
    }

    #[test]
    fn size_gate_sums_both_tables_and_refuses_negative_counts() {
        let m = |count, bytes| Measure { count, bytes };
        assert!(check_size(m(1, 10), m(1, 10), 20).is_ok());
        assert_eq!(check_size(m(1, 10), m(1, 11), 20), Err(Failure::Oversize));
        assert_eq!(check_size(m(-1, 0), m(0, 0), 20), Err(Failure::Oversize));
    }

    #[test]
    fn build_nests_parts_and_keeps_native_provenance() {
        let session = session_row(Value::Null, Value::Null);
        let messages = [message("m1", r#"{"role":"user","messageId":"m1"}"#)];
        let parts = [part("p1", "m1", r#"{"type":"text","text":"hi"}"#)];
        let bytes = build("sess", &session, &messages, &parts, (1, 1), MAX_BYTES).unwrap();
        let doc: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(doc["schema"], SCHEMA);
        assert_eq!(
            doc["snapshot"],
            json!({"consistency":"sqlite-read-transaction","currentConversation":true,"messageCount":1,"partCount":1})
        );
        assert_eq!(doc["session"]["sessionId"], "sess");
        assert_eq!(doc["messages"][0]["info"]["messageId"], "m1");
        assert_eq!(doc["messages"][0]["info"]["sessionId"], "sess");
        assert_eq!(doc["messages"][0]["parts"][0]["partId"], "p1");
        assert_eq!(doc["messages"][0]["parts"][0]["text"], "hi");
        assert_eq!(
            doc["messages"][0]["nativeRow"],
            json!({"sequence":1,"time_created":10,"time_updated":11})
        );
        assert_eq!(
            doc["messages"][0]["nativePartRows"][0]["time_created"],
            Value::Null
        );
    }

    #[test]
    fn build_refuses_identity_role_and_shape_violations() {
        let session = session_row(Value::Null, Value::Null);
        let ok_part = |id: &str, msg: &str| part(id, msg, r#"{"type":"text"}"#);
        let cases: Vec<(&str, Vec<MessageRow>, Vec<PartRow>, (i64, i64), Failure)> = vec![
            (
                "mismatched message id",
                vec![message("m1", r#"{"role":"user","messageId":"other"}"#)],
                vec![],
                (1, 0),
                Failure::IdentityMismatch,
            ),
            (
                "foreign session in info",
                vec![message("m1", r#"{"role":"user","sessionId":"x"}"#)],
                vec![],
                (1, 0),
                Failure::IdentityMismatch,
            ),
            (
                "tool role is not transcript",
                vec![message("m1", r#"{"role":"tool"}"#)],
                vec![],
                (1, 0),
                Failure::RowInvalid,
            ),
            (
                "non-object json",
                vec![message("m1", "[1]")],
                vec![],
                (1, 0),
                Failure::RowInvalid,
            ),
            (
                "part for unknown message",
                vec![message("m1", r#"{"role":"user"}"#)],
                vec![ok_part("p1", "ghost")],
                (1, 1),
                Failure::IdentityMismatch,
            ),
            (
                "duplicate part id",
                vec![message("m1", r#"{"role":"user"}"#)],
                vec![ok_part("p1", "m1"), ok_part("p1", "m1")],
                (1, 2),
                Failure::IdentityMismatch,
            ),
            (
                "count moved since measure",
                vec![message("m1", r#"{"role":"user"}"#)],
                vec![],
                (2, 0),
                Failure::RowInvalid,
            ),
        ];
        for (name, messages, parts, counts, want) in cases {
            assert_eq!(
                build("sess", &session, &messages, &parts, counts, MAX_BYTES),
                Err(want),
                "{name}"
            );
        }
    }

    #[test]
    fn build_refuses_documents_over_the_byte_ceiling() {
        let session = session_row(Value::Null, Value::Null);
        let messages = [message("m1", r#"{"role":"user"}"#)];
        assert_eq!(
            build("sess", &session, &messages, &[], (1, 0), 16),
            Err(Failure::Oversize)
        );
    }

    #[test]
    fn failure_codes_match_the_ts_diagnostic_vocabulary() {
        assert_eq!(Failure::SessionNotFound.code(), "session_not_found");
        assert_eq!(Failure::Oversize.code(), "native_source_oversize");
        assert_eq!(
            Failure::CurrentConversationUnverified.code(),
            "native_current_conversation_unverified"
        );
    }
}
