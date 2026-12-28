//! The receipt of a send into an existing chat, read from what the tab shows. The page's own receipt reads the
//! conversation's cached data, which stays stale until the page refetches, so a send that went through was
//! "unknown" for the whole 150 s wait. The accepted prompt the page draws right after the click is the same fact:
//! its id is the user message's id.
use super::*;

/// The page-side operation: the accepted prompts of the chat in the order drawn, where the tab is, and the prompts it drew at
/// our click (`null` when this document has no record of it).
const SNAPSHOT: &str = r#"(request,{surface}) => JSON.stringify({href: location.href,
  drawn: (accepted => accepted ? [...accepted] : null)(globalThis[Symbol.for('agent-herder.chatgpt.submission')]?.accepted),
  prompts: [...document.querySelectorAll('main [data-accepted-prompt-id]')].map(node => ({
    id: node.getAttribute('data-accepted-prompt-id'),
    text: (node.querySelector('[data-user-message-bubble] [data-thread-reading-passage]') ??
      node.querySelector('[data-user-message-bubble]'))?.innerText ?? null}))})"#;

/// Pure: the id of the newest prompt the tab draws when it is new (not among `before`), has exactly our text and sits in
/// this chat's tab. `before` is only the page's recent turns, so older prompts missing from it must not count.
pub(super) fn confirmed(snapshot: &Value, route: &str, before: &[String], text: &str) -> Option<String> {
    if snapshot["href"] != format!("{ORIGIN}/c/{route}") || text.trim().is_empty() {
        return None;
    }
    let prompt = snapshot["prompts"].as_array()?.last()?;
    let id = prompt["id"].as_str().filter(|id| native_id(id) && !before.iter().any(|old| old == id))?;
    shows(prompt["text"].as_str()?, text).then(|| id.to_owned())
}

/// Pure: the id of the one prompt the tab draws after the last prompt it drew at our click (`drawn`, noted by the composer in
/// the page), whatever its text. The page draws a prompt as markup and may lose words of it (live 25.12: a prompt in a known
/// chat read `text_differs` for 45 and 113 seconds, and the profile's one runner was held all that time). `None` when none of
/// those prompts is drawn (nothing says where the new ones begin) or when more than one follows: then the text decides
/// again. `before` alone would not do: it comes from the page's data, which may lag behind the drawn chat, and an earlier
/// prompt missing from it would pass for ours.
pub(super) fn only_new(snapshot: &Value, route: &str, before: &[String]) -> Option<String> {
    if snapshot["href"] != format!("{ORIGIN}/c/{route}") {
        return None;
    }
    let drawn = snapshot["drawn"].as_array()?;
    let prompts = snapshot["prompts"].as_array()?;
    let known = prompts.iter().rposition(|prompt| prompt["id"].is_string() && drawn.contains(&prompt["id"]))?;
    let [prompt] = &prompts[known + 1..] else { return None };
    prompt["text"].as_str().filter(|text| !text.trim().is_empty())?;
    prompt["id"].as_str().filter(|id| native_id(id) && !before.iter().any(|old| old == id)).map(str::to_owned)
}

/// Pure: the chat a receipt read names as ours without its message: `(chat, is it new)`. A new chat counts only when the page
/// script bound it to our click (the read's own `id`).
fn place<'a>(read: Option<&'a Value>, route: Option<&'a str>) -> Option<(&'a str, bool)> {
    route.map(|known| (known, false)).or_else(|| read?["id"].as_str().map(|new| (new, true)))
}

/// Pure: the id of the prompt that opened a new chat: the only one the tab draws there. The chat comes from our click, so
/// the prompt is ours whatever the page made of its text (it draws code blocks with labels, and loses words like `<id>`).
pub(super) fn opening(snapshot: &Value, route: &str) -> Option<String> {
    if snapshot["href"] != format!("{ORIGIN}/c/{route}") {
        return None;
    }
    let [prompt] = snapshot["prompts"].as_array()?.as_slice() else { return None };
    prompt["id"].as_str().filter(|id| native_id(id)).map(str::to_owned)
}

/// The longest label of a button under a folded prompt ("Показать ещё", "Show more") that is not taken for text.
const LABEL_CHARS: usize = 40;

/// Pure: the bubble shows exactly our text. The site folds a long prompt under a button, and the button's label is
/// then the last, short line of the bubble (live 23.12: the receipt of every long question was missed because of it).
fn shows(bubble: &str, text: &str) -> bool {
    let (bubble, text) = (bubble.trim(), text.trim());
    bubble.strip_prefix(text).is_some_and(|rest| {
        rest.is_empty() || rest.starts_with('\n') && !rest.trim().contains('\n') && rest.trim().chars().count() <= LABEL_CHARS
    }) || super::super::super::network_events::same_text(bubble, text) // the editor may have rewritten the markup of what we typed
}

