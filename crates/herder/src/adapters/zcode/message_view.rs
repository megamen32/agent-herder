//! Pure shaping for `getSessionMessages`: limit validation with the TS runner's
//! bounds and the projection of normalized ZCode messages to SessionMessageView.
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};

use crate::adapters::ahap_dispatch::Fault;
use crate::adapters::zcode::read::{ZcodeMessageRole, ZcodeSessionEntry, ZcodeSessionMessage};
use crate::domain::address::{InstanceRef, SessionAddress};

/// Same default as `ZcodeAdapter.getSessionMessages(id, limit = 100)`.
pub const DEFAULT_MESSAGE_LIMIT: u32 = 100;
pub const MAX_MESSAGE_LIMIT: u32 = 200;

const INVALID_LIMIT: Fault = Fault {
    code: -32602,
    message: "getSessionMessages requires exact session id and limit 1..200",
    data: None,
};

/// Absent means the adapter default; any supplied value must be 1..=200.
pub fn resolve_message_limit(requested: Option<u32>) -> Result<u32, Fault> {
    match requested {
        None => Ok(DEFAULT_MESSAGE_LIMIT),
        Some(limit) if (1..=MAX_MESSAGE_LIMIT).contains(&limit) => Ok(limit),
        Some(_) => Err(INVALID_LIMIT),
    }
}

/// Native timestamps are epoch milliseconds or RFC 3339 text. Anything else is
/// omitted rather than replaced by the current time.
pub fn timestamp_text(created: Option<&Value>) -> Option<String> {
    match created? {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().filter(|f| f.is_finite()).map(|f| f as i64))
            .and_then(DateTime::from_timestamp_millis)
            .map(|at| at.to_rfc3339_opts(SecondsFormat::Millis, true)),
        Value::String(text) => DateTime::parse_from_rfc3339(text).ok().map(|at| {
            at.with_timezone(&Utc)
                .to_rfc3339_opts(SecondsFormat::Millis, true)
        }),
        _ => None,
    }
}

/// Projects one normalized message to the wire SessionMessageView. Text is the
/// concatenation of native text parts, so per-part structure is not preserved.
pub fn message_view(message: &ZcodeSessionMessage, session_id: &str) -> Value {
    let role = match message.role {
        ZcodeMessageRole::User => "user",
        ZcodeMessageRole::Assistant => "assistant",
    };
    let mut view = json!({
        "id": message.message_id,
        "nativeMessageId": message.message_id,
        "role": role,
        "sessionId": session_id,
        "parts": [],
    });
    if let Some(timestamp) = timestamp_text(message.created_at.as_ref()) {
        view["timestamp"] = json!(timestamp);
    }
    if !message.text.is_empty() {
        view["text"] = json!(message.text);
        view["parts"] = json!([{ "type": "text", "text": message.text }]);
    }
    if let Some(parent) = &message.parent_message_id {
        view["nativeParentMessageId"] = json!(parent);
    }
    if let Some(turn) = &message.turn_id {
        view["turnId"] = json!(turn);
    }
    view
}

pub fn message_views(messages: &[ZcodeSessionMessage], session_id: &str) -> Value {
    Value::Array(
        messages
            .iter()
            .map(|message| message_view(message, session_id))
            .collect(),
    )
}

/// The reader needs the exact native address and the absolute workspace the
/// session was listed under; both come from the observed task row.
pub fn session_entry(
    instance: InstanceRef,
    session_id: &str,
    workspace: &str,
) -> ZcodeSessionEntry {
    ZcodeSessionEntry {
        address: SessionAddress {
            instance,
            native_session_id: session_id.to_owned(),
        },
        workspace_path: workspace.into(),
        status: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::zcode::read::ZcodeMessageRole::{Assistant, User};

    #[test]
    fn limit_defaults_and_bounds() {
        let cases = [
            (None, Ok(100)),
            (Some(1), Ok(1)),
            (Some(200), Ok(200)),
            (Some(0), Err(INVALID_LIMIT)),
            (Some(201), Err(INVALID_LIMIT)),
        ];
        for (requested, want) in cases {
            assert_eq!(resolve_message_limit(requested), want, "{requested:?}");
        }
    }

    #[test]
    fn timestamps_accept_epoch_millis_and_rfc3339_only() {
        let cases = [
            (json!(1730000000000i64), Some("2024-10-27T03:33:20.000Z")),
            (json!(1730000000000.0), Some("2024-10-27T03:33:20.000Z")),
            (
                json!("2026-11-07T10:00:00+02:00"),
                Some("2026-11-07T08:00:00.000Z"),
            ),
            (json!("yesterday"), None),
            (json!(true), None),
        ];
        for (value, want) in cases {
            assert_eq!(timestamp_text(Some(&value)).as_deref(), want, "{value}");
        }
        assert_eq!(timestamp_text(None), None);
    }

    fn message(role: ZcodeMessageRole, text: &str) -> ZcodeSessionMessage {
        ZcodeSessionMessage {
            message_id: "m-1".into(),
            role,
            parent_message_id: Some("p-0".into()),
            turn_id: None,
            created_at: Some(json!(1730000000000i64)),
            text: text.into(),
        }
    }

    #[test]
    fn view_keeps_native_identity_and_omits_absent_fields() {
        let view = message_view(&message(User, "hello"), "sess");
        assert_eq!(
            view,
            json!({
                "id": "m-1",
                "nativeMessageId": "m-1",
                "role": "user",
                "sessionId": "sess",
                "parts": [{"type": "text", "text": "hello"}],
                "timestamp": "2024-10-27T03:33:20.000Z",
                "text": "hello",
                "nativeParentMessageId": "p-0",
            })
        );
    }

    #[test]
    fn view_without_text_has_no_text_fields_and_turn_is_kept_when_present() {
        let mut empty = message(Assistant, "");
        empty.created_at = None;
        empty.turn_id = Some("turn-9".into());
        let view = message_view(&empty, "sess");
        assert_eq!(view["role"], "assistant");
        assert_eq!(view["parts"], json!([]));
        assert_eq!(view["turnId"], "turn-9");
        assert!(view.get("text").is_none());
        assert!(view.get("timestamp").is_none());
    }

    #[test]
    fn views_keep_order_and_empty_list_is_an_array() {
        assert_eq!(message_views(&[], "sess"), json!([]));
        let rows = [message(User, "a"), message(Assistant, "b")];
        let views = message_views(&rows, "sess");
        assert_eq!(views[0]["role"], "user");
        assert_eq!(views[1]["role"], "assistant");
    }

    #[test]
    fn entry_carries_exact_address_and_workspace() {
        let instance =
            serde_json::from_value(json!({"node": "local", "instance_id": "i"})).unwrap();
        let entry = session_entry(instance, "sess", "/repo");
        assert_eq!(entry.address.native_session_id, "sess");
        assert_eq!(entry.workspace_path.to_string_lossy(), "/repo");
        assert_eq!(entry.status, None);
    }
}
