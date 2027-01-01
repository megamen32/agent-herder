//! Size-bounded projections of rendered gateway history and CLI job previews.
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

/// AHAP frame limit including the LF terminator (same budget as the zcode export).
const FRAME_BUDGET_BYTES: usize = 4 * 1024 * 1024;
/// Reserve for the JSON-RPC envelope and an id of up to 4096 bytes.
const ENVELOPE_RESERVE_BYTES: usize = 4096 + 512;
const LIMITATION: &str = "Hermes public MCP bridge exposes rendered user/assistant messages only; tool records and native export are unavailable.";

/// TS `timestampCoverage`: `partial` only when every message carries a timestamp.
pub(super) fn coverage(messages: &[Value]) -> &'static str {
    if messages.iter().all(|m| m.get("timestamp").is_some()) {
        "partial"
    } else {
        "none"
    }
}

/// The rendered messages as one JSON array plus LF, as TS `JSON.stringify(messages) + "\n"`.
pub(super) fn archive_bytes(messages: &[Value]) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(messages).unwrap_or_default();
    bytes.push(b'\n');
    bytes
}

/// Builds the `RawTranscriptExport` wire value, or `None` when it cannot fit one AHAP frame.
/// Refuses instead of truncating, because a partial archive would look complete.
pub(super) fn export(session: &str, messages: &[Value]) -> Option<Value> {
    projected("observed-gateway-messages", &format!("hermes:mcp:messages_read:{session}"), LIMITATION, messages)
}

pub(super) fn export_job(session: &str, messages: &[Value]) -> Option<Value> {
    projected(
        "rendered-cli-job-messages",
        &format!("hermes:cli-job:{session}"),
        "Only retained, redacted CLI progress previews and submitted messages; not a native Hermes archive.",
        messages,
    )
}

fn projected(kind: &str, location: &str, limitation: &str, messages: &[Value]) -> Option<Value> {
    let result = json!({
        "bytes_base64": STANDARD.encode(archive_bytes(messages)),
        "complete": false,
        "source": {
            "kind": kind,
            "location": location,
            "format": "json",
        },
        "timestampCoverage": coverage(messages),
        "limitations": [limitation],
    });
    let size = serde_json::to_vec(&result).ok()?.len();
    (size + ENVELOPE_RESERVE_BYTES < FRAME_BUDGET_BYTES).then_some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coverage_table() {
        let stamped = json!({"role": "user", "timestamp": "2023-11-14T22:13:20.000Z"});
        let bare = json!({"role": "assistant"});
        let cases: [(Vec<Value>, &str); 4] = [
            (vec![], "partial"),
            (vec![stamped.clone()], "partial"),
            (vec![stamped.clone(), bare.clone()], "none"),
            (vec![bare], "none"),
        ];
        for (messages, want) in cases {
            assert_eq!(coverage(&messages), want, "{messages:?}");
        }
    }

    #[test]
    fn archive_bytes_are_json_array_with_newline() {
        assert_eq!(archive_bytes(&[]), b"[]\n".to_vec());
        assert_eq!(
            archive_bytes(&[json!({"role": "user", "text": "hi"})]),
            b"[{\"role\":\"user\",\"text\":\"hi\"}]\n".to_vec()
        );
    }

    #[test]
    fn export_is_incomplete_gateway_archive() {
        let messages = [json!({"role": "user", "text": "hi"})];
        let result = export("agent:a", &messages).unwrap();
        let decoded = STANDARD
            .decode(result["bytes_base64"].as_str().unwrap())
            .unwrap();
        assert_eq!(decoded, archive_bytes(&messages));
        assert_eq!(result["complete"], false);
        assert_eq!(
            result["source"],
            json!({
                "kind": "observed-gateway-messages",
                "location": "hermes:mcp:messages_read:agent:a",
                "format": "json",
            })
        );
        assert_eq!(result["timestampCoverage"], "none");
        assert_eq!(result["limitations"], json!([LIMITATION]));
    }

    #[test]
    fn cli_projection_is_not_a_native_archive() {
        let messages = [json!({"role":"assistant","text":"safe preview"})];
        let value = export_job("job", &messages).unwrap();
        assert_eq!(value["source"]["kind"], "rendered-cli-job-messages");
        assert_eq!(value["source"]["location"], "hermes:cli-job:job");
        assert_eq!(value["complete"], false);
        assert_eq!(STANDARD.decode(value["bytes_base64"].as_str().unwrap()).unwrap(), archive_bytes(&messages));
    }

    #[test]
    fn export_refuses_instead_of_truncating() {
        let huge = [json!({"role": "user", "text": "x".repeat(FRAME_BUDGET_BYTES)})];
        assert!(export("agent:a", &huge).is_none());
    }
}