/// The page's receipt read, or, for an existing chat whose page read has no message yet (a failed read, or cached data
/// that lags behind the send), the receipt the tab itself shows. Never worse than the page's answer.
pub(in crate::adapters::chatgpt) async fn upgrade(
    reader: &mut ChatGptReader, read: Option<Value>, route: Option<&str>, before: &[String], text: &str,
) -> Option<Value> {
    if read.as_ref().is_some_and(|value| !value["messageId"].is_null()) {
        return read;
    }
    // Before the new chat of a first send has its address there is nothing to look for (and nothing to say every few seconds).
    let Some((route, new)) = place(read.as_ref(), route).map(|(route, new)| (route.to_owned(), new)) else { return read };
    let route = route.as_str();
    let request = json!({"scope": reader.account_scope, "gateDenied": true, "cachePolicy": super::super::super::passive::watchdog_cache_policy()});
    let expression = format!("/* herder.chatgpt.rendered */\n({NATIVE})({SNAPSHOT},{request})");
    let shown = async {
        let mut result = reader.cdp.evaluate(&expression).await.map_err(|_| "evaluate")?;
        validate(&result, &reader.account_scope).map_err(|_| "validate")?;
        let value = result.get_mut("value").map(Value::take).ok_or("no_value")?;
        let snapshot: Value = serde_json::from_str(value.as_str().ok_or("not_string")?).map_err(|_| "parse")?;
        if new {
            let id = opening(&snapshot, route).ok_or_else(|| unmatched(&snapshot, route, before, text))?;
            crate::adapters::chatgpt::diag_emit("chatgpt receipt accepted from the only prompt the new chat draws");
            return Ok(id);
        }
        confirmed(&snapshot, route, before, text).or_else(|| {
            let id = only_new(&snapshot, route, before)?;
            crate::adapters::chatgpt::diag_emit("chatgpt receipt accepted from the only new prompt the tab draws: its text is not the text sent");
            Some(id)
        }).ok_or_else(|| unmatched(&snapshot, route, before, text))
    }
    .await;
    match shown {
        Ok(message) => Some(json!({"id": route, "messageId": message})),
        Err(reason) => {
            crate::adapters::chatgpt::diag_emit(&format!("chatgpt native op=receipt-dom reason={reason}"));
            read
        }
    }
}

