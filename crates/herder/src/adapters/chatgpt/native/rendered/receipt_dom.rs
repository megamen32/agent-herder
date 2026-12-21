//! The receipt of a send into an existing chat, read from what the tab shows. The page's own receipt reads the
//! conversation's cached data, which stays stale until the page refetches, so a send that went through was
//! "unknown" for the whole 150 s wait. The accepted prompt the page draws right after the click is the same fact:
//! its id is the user message's id.
use super::*;

/// The page-side operation: the accepted prompts of the chat in the order drawn, and where the tab is.
const SNAPSHOT: &str = r#"(request,{surface}) => JSON.stringify({href: location.href,
  prompts: [...document.querySelectorAll('main [data-accepted-prompt-id]')].map(node => ({
    id: node.getAttribute('data-accepted-prompt-id'),
    text: (node.querySelector('[data-user-message-bubble] [data-thread-reading-passage]') ??
      node.querySelector('[data-user-message-bubble]'))?.innerText ?? null}))})"#;

/// Pure: the id of the one prompt that is new (not among `before`), has exactly our text and sits in this chat's tab.
pub(super) fn confirmed(snapshot: &Value, route: &str, before: &[String], text: &str) -> Option<String> {
    if snapshot["href"] != format!("{ORIGIN}/c/{route}") || text.trim().is_empty() {
        return None;
    }
    let mut fresh = snapshot["prompts"].as_array()?.iter().filter(|p| {
        p["id"].as_str().is_some_and(|id| native_id(id) && !before.iter().any(|old| old == id))
    });
    let prompt = fresh.next()?;
    if fresh.next().is_some() || prompt["text"].as_str()?.trim() != text.trim() {
        return None;
    }
    prompt["id"].as_str().map(str::to_owned)
}

/// The page's receipt read, or, for an existing chat whose page read has no message yet (a failed read, or cached data
/// that lags behind the send), the receipt the tab itself shows. Never worse than the page's answer.
pub(in crate::adapters::chatgpt) async fn upgrade(
    reader: &mut ChatGptReader, read: Option<Value>, route: Option<&str>, before: &[String], text: &str,
) -> Option<Value> {
    let Some(route) = route else { return read };
    if read.as_ref().is_some_and(|value| !value["messageId"].is_null()) {
        return read;
    }
    let request = json!({"scope": reader.account_scope, "gateDenied": true, "cachePolicy": super::super::super::passive::watchdog_cache_policy()});
    let expression = format!("/* herder.chatgpt.rendered */\n({NATIVE})({SNAPSHOT},{request})");
    let shown = async {
        let mut result = reader.cdp.evaluate(&expression).await.ok()?;
        validate(&result, &reader.account_scope).ok()?;
        let snapshot: Value = serde_json::from_str(result.get_mut("value")?.take().as_str()?).ok()?;
        confirmed(&snapshot, route, before, text)
    }
    .await;
    match shown {
        Some(message) => Some(json!({"id": route, "messageId": message})),
        None => read,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prompt_text_falls_back_to_the_bubble_when_the_page_has_no_reading_passage() {
        // Live (22.12): the user bubble has no `data-thread-reading-passage`, its text is the bubble's own.
        assert!(SNAPSHOT.contains("querySelector('[data-user-message-bubble]'))?.innerText"));
    }

    const ROUTE: &str = "6b27aa31-f990-83ed-a017-3b52bf8f7535";

    #[test]
    fn table_only_one_new_prompt_with_our_text_in_this_chat_is_a_receipt() {
        let href = format!("https://chatgpt.com/c/{ROUTE}");
        let old = vec!["old-1".to_string(), "old-2".to_string()];
        for (name, snapshot, expected) in [
            ("new prompt", json!({"href":href,"prompts":[{"id":"old-1","text":"a"},{"id":"old-2","text":"b"},{"id":"new-3","text":"привет\n"}]}), Some("new-3")),
            ("not drawn yet", json!({"href":href,"prompts":[{"id":"old-1","text":"a"},{"id":"old-2","text":"b"}]}), None),
            ("other text", json!({"href":href,"prompts":[{"id":"new-3","text":"чужое"}]}), None),
            ("two new prompts", json!({"href":href,"prompts":[{"id":"new-3","text":"привет"},{"id":"new-4","text":"привет"}]}), None),
            ("another chat", json!({"href":"https://chatgpt.com/c/other","prompts":[{"id":"new-3","text":"привет"}]}), None),
            ("a home page", json!({"href":"https://chatgpt.com/","prompts":[{"id":"new-3","text":"привет"}]}), None),
            ("bad id", json!({"href":href,"prompts":[{"id":"new 3","text":"привет"}]}), None),
            ("no text on the node", json!({"href":href,"prompts":[{"id":"new-3","text":null}]}), None),
            ("no prompts", json!({"href":href}), None),
        ] {
            assert_eq!(confirmed(&snapshot, ROUTE, &old, "привет"), expected.map(str::to_owned), "{name}");
        }
        assert_eq!(confirmed(&json!({"href":href,"prompts":[{"id":"new-3","text":""}]}), ROUTE, &old, ""), None, "empty text proves nothing");
    }
}
