//! Pure TS-parity rules for Qoder JSONL rows (`src/adapters/qoder.ts`).
//! Kept apart from `qoder::QoderReader::message`, which the Claude native route shares.
use serde_json::{Value, json};

/// TS `parseSessionFile` role rule: `message.role` wins when it is a string, else `entry.type`.
/// A row whose `entry.type` is `user` is a user row; `assistant` applies only when it is not user.
pub(crate) fn role(row: &Value) -> Option<&'static str> {
    let ty = row["type"].as_str();
    let role = row["message"]["role"].as_str().or(ty);
    if role == Some("user") || ty == Some("user") {
        Some("user")
    } else if role == Some("assistant") || ty == Some("assistant") {
        Some("assistant")
    } else {
        None
    }
}

/// TS `extractContent`: strings pass through unchanged; part arrays keep `text` parts,
/// join them with a space and trim the result.
pub(crate) fn text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|p| p["type"] == "text")
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join(" ")
            .trim()
            .to_owned(),
        _ => String::new(),
    }
}

/// A listed message: user or assistant role with non-empty text, id from `uuid` or `session:line`.
pub(crate) fn message(row: &Value, session: &str, index: usize) -> Option<Value> {
    let role = role(row)?;
    let text = text(&row["message"]["content"]);
    (!text.is_empty()).then(|| {
        let id = row["uuid"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{session}:{}", index + 1));
        json!({"id": id, "role": role, "text": text})
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn message_lists_only_non_empty_user_and_assistant_rows() {
        let cases = [
            (
                json!({"type":"user","message":{"role":"user","content":"hi"}}),
                Some(json!(["user", "hi"])),
            ),
            (
                json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":" ok "}]}}),
                Some(json!(["assistant", "ok"])),
            ),
            (
                json!({"type":"user","message":{"role":"user","content":""}}),
                None,
            ),
            (
                json!({"type":"system","message":{"role":"system","content":"x"}}),
                None,
            ),
        ];
        for (row, want) in cases {
            let got = message(&row, "s", 0).map(|m| json!([m["role"], m["text"]]));
            assert_eq!(got, want, "row {row}");
        }
    }

    #[test]
    fn message_id_prefers_uuid_then_session_line() {
        let with_uuid = json!({"uuid":"u1","type":"user","message":{"role":"user","content":"a"}});
        assert_eq!(message(&with_uuid, "s", 4).unwrap()["id"], "u1");
        let without = json!({"type":"user","message":{"role":"user","content":"a"}});
        assert_eq!(message(&without, "s", 4).unwrap()["id"], "s:5");
    }

    #[test]
    fn role_follows_ts_precedence() {
        let cases = [
            (
                json!({"type":"user","message":{"role":"assistant"}}),
                Some("user"),
            ),
            (
                json!({"type":"assistant","message":{"role":"user"}}),
                Some("user"),
            ),
            (json!({"message":{"role":"assistant"}}), Some("assistant")),
            (json!({"type":"assistant"}), Some("assistant")),
            (json!({"type":"user","message":{"role":5}}), Some("user")),
            (json!({"type":"system","message":{"role":"system"}}), None),
            (
                json!({"message":{"role":"system"},"type":"assistant"}),
                Some("assistant"),
            ),
            (json!({}), None),
        ];
        for (row, want) in cases {
            assert_eq!(role(&row), want, "row {row}");
        }
    }

    #[test]
    fn text_matches_ts_extract_content() {
        let cases = [
            (json!("  kept as is  "), "  kept as is  "),
            (
                json!([{"type":"text","text":" a "},{"type":"tool_use","text":"x"},{"type":"text","text":"b"}]),
                "a  b",
            ),
            (json!([{"type":"text","text":"  "}]), ""),
            (json!({"text":"object"}), ""),
            (Value::Null, ""),
        ];
        for (content, want) in cases {
            assert_eq!(text(&content), want, "content {content}");
        }
    }
}