/// Pure: why the tab's prompts are not our receipt (counts and flags only, never page text).
pub(super) fn unmatched(snapshot: &Value, route: &str, before: &[String], text: &str) -> &'static str {
    let prompts = snapshot["prompts"].as_array().map(Vec::as_slice).unwrap_or_default();
    if snapshot["href"] != format!("{ORIGIN}/c/{route}") {
        "other_page"
    } else if prompts.is_empty() {
        "no_prompts"
    } else if prompts.iter().all(|p| p["id"].as_str().is_some_and(|id| before.iter().any(|old| old == id))) {
        "all_prompts_before"
    } else if !prompts.iter().any(|p| p["text"].as_str().is_some_and(|t| shows(t, text))) {
        "text_differs"
    } else {
        "not_the_newest"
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

    #[test]
    fn table_a_folded_prompt_shows_our_text_and_the_label_of_its_button() {
        for (bubble, expected) in [
            ("длинный вопрос\nстрока", true),
            ("длинный вопрос\nстрока\nПоказать ещё", true),
            ("длинный вопрос\nстрока\n\nShow more\n", true),
            ("длинный вопрос\nстрока и ещё слова", false),
            ("длинный вопрос\nстрока\nдругое\nсообщение", false),
            ("длинный вопрос\nстрока\nдописанная человеком строка, которая слишком длинна для кнопки", false),
            ("длинный вопрос", false),
        ] {
            assert_eq!(shows(bubble, "длинный вопрос\nстрока"), expected, "{bubble}");
        }
    }

    #[test]
    fn table_the_chat_a_receipt_read_names() {
        let read = json!({"id": "new", "messageId": null});
        for (read, route, expected) in [
            (Some(&read), Some("known"), Some(("known", false))),
            (None, Some("known"), Some(("known", false))),
            (Some(&read), None, Some(("new", true))),
            (Some(&json!({"id": null, "messageId": null})), None, None),
            (None, None, None),
        ] {
            assert_eq!(place(read, route), expected, "{read:?} {route:?}");
        }
    }

    #[test]
    fn table_the_only_prompt_of_a_new_chat_opened_it() {
        // Live 26.12: the tab of chat 6b2ffeff drew this prompt for the whole first turn.
        let id = "0e0ab135-9ca0-40c8-bd96-c20c0c68f0e0";
        let here = format!("{ORIGIN}/c/{ROUTE}");
        for (href, prompts, expected) in [
            (here.as_str(), json!([{"id": id, "text": "drawn otherwise"}]), Some(id)),
            (here.as_str(), json!([{"id": id, "text": null}]), Some(id)),
            (here.as_str(), json!([]), None),
            (here.as_str(), json!([{"id": id, "text": "a"}, {"id": "other", "text": "b"}]), None),
            (here.as_str(), json!([{"id": "", "text": "a"}]), None),
            ("https://chatgpt.com/", json!([{"id": id, "text": "a"}]), None),
        ] {
            assert_eq!(opening(&json!({"href": href, "prompts": prompts}), ROUTE).as_deref(), expected, "{href} {prompts}");
        }
    }

    #[test]
    fn table_the_reason_a_prompt_is_not_a_receipt() {
        let href = format!("https://chatgpt.com/c/{ROUTE}");
        let before = vec!["old".to_string()];
        for (snapshot, reason) in [
            (json!({"href":"https://chatgpt.com/","prompts":[]}), "other_page"),
            (json!({"href":href,"prompts":[]}), "no_prompts"),
            (json!({"href":href,"prompts":[{"id":"old","text":"x"}]}), "all_prompts_before"),
            (json!({"href":href,"prompts":[{"id":"new","text":"y"}]}), "text_differs"),
            (json!({"href":href,"prompts":[{"id":"new","text":"x"},{"id":"new2","text":"z"}]}), "not_the_newest"),
        ] {
            assert_eq!(unmatched(&snapshot, ROUTE, &before, "x"), reason);
        }
    }

    #[test]
    fn table_the_one_prompt_drawn_after_our_click_is_ours_whatever_its_text() {
        let href = format!("https://chatgpt.com/c/{ROUTE}");
        // The page's data end at `old-1`: `old-2` was sent before our click too.
        let before = vec!["old-1".to_string()];
        let drawn = json!(["old-1", "old-2"]);
        let row = |id: &str, text: Value| json!({"id": id, "text": text});
        let (old_1, old_2) = (row("old-1", json!("a")), row("old-2", json!("b")));
        for (name, snapshot, expected) in [
            ("one after the click", json!({"href":href,"drawn":drawn,"prompts":[row("older-0", json!("x")), old_1, old_2, row("new-3", json!("other"))]}), Some("new-3")),
            ("an earlier prompt the page's data lack is not ours", json!({"href":href,"drawn":drawn,"prompts":[old_1, old_2]}), None),
            ("two new: the text decides", json!({"href":href,"drawn":drawn,"prompts":[old_2, row("new-3", json!("c")), row("new-4", json!("d"))]}), None),
            ("no prompt of the click is drawn", json!({"href":href,"drawn":drawn,"prompts":[row("new-3", json!("c"))]}), None),
            ("the tab drew nothing at the click", json!({"href":href,"drawn":[],"prompts":[row("new-3", json!("c"))]}), None),
            ("the page was loaded again since the click", json!({"href":href,"drawn":null,"prompts":[old_2, row("new-3", json!("c"))]}), None),
            ("no text yet", json!({"href":href,"drawn":drawn,"prompts":[old_2, row("new-3", Value::Null)]}), None),
            ("another chat", json!({"href":"https://chatgpt.com/c/other","drawn":drawn,"prompts":[old_2, row("new-3", json!("c"))]}), None),
            ("bad id", json!({"href":href,"drawn":drawn,"prompts":[old_2, row("new 3", json!("c"))]}), None),
        ] {
            assert_eq!(only_new(&snapshot, ROUTE, &before), expected.map(str::to_owned), "{name}");
        }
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
            ("older prompts missing from `before` do not hide the newest", json!({"href":href,"prompts":[{"id":"older-0","text":"x"},{"id":"old-1","text":"a"},{"id":"new-3","text":"привет"}]}), Some("new-3")),
            ("the newest prompt is another one", json!({"href":href,"prompts":[{"id":"new-3","text":"привет"},{"id":"new-4","text":"чужое"}]}), None),
            ("the newest prompt is already known", json!({"href":href,"prompts":[{"id":"new-3","text":"привет"},{"id":"old-2","text":"привет"}]}), None),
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
