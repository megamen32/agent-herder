//! Pure projection of one common-shape owner question (see
//! `human_questions::common::project`) into a Declarative Web Push message.
//! No I/O: the sender only encrypts and posts what this returns.
use serde_json::{Value, json};

/// Whole plaintext message limit, below the 3 KB the owner allowed.
pub(super) const MAX_MESSAGE: usize = 3000;
const TITLE_CHARS: usize = 120;
const QUESTION_CHARS: usize = 300;
const ACTION_CHARS: usize = 40;
const MAX_ACTIONS: usize = 8;
const NEUTRAL: &str = "Агент ждёт вашего решения.";

pub(super) fn valid_question(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty())
}

/// Shorten to `limit` characters; control characters become spaces so the
/// JSON escape of a character never exceeds four bytes.
fn cut(value: &str, limit: usize) -> String {
    let clean: String = value
        .trim()
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if clean.chars().count() <= limit {
        return clean;
    }
    let mut out: String = clean.chars().take(limit.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// The one field a single notification button answers completely:
/// a writable, non-secret question with one single-choice field and no conditions.
fn one_tap(row: &Value) -> Option<(&str, Vec<&str>)> {
    if row["kind"] != "user" || row["read_only"] != false {
        return None;
    }
    let [field] = row["fields"].as_array()?.as_slice() else {
        return None;
    };
    if field["multi"] == true || field["when"].as_array().is_some_and(|w| !w.is_empty()) {
        return None;
    }
    let labels: Vec<&str> = field["options"]
        .as_array()?
        .iter()
        .map(|o| text(&o["label"]))
        .collect::<Option<_>>()?;
    let id = field["id"].as_str().filter(|s| !s.is_empty())?;
    (!labels.is_empty() && labels.len() <= MAX_ACTIONS).then_some((id, labels))
}

pub(super) fn push_message(row: &Value, details: bool) -> Option<(String, Value)> {
    let id = row["id"].as_str().filter(|id| valid_question(id))?.to_owned();
    let url = format!("/questions?question={id}");
    if !details || row["kind"] != "user" {
        let neutral = json!({"kind":"question","web_push":8030,"id":id,
            "notification":{"title":"Пастух","body":NEUTRAL,"navigate":url}});
        return Some((id, neutral));
    }
    let title = text(&row["title"]).map_or_else(|| "Пастух".to_owned(), |t| cut(t, TITLE_CHARS));
    let question = text(&row["fields"][0]["question"])
        .or_else(|| text(&row["question"]))
        .map_or_else(|| NEUTRAL.to_owned(), |q| cut(q, QUESTION_CHARS));
    // The declarative body never carries a raw timestamp; the service worker
    // formats `asked_at` as local time when it handles the push itself.
    let mut message = json!({"kind":"question","web_push":8030,"id":id,
        "notification":{"title":title,"body":question,"navigate":url}});
    if let Some(link) = herder::session_link::inventory_link(&row["session"]) {
        let native_id = row["session"]["nativeSessionId"].as_str().unwrap_or_default();
        message["notification"]["title"] = json!(if title == native_id || title == link.label {
            link.label.clone()
        } else {
            format!("{} · {title}", link.label)
        });
        message["notification"]["navigate"] = json!(link.url);
        message["notification"]["questionFallback"] = json!(url);
    }
    if let Some(at) = text(&row["asked_at"]).filter(|s| s.len() <= 64 && !s.chars().any(char::is_control)) {
        message["asked_at"] = json!(at);
    }
    if let Some((field, labels)) = one_tap(row) {
        let mut with = message.clone();
        with["notification"]["actions"] = labels
            .iter()
            .enumerate()
            // Without a service worker (declarative only) a button just opens Questions.
            .map(|(i, label)| json!({"action":i.to_string(),"title":cut(label,ACTION_CHARS),"navigate":"/questions"}))
            .collect();
        with["reply"] = json!({"field":field,"labels":labels});
        // Buttons are dropped first when the whole message would not fit.
        if with.to_string().len() <= MAX_MESSAGE {
            return Some((id, with));
        }
    }
    Some((id, message))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(options: Value) -> Value {
        json!({"id":"answer","question":"Ship the release?","options":options,"multi":false,"allow_free_text":true})
    }

    #[test]
    fn every_source_carries_title_question_and_fitting_buttons() {
        let two = json!([{"label":"Ship","description":"now"},{"label":"Wait"}]);
        let cases = [
            ("opencode:abc:form", json!([{"id":"q0","question":"Ship the release?","options":two,"multi":false,"allow_free_text":false,"required":true,"when":null}]), 2),
            ("goal:abc", json!([field(two.clone())]), 2),
            ("workflow:run:q", json!([field(two.clone())]), 2),
            ("claude:abc", json!([{"id":"one","question":"Ship the release?","options":two,"multi":false,"allow_free_text":false}]), 2),
            ("codex:abc", json!([field(json!([]))]), 0),
            ("claude:multi", json!([{"id":"m","question":"Ship the release?","options":two,"multi":true,"allow_free_text":false}]), 0),
            ("opencode:cond", json!([{"id":"q0","question":"Ship the release?","options":two,"multi":false,"allow_free_text":false,"when":[{"key":"x","op":"eq","value":"y"}]}]), 0),
            ("claude:two", json!([field(two.clone()),field(two.clone())]), 0),
        ];
        for (id, fields, buttons) in cases {
            let row = json!({"id":id,"kind":"user","read_only":false,"title":"Release review","fields":fields,"asked_at":"2026-12-29T07:01:00Z"});
            let (got, message) = push_message(&row, true).unwrap();
            assert_eq!(got, id);
            let notice = &message["notification"];
            assert_eq!(notice["title"], "Release review", "{id}");
            assert_eq!(notice["body"], "Ship the release?", "{id}");
            assert!(!notice["body"].as_str().unwrap().contains("2026"), "{id}: raw time in body");
            assert_eq!(message["asked_at"], "2026-12-29T07:01:00Z");
            let actions = notice["actions"].as_array().map_or(0, Vec::len);
            assert_eq!(actions, buttons, "{id}");
            if buttons > 0 {
                assert_eq!(notice["actions"][0]["title"], "Ship");
                assert_eq!(message["reply"]["labels"], json!(["Ship", "Wait"]));
                assert!(message["reply"]["field"].is_string());
            } else {
                assert!(message.get("reply").is_none(), "{id}");
            }
        }
    }

    #[test]
    fn secrets_read_only_and_hidden_details_stay_neutral_or_buttonless() {
        let row = json!({"id":"workflow:r:q","kind":"user","read_only":false,"title":"Release",
            "fields":[field(json!([{"label":"Ship"}]))]});
        let mut secret = row.clone();
        secret["kind"] = json!("secret");
        for (row, details) in [(&secret, true), (&row, false)] {
            let (_, message) = push_message(row, details).unwrap();
            assert_eq!(message["notification"]["title"], "Пастух");
            assert_eq!(message["notification"]["body"], NEUTRAL);
            assert!(message["notification"].get("actions").is_none());
            assert!(!message.to_string().contains("Ship"));
        }
        let mut read_only = row.clone();
        read_only["read_only"] = json!(true);
        assert!(push_message(&read_only, true).unwrap().1.get("reply").is_none());
        assert!(push_message(&json!({"id":"https://evil.example/","kind":"user"}), true).is_none());
    }

    #[test]
    fn very_long_texts_stay_under_three_kilobytes() {
        let long = "Длинный текст 🚀 \"\\ ".repeat(400);
        let options: Vec<_> = (0..8).map(|i| json!({"label":format!("{i} {long}")})).collect();
        let row = json!({"id":format!("opencode:{}","a".repeat(240)),"kind":"user","read_only":false,
            "title":long,"fields":[{"id":"q0","question":long,"options":options,"multi":false,"allow_free_text":false}],
            "asked_at":"2026-12-29T07:01:00Z"});
        let (_, message) = push_message(&row, true).unwrap();
        assert!(message.to_string().len() < 3072, "{}", message.to_string().len());
        assert_eq!(message["notification"]["title"].as_str().unwrap().chars().count(), TITLE_CHARS);
        assert_eq!(message["notification"]["body"].as_str().unwrap().chars().count(), QUESTION_CHARS);
        assert!(message.get("reply").is_none(), "buttons are dropped first");
        let short: Vec<_> = (0..8).map(|i| json!({"label":format!("Option {i}")})).collect();
        let mut fits = row.clone();
        fits["fields"][0]["options"] = json!(short);
        let (_, message) = push_message(&fits, true).unwrap();
        assert!(message.to_string().len() < 3072);
        assert_eq!(message["notification"]["actions"].as_array().unwrap().len(), 8);
    }
}
