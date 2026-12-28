//! What a read shows of a chat the page displays without a conversation of its own in the cache (its query ended in
//! error and the chat comes from the page's stream): the visible answer, and the accepted prompt with its id and text
//! when the DOM has them. Live (22.12, maha -13): the display used to drop the user row, so the autopilot never saw its
//! `/autopilot` command.
use super::{ORIGIN, native_id};
use serde_json::{Value, json};

/// Pure: the display-only read of a chat from what its page shows (`DOM`). The witness fields of a send (`clicked`,
/// `target`, `expected`, `locals`…) exist only in the document that clicked, and only a first send has a local route:
/// a page that was reloaded or opened later, or a chat that was not created by us, has none, and the strict check of
/// a first send made every such read `InvalidResponse` (live 22.12, maha -13: «read failed (Transport)» for the
/// autopilot). A display needs the page itself: the chat in its address, one accepted prompt followed by one reply
/// of the same chat, and nothing still streaming. A witness field that is there must not contradict the page.
pub(super) fn from_dom(r: &Value, s: &Value) -> Option<Value> {
    let route = s["href"].as_str()?.strip_prefix(&format!("{ORIGIN}/c/"))?;
    let (user, answer, body) = (s["user"].as_str()?, s["answer"].as_str()?, s["body"].as_str()?);
    let consistent = r["id"] == route
        && [route, user, answer].into_iter().all(native_id)
        && user != answer
        && !body.is_empty()
        && body.len() <= 512 * 1024
        && s["search"] == user
        && s["response"] == answer
        && s["following"] == true
        && s["busy"] == false
        && (s["renderedId"].is_null() || s["renderedId"] == user)
        && [("route", json!(route)), ("scope", r["scope"].clone())].iter().all(|(key, want)| s[*key].is_null() || s[*key] == *want)
        && s["outsideSend"] != true
        && s["interrupted"] != true;
    consistent.then(|| json!({"id": route, "omitted": true, "messages": rows(user, s["text"].as_str(), answer, body)}))
}

/// Pure: the rows of a display-only turn. `user` and `answer` are the checked native ids of the accepted prompt
/// and of the reply, `body` the reply's text, `text` the prompt's text read from the DOM (absent or empty when the
/// page has no readable prompt: then only the answer is shown, as before). `from_dom` admits a reply only when the
/// page shows it finished, so the reply row carries that status: the autopilot takes only a finished turn as an answer.
pub(super) fn rows(user: &str, text: Option<&str>, answer: &str, body: &str) -> Value {
    let reply = json!({"id": answer, "role": "assistant", "text": body, "completionStatus": "finished_successfully", "endTurn": true});
    match text.filter(|text| !text.trim().is_empty()) {
        Some(text) => json!([{"id": user, "role": "user", "text": text}, reply]),
        None => json!([reply]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::chatgpt::{NormalizedMessage, Role};

    fn live_page() -> (Value, Value) {
        // A page reloaded after the send: no witness at all, no local route.
        (
            json!({"op":"read","id":"6b2a522f-1cd8-83eb-bc00-7d01e3ee35f9","scope":"a","displayOnly":true,"gateDenied":true}),
            json!({"href":"https://chatgpt.com/c/6b2a522f-1cd8-83eb-bc00-7d01e3ee35f9","user":"4a10870f-622b-448c-973e-3030aec12198",
                "search":"4a10870f-622b-448c-973e-3030aec12198","text":"/autopilot\nзадача","answer":"eb68bf91-2c5a-4c06-b3d4-aaaaaaaaaaaa",
                "response":"eb68bf91-2c5a-4c06-b3d4-aaaaaaaaaaaa","body":"Красный, синий, зелёный.","following":true,"busy":false}),
        )
    }

    #[test]
    fn a_reloaded_page_of_an_existing_chat_is_displayed_with_its_prompt() {
        let (r, s) = live_page();
        let shown = from_dom(&r, &s).unwrap();
        assert_eq!(shown["omitted"], true);
        assert_eq!(shown["messages"].as_array().unwrap().len(), 2);
        assert_eq!(shown["messages"][0]["role"], "user");
        assert_eq!(shown["messages"][0]["text"], "/autopilot\nзадача");
        assert_eq!(shown["messages"][1]["text"], "Красный, синий, зелёный.");
    }

    #[test]
    fn table_a_page_that_is_not_the_chat_asked_for_or_not_finished_is_not_displayed() {
        let (r, s) = live_page();
        for delta in [
            json!({"href":"https://chatgpt.com/c/6b2a350f-de68-83ed-8239-5e63c71c8c6d"}),
            json!({"href":"https://evil.example/c/6b2a522f-1cd8-83eb-bc00-7d01e3ee35f9"}),
            json!({"busy":true}),
            json!({"following":false}),
            json!({"response":"other-reply"}),
            json!({"search":"other-prompt"}),
            json!({"renderedId":"other"}),
            json!({"route":"other-chat"}),
            json!({"scope":"b"}),
            json!({"outsideSend":true}),
            json!({"body":""}),
            json!({"answer":"4a10870f-622b-448c-973e-3030aec12198","response":"4a10870f-622b-448c-973e-3030aec12198"}),
        ] {
            let mut changed = s.clone();
            changed.as_object_mut().unwrap().extend(delta.as_object().unwrap().clone());
            assert!(from_dom(&r, &changed).is_none(), "{delta}");
        }
        let mut other = r.clone();
        other["id"] = json!("6b2a350f-de68-83ed-8239-5e63c71c8c6d");
        assert!(from_dom(&other, &s).is_none());
    }

    #[test]
    fn a_displayed_reply_is_a_finished_turn_for_the_autopilot() {
        // The autopilot takes a start's answer only from a finished assistant turn (`endTurn` and
        // `finished_successfully`, as `autopilot::previous_answer` checks). The page proves the reply is
        // finished (not busy, still followed, not interrupted), so the display rows must carry that status.
        // Without it a `/autopilot` start waits for an answer forever and never runs.
        let (r, s) = live_page();
        let shown = from_dom(&r, &s).unwrap();
        let messages: Vec<NormalizedMessage> = serde_json::from_value(shown["messages"].clone()).unwrap();
        let reply = messages.last().unwrap();
        assert_eq!(reply.role, Role::Assistant);
        assert_eq!(reply.end_turn, Some(true));
        assert_eq!(reply.completion_status.as_deref(), Some("finished_successfully"));
    }

    #[test]
    fn table_the_prompt_is_shown_when_the_dom_has_its_text() {
        let both = json!([{"id":"prompt","role":"user","text":"hello"},{"id":"reply","role":"assistant","text":"world","completionStatus":"finished_successfully","endTurn":true}]);
        let answer = json!([{"id":"reply","role":"assistant","text":"world","completionStatus":"finished_successfully","endTurn":true}]);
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
