use super::BrowserFile;
use crate::adapters::chatgpt::Role as ChatGptRole;
use serde_json::{Value, json};

/// Pure: the rows of a ChatGPT read as the messages answer presents them (the last `limit`, each with its evidence).
pub(super) fn chatgpt_values(rows: Vec<crate::adapters::chatgpt::NormalizedMessage>, session: &str, limit: usize) -> Vec<Value> {
    let skip = rows.len().saturating_sub(limit);
    rows.into_iter()
        .skip(skip)
        .map(|m| {
            let role = match m.role {
                ChatGptRole::User => "user",
                ChatGptRole::Assistant => "assistant",
            };
            let evidence = json!({"phase":m.phase,"completionStatus":m.completion_status,"endTurn":m.end_turn});
            let question = m.question.clone();
            let mut row = message(session, m.id, role, m.text, m.model, m.attachments);
            // A Dot's own question picker: the owner inbox shows the open one, the Telegram mirror skips it.
            if let Some(question) = question { row["question"] = json!(question); }
            // The AHAP presentation boundary strips this field or
            // moves it to the explicitly requested internal sidecar.
            row["_herder_index"] = evidence;
            if let Some(t) = m.create_time.and_then(|s| chrono::DateTime::from_timestamp_millis((s * 1000.0) as i64)) {
                row["timestamp"] = json!(t.to_rfc3339());
            }
            row
        })
        .collect()
}

pub(super) fn message(
    session: &str,
    id: String,
    role: &str,
    text: String,
    model: Option<String>,
    files: Vec<BrowserFile>,
) -> Value {
    let parts: Vec<_> = (!text.is_empty())
        .then(|| json!({"type":"text","text":text}))
        .into_iter()
        .chain(files.into_iter().map(|file| {
            json!({
            "type": if file.image || file.mime_type.starts_with("image/") { "image" } else { "file" },
                "attachment_id":file.id,"name":file.name,"mime_type":file.mime_type
            })
        }))
        .collect();
    let mut row = json!({"id":id,"nativeMessageId":id,"role":role,"sessionId":session,
        "text":text,"parts":parts});
    if let Some(model) = model {
        row["model"] = Value::String(model);
    }
    row
}

#[test]
fn last_chatgpt_row_preserves_message_and_evidence() {
    let row = crate::adapters::chatgpt::NormalizedMessage { question: None,
        id: "last".into(), role: crate::adapters::chatgpt::Role::Assistant,
        text: "ok".into(), model: Some("model".into()), create_time: Some(1.125),
        phase: Some("final".into()), completion_status: Some("done".into()),
        end_turn: Some(true), tools: None, effort: None,
        attachments: vec![super::BrowserFile {
            id: "a".into(), name: "a.png".into(), mime_type: "image/png".into(), image: false,
        }],
    };
    assert!(chatgpt_values(vec![row.clone()], "s", 0).is_empty());
    let mut first = row.clone();
    first.id = "first".into();
    assert_eq!(chatgpt_values(vec![first, row], "s", 1), vec![json!({
        "id":"last","nativeMessageId":"last","sessionId":"s","role":"assistant",
        "text":"ok","model":"model","timestamp":"1970-01-01T00:00:01.125+00:00",
        "_herder_index":{"phase":"final","completionStatus":"done","endTurn":true},
        "parts":[{"type":"text","text":"ok"},
                 {"type":"image","attachment_id":"a","name":"a.png","mime_type":"image/png"}]
    })]);
}
