//! The open question pickers of ChatGPT Dots. They come from the room reads herder already makes (the Telegram
//! mirror's look at each Dot): never an own request to ChatGPT. Read-only until pressing an option on the Dot's
//! page is proven by a readback; the card links to the Dot instead.
use herder::adapters::chatgpt::dots;
use sha2::{Digest, Sha256};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

fn digest(value: Value) -> String {
    Sha256::digest(value.to_string()).iter().map(|b| format!("{b:02x}")).collect()
}

/// The owner-inbox cards of the open pickers in one transcript page (`session_messages` → `page`).
pub fn cards(session_ref: &str, page: &Value) -> Vec<Value> {
    page["messages"].as_array().into_iter().flatten().filter_map(|row| {
        let question = &row["question"];
        if row["role"] != "assistant" || question["open"] != true { return None; }
        let id = row["id"].as_str().filter(|id| !id.is_empty())?;
        let native = row["sessionId"].as_str()?;
        let tbo = dots::tbo_id(native.rsplit(':').next()?)?;
        let text = question["question"].as_str().filter(|q| !q.trim().is_empty())?;
        let options: Vec<Value> = question["options"].as_array()?.iter()
            .map(|o| o.as_str().map(|label| json!({"label": label}))).collect::<Option<_>>()?;
        Some(json!({
            "id": format!("dot:{}", digest(json!([session_ref, id]))), "kind": "user", "source": "chatgpt_dot",
            "status": "pending", "read_only": true, "title": "Dot", "question": text, "url": format!("https://chatgpt.com/dots/{tbo}"),
            "fields": [{"id": "answer", "question": text, "options": options, "multi": false, "allow_free_text": true}],
        }))
    }).collect()
}

fn seen() -> &'static Mutex<BTreeMap<String, Vec<Value>>> {
    static SEEN: OnceLock<Mutex<BTreeMap<String, Vec<Value>>>> = OnceLock::new();
    SEEN.get_or_init(Default::default)
}

/// What the newest read of a Dot shows replaces what an older one showed: an answered picker disappears.
pub fn record(session_ref: &str, page: &Value) {
    let found = cards(session_ref, page);
    let closed: Vec<String> = page["messages"].as_array().into_iter().flatten().filter_map(|row| {
        let id = row["id"].as_str()?;
        let closed = row["question"]["open"] == false
            || row["ask_question_response"]["message_id"].is_string();
        closed.then(|| id.to_owned())
    }).collect();
    let mut seen = seen().lock().unwrap_or_else(|e| e.into_inner());
    let mut merged = seen.remove(session_ref).unwrap_or_default();
    merged.retain(|card| {
        let Some(id) = card["id"].as_str().and_then(|id| id.strip_prefix("dot:")) else { return true; };
        !closed.iter().any(|message| digest(json!([session_ref, message])) == id)
    });
    for card in found {
        let id = card["id"].clone();
        if !merged.iter().any(|old| old["id"] == id) { merged.push(card); }
    }
    if !merged.is_empty() { seen.insert(session_ref.to_owned(), merged); }
}

pub fn open() -> Vec<Value> {
    seen().lock().unwrap_or_else(|e| e.into_inner()).values().flatten().cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    const NATIVE: &str = "chatgpt::dot_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef_fedcba9876543210fedcba9876543210";

    fn row(id: &str, role: &str, question: Value) -> Value {
        json!({"id": id, "role": role, "sessionId": NATIVE, "text": "x", "question": question})
    }

    #[test]
    fn only_open_pickers_of_the_dot_become_read_only_cards() {
        let open = json!({"question": "Which?", "options": ["A", "B"], "open": true});
        let page = json!({"messages": [
            row("m1", "assistant", open.clone()),
            row("m2", "assistant", json!({"question": "Done?", "options": ["A"], "open": false, "chosen": 0})),
            row("m3", "user", open.clone()),
            row("m4", "assistant", Value::Null),
            {"id": "m5", "role": "assistant", "sessionId": "chatgpt::abc", "question": open},
        ]});
        let got = cards("s1", &page);
        assert_eq!(got.len(), 1, "{got:?}");
        let card = &got[0];
        assert_eq!(card["read_only"], true);
        assert_eq!(card["url"], "https://chatgpt.com/dots/0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef~fedcba9876543210fedcba9876543210");
        assert_eq!(card["fields"][0]["question"], "Which?");
        assert_eq!(card["fields"][0]["options"], json!([{"label": "A"}, {"label": "B"}]));
        assert_ne!(cards("s2", &page)[0]["id"], card["id"], "one id per session and message");
    }

    #[test]
    fn a_partial_newer_read_keeps_a_picker_outside_that_page() {
        let session = "dot-partial-test";
        let open = json!({"question": "Which?", "options": ["A", "B"], "open": true});
        record(session, &json!({"messages": [row("m-old", "assistant", open)]}));
        record(session, &json!({"messages": [row("m-new", "assistant", Value::Null)]}));
        assert_eq!(open_of(session).len(), 1);
    }

    #[test]
    fn a_newer_read_replaces_the_older_one() {
        let session = "dot-record-test";
        let open = json!({"question": "Which?", "options": ["A", "B"], "open": true});
        record(session, &json!({"messages": [row("m1", "assistant", open)]}));
        assert_eq!(open_of(session).len(), 1);
        record(session, &json!({"messages": [row("m1", "assistant", json!({"question": "Which?", "options": ["A", "B"], "open": false}))]}));
        assert!(open_of(session).is_empty());
    }

    fn open_of(session: &str) -> Vec<Value> {
        let id = digest(json!([session, "m1"]));
        open().into_iter().filter(|c| c["id"] == format!("dot:{id}")).collect()
    }
}
