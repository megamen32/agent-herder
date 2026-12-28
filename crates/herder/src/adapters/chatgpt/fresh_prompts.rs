//! The prompts of a chat that the page's own stream named since our click (the receipt of a send comes from them).
use super::answer_events::chat_of;
use serde_json::Value;
use std::collections::BTreeMap;

/// Pure: the one prompt of the chat that the stream named since our click, whatever its text (the editor of the site may have
/// rewritten what we typed beyond what `same_text` knows); `None` when there is none or more than one (a prompt of another
/// hand in the same moment makes the text the proof again).
pub fn only_fresh_prompt(items: &[Value], chat: &str, clicked_ms: u64) -> Option<String> {
    let mut fresh = fresh_prompts(items, chat, clicked_ms);
    (fresh.len() == 1).then(|| fresh.remove(0).0)
}

/// Pure: the whole prompts (every part seen) of the chat that the stream named since the click, oldest first: id and text.
pub(super) fn fresh_prompts(items: &[Value], chat: &str, clicked_ms: u64) -> Vec<(String, String)> {
    struct Group {
        at: u64,
        parts: usize,
        chunks: BTreeMap<usize, String>,
    }
    let mut groups: Vec<(String, Group)> = Vec::new();
    // A prompt of a request that failed is no proof of delivery: the site may never have got it.
    for event in items.iter().filter(|event| event["name"] == "prompt" && chat_of(event) == Some(chat) && event["data"]["unconfirmed"] != true) {
        let data = &event["data"];
        let (Some(id), Some(part), Some(parts), Some(piece)) =
            (data["messageId"].as_str(), data["part"].as_u64(), data["parts"].as_u64(), data["text"].as_str())
        else {
            continue;
        };
        if part == 0 || parts == 0 || part > parts {
            continue;
        }
        let at = event["ts"].as_u64().unwrap_or(0);
        if part == 1 {
            groups.retain(|(known, _)| known != id);
            groups.push((id.to_owned(), Group { at, parts: parts as usize, chunks: BTreeMap::new() }));
        }
        if let Some((_, group)) = groups.iter_mut().find(|(known, _)| known == id) {
            group.chunks.insert(part as usize, piece.to_owned());
        }
    }
    groups
        .into_iter()
        .filter(|(_, group)| group.at.saturating_add(super::network_events::SLACK_MS) >= clicked_ms)
        .filter(|(_, group)| (1..=group.parts).all(|part| group.chunks.contains_key(&part)))
        .map(|(id, group)| (id, (1..=group.parts).filter_map(|part| group.chunks.get(&part)).cloned().collect::<String>()))
        .collect()
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::chatgpt::answer_events::accepted_prompt;
    use serde_json::json;

    #[test]
    fn the_only_prompt_since_the_click_is_ours_whatever_its_text_and_two_are_not_decided_by_position() {
        let prompt = |id: &str, ts: u64, text: &str| json!({"name": "prompt", "ts": ts, "data": {"conversationId": "c", "messageId": id, "part": 1, "parts": 1, "text": text}});
        let one = [prompt("m1", 1_000, "something the editor rewrote")];
        assert_eq!(only_fresh_prompt(&one, "c", 900), Some("m1".into()));
        assert_eq!(accepted_prompt(&one, "c", "what we sent", 900), None, "the text decides in `accepted_prompt`");
        let two = [prompt("m1", 1_000, "a"), prompt("m2", 1_100, "b")];
        assert_eq!(only_fresh_prompt(&two, "c", 900), None);
        assert_eq!(only_fresh_prompt(&one, "c", 20_000), None, "older than the click");
    }
}
