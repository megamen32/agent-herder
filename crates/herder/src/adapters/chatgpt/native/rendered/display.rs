//! What a read shows of a chat the page displays without a conversation of its own in the cache (its query ended in
//! error and the chat comes from the page's stream): the visible answer, and the accepted prompt with its id and text
//! when the DOM has them. Live (22.12, maha -13): the display used to drop the user row, so the autopilot never saw its
//! `/autopilot` command.
use serde_json::{Value, json};

/// Pure: the rows of a display-only turn. `user` and `answer` are the checked native ids of the accepted prompt
/// and of the reply, `body` the reply's text, `text` the prompt's text read from the DOM (absent or empty when the
/// page has no readable prompt: then only the answer is shown, as before).
pub(super) fn rows(user: &str, text: Option<&str>, answer: &str, body: &str) -> Value {
    let reply = json!({"id": answer, "role": "assistant", "text": body});
    match text.filter(|text| !text.trim().is_empty()) {
        Some(text) => json!([{"id": user, "role": "user", "text": text}, reply]),
        None => json!([reply]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_the_prompt_is_shown_when_the_dom_has_its_text() {
        let both = json!([{"id":"prompt","role":"user","text":"hello"},{"id":"reply","role":"assistant","text":"world"}]);
        let answer = json!([{"id":"reply","role":"assistant","text":"world"}]);
        for (text, expected) in [
            (Some("hello"), &both),
            (Some(""), &answer),
            (Some("  \n"), &answer),
            (None, &answer),
        ] {
            assert_eq!(rows("prompt", text, "reply", "world"), *expected, "{text:?}");
        }
    }
}
