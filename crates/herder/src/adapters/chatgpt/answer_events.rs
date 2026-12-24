//! The text of an answer as the page's own stream carried it (`answer` events of `assets/chatgpt-network.js`, built from
//! the stream's delta patches), laid over the rows of a read. A tab that streamed the turn keeps a cache without the end
//! of the answer (`end_turn`, `finished_successfully`); the stream has it. Pure: events in, answers out; no request.
use super::{NormalizedMessage, Role};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub message_id: String,
    pub text: String,
}

fn chat_of(event: &Value) -> Option<&str> {
    event["data"]["conversationId"].as_str()
}

/// Pure: the answers of the latest turn of `chat` whose chunks all arrived and whose message says it ended, in order of
/// arrival. A chunk numbered 1 starts its message anew (a resumed stream sends the text again).
fn assembled(events: &[&Value], name: &str, need_complete: bool) -> Vec<(String, Answer)> {
    struct Group {
        parts: usize,
        chunks: BTreeMap<usize, String>,
        complete: bool,
    }
    let mut groups: BTreeMap<String, Group> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    for event in events.iter().filter(|event| event["name"] == name) {
        let data = &event["data"];
        let (Some(id), Some(part), Some(parts), Some(text)) =
            (data["messageId"].as_str(), data["part"].as_u64(), data["parts"].as_u64(), data["text"].as_str())
        else {
            continue;
        };
        if part == 0 || parts == 0 || part > parts {
            continue;
        }
        let group = groups.entry(id.to_owned()).or_insert_with(|| Group { parts: 0, chunks: BTreeMap::new(), complete: false });
        if part == 1 {
            *group = Group { parts: parts as usize, chunks: BTreeMap::new(), complete: false };
        }
        group.chunks.insert(part as usize, text.to_owned());
        group.complete = !need_complete || data["complete"] == true;
        order.retain(|known| known != id);
        order.push(id.to_owned());
    }
    order
        .into_iter()
        .filter_map(|id| {
            let group = groups.remove(&id)?;
            let whole = group.parts > 0 && (1..=group.parts).all(|part| group.chunks.contains_key(&part));
            (whole && group.complete).then(|| {
                let text = (1..=group.parts).filter_map(|part| group.chunks.get(&part)).cloned().collect::<String>();
                (id.clone(), Answer { message_id: id, text })
            })
        })
        .collect()
}

/// What the stream says of the latest turn: the prompt the page sent (when the stream named it) and the answer that ended it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confirmed {
    pub prompt: Option<Answer>,
    pub answer: Answer,
    /// When the turn ended, by the browser's clock.
    pub at_ms: Option<u64>,
}

/// Pure: the answer that ended the latest turn of `chat`, from the events of the browser's ring.
/// - The turn is the one after the chat's latest `conversation` event.
/// - It must have ended: a `done` after it. An uncertain one (the site cut the stream, and its socket named no end) counts
///   too when the turn's last message is whole: a final message with `end_turn` is itself the end of the turn.
/// - A `done` that names the message (`currentMessageId`, the page's `conversation-turn-complete`) must name the answer
///   that was assembled; a `done` without a name (the stream's own end) takes the last whole answer.
pub fn confirmed(items: &[Value], chat: &str) -> Option<Confirmed> {
    turns(items, chat).last().and_then(|turn| ended(turn))
}

/// Pure: every turn of `chat` in the events that `confirmed` would take, oldest first. A page that keeps its old copy of the
/// chat misses all of them, not only the latest (live 24.12: the autopilot lost the turn it had stopped at).
pub fn confirmed_turns(items: &[Value], chat: &str) -> Vec<Confirmed> {
    turns(items, chat).iter().filter_map(|turn| ended(turn)).collect()
}

/// Pure: the events of each turn of `chat`: what follows one `conversation` event up to the next. The bridge may lose the
/// start of a turn (live 24.12: `conversation` and `prompt` of the last one): a new message after an ended turn starts one too.
fn turns<'a>(items: &'a [Value], chat: &str) -> Vec<Vec<&'a Value>> {
    let mut turns: Vec<Vec<&Value>> = Vec::new();
    for event in items.iter().filter(|event| chat_of(event) == Some(chat)) {
        let starts = event["name"] == "conversation" || turns.last().is_some_and(|turn| follows_an_end(turn, event));
        match (starts, turns.last_mut()) {
            (true, Some(over)) if event["name"] != "conversation" => {
                let own = after_the_answer(over).filter(|known| known["name"] == "prompt").chain([event]).collect();
                turns.push(own);
            }
            (true, _) => turns.push(Vec::new()),
            (false, Some(turn)) => turn.push(event),
            (false, None) => (),
        }
    }
    turns
}

/// Pure: the events of the turn after the last piece of its answers. A prompt among them asks for the next answer: the end
/// of a cut stream comes late, and the chat may be asked again before it.
fn after_the_answer<'a, 'b>(turn: &'b [&'a Value]) -> impl Iterator<Item = &'a Value> + use<'a, 'b> {
    turn[answered_at(turn)..].iter().copied()
}

/// Pure: how many events of the turn there are up to the last piece of its answers.
fn answered_at(turn: &[&Value]) -> usize {
    turn.iter().rposition(|event| event["name"] == "answer").map_or(0, |at| at + 1)
}

/// Pure: `event` brings a message the turn does not know, after the turn was over with an answer (see `ended`).
fn follows_an_end(turn: &[&Value], event: &Value) -> bool {
    let Some(id) = event["data"]["messageId"].as_str().filter(|_| event["name"] == "prompt" || event["name"] == "answer") else { return false };
    !turn.iter().any(|known| known["data"]["messageId"] == id) && ended(turn).is_some()
}

/// One message node of the page, as `read.js` found it (`page_nodes`).
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(default)]
pub struct PageNode {
    accepted: Option<String>,
    role: Option<String>,
    id: Option<String>,
    response: Option<String>,
    text: String,
    buttons: Vec<String>,
}

/// The longest prompt taken from the page, in UTF-16 units; `read.js` sends one more, so that a cut prompt shows.
const PAGE_PROMPT_UNITS: usize = 65_536;

/// A prompt the page shows and the messages after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PagePrompt {
    pub id: String,
    pub text: String,
    pub answers: Vec<String>,
}

/// Pure: the prompts of the page with the messages that follow each. A long prompt is folded under a button, whose label is
/// the end of the bubble's text and no part of the prompt. A cut one is no prompt: half a `/goal` must not start work.
pub fn page_prompts(nodes: &[PageNode]) -> Vec<PagePrompt> {
    let valid = |id: &Option<String>| id.clone().filter(|id| super::native::check_id(id).is_ok());
    let mut prompts: Vec<PagePrompt> = Vec::new();
    let mut cut: Vec<String> = Vec::new();
    for node in nodes {
        let own = node.id.clone().filter(|_| node.role.as_deref() == Some("user"));
        if let Some(id) = valid(&node.accepted.clone().or(own)) {
            if node.text.encode_utf16().count() > PAGE_PROMPT_UNITS {
                cut.push(id.clone());
            }
            // The marked element and the message inside it are one prompt.
            if prompts.last().is_none_or(|last| last.id != id) {
                let text = node.buttons.iter().rev().fold(node.text.trim(), |text, label| match label.trim() {
                    "" => text,
                    label => text.strip_suffix(label).unwrap_or(text).trim(),
                });
                prompts.push(PagePrompt { id, text: text.to_owned(), answers: Vec::new() });
            }
        } else if let (Some(id), Some(prompt)) = (valid(&node.response.clone().or(node.id.clone())), prompts.last_mut()) {
            prompt.answers.push(id);
        }
    }
    prompts.retain(|prompt| !prompt.text.is_empty() && !cut.contains(&prompt.id));
    prompts
}

/// Pure: a turn whose prompt the stream did not name takes the one the page shows before its answer.
pub fn with_page_prompts(turns: Vec<Confirmed>, page: &[PagePrompt]) -> Vec<Confirmed> {
    let shown = |answer: &str| page.iter().find(|prompt| prompt.answers.iter().any(|id| id == answer));
    let named = |prompt: &PagePrompt| Answer { message_id: prompt.id.clone(), text: prompt.text.clone() };
    turns.into_iter().map(|turn| Confirmed { prompt: turn.prompt.or_else(|| shown(&turn.answer.message_id).map(named)), ..turn }).collect()
}

/// Pure: the prompt and the answer of one turn that ended (see `confirmed`).
fn ended(turn: &[&Value]) -> Option<Confirmed> {
    let sure = |event: &&&Value| event["data"]["uncertain"] != true;
    let ends = || turn.iter().rev().filter(|event| event["name"] == "done");
    let done = ends().find(sure).or_else(|| ends().next())?;
    let mut answers = assembled(turn, "answer", true);
    if !sure(&done) {
        let last = assembled(turn, "answer", false).pop()?;
        answers.retain(|(id, _)| *id == last.0);
    }
    let silent = |id: &str| {
        turn.iter().any(|event| event["name"] == "silent" && event["data"]["ids"].as_array().is_some_and(|ids| ids.iter().any(|known| known == id)))
    };
    let answer = match done["data"]["currentMessageId"].as_str() {
        // The page names a message without text (thoughts) as the end of the turn: the answer is the last whole one before it.
        Some(id) if silent(id) => answers.into_iter().last().map(|(_, answer)| answer),
        Some(id) => answers.into_iter().find(|(known, _)| known == id).map(|(_, answer)| answer),
        None => answers.into_iter().last().map(|(_, answer)| answer),
    }?;
    let prompt = assembled(&turn[..answered_at(turn)], "prompt", false).into_iter().last().map(|(_, prompt)| prompt);
    Some(Confirmed { prompt, answer, at_ms: done["ts"].as_u64() })
}

/// Pure: the id the page gave the prompt this tab just sent, when the stream names it: a `prompt` event of the chat, not
/// older than the click (less the clocks' slack), whose whole text is the one sent. The newest such prompt wins.
pub fn accepted_prompt(items: &[Value], chat: &str, text: &str, clicked_ms: u64) -> Option<String> {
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
    let wanted = super::network_events::normalize(text);
    groups
        .into_iter()
        .rev()
        .filter(|(_, group)| group.at.saturating_add(super::network_events::SLACK_MS) >= clicked_ms)
        .filter(|(_, group)| (1..=group.parts).all(|part| group.chunks.contains_key(&part)))
        .find(|(_, group)| super::network_events::normalize(&(1..=group.parts).filter_map(|part| group.chunks.get(&part)).cloned().collect::<String>()) == wanted)
        .map(|(id, _)| id)
}

/// Pure: where the rows of the turn of `prompt` end: at the next prompt, or at the end of the rows when they do not show it.
/// The site may keep an answer under another id than its stream named (live 24.12), so a turn whose answer the rows lack
/// is not always the last one.
fn end_of_turn(rows: &[NormalizedMessage], prompt: Option<&Answer>) -> usize {
    prompt
        .and_then(|prompt| rows.iter().position(|row| row.id == prompt.message_id))
        .and_then(|at| rows[at + 1..].iter().position(|row| row.role == Role::User).map(|next| at + 1 + next))
        .unwrap_or(rows.len())
}

/// Pure: lay the turn over the rows: the row of the answer gets the whole text and the end of the turn; a cache that does
/// not know the answer (or the prompt) yet gets rows for them, the prompt before the answer, never twice by id.
pub fn overlay(rows: &mut Vec<NormalizedMessage>, confirmed: &Confirmed) {
    let Confirmed { prompt, answer, .. } = confirmed;
    match rows.iter_mut().find(|row| row.id == answer.message_id && row.role == Role::Assistant) {
        Some(row) => {
            row.text = answer.text.clone();
            row.end_turn = Some(true);
            row.completion_status = Some("finished_successfully".into());
            row.phase.get_or_insert_with(|| "final".into());
        }
        None => rows.insert(end_of_turn(rows, prompt.as_ref()), NormalizedMessage {
            id: answer.message_id.clone(),
            role: Role::Assistant,
            text: answer.text.clone(),
            attachments: Vec::new(),
            create_time: None,
            model: None,
            phase: Some("final".into()),
            completion_status: Some("finished_successfully".into()),
            end_turn: Some(true),
        }),
    }
    if let Some(prompt) = prompt.as_ref().filter(|prompt| !rows.iter().any(|row| row.id == prompt.message_id)) {
        let at = rows.iter().position(|row| row.id == answer.message_id).unwrap_or(rows.len());
        rows.insert(at, NormalizedMessage {
            id: prompt.message_id.clone(),
            role: Role::User,
            text: prompt.text.clone(),
            attachments: Vec::new(),
            create_time: None,
            model: None,
            phase: None,
            completion_status: None,
            end_turn: None,
        });
    }
}

/// Pure: lay `turns` (oldest first) over the rows. A turn the rows do not show is added only when it is newer than
/// everything they show: a window of the latest messages also misses older turns, and those belong before it.
pub fn overlay_turns(rows: &mut Vec<NormalizedMessage>, turns: &[Confirmed]) {
    let shown = |turn: &Confirmed| rows.iter().any(|row| row.id == turn.answer.message_id || turn.prompt.as_ref().is_some_and(|prompt| row.id == prompt.message_id));
    let newest_ms = rows.iter().filter_map(|row| row.create_time).fold(0.0, f64::max) * 1000.0;
    let from = turns.iter().rposition(shown).unwrap_or_else(|| {
        turns.iter().position(|turn| turn.at_ms.is_none_or(|at| at as f64 >= newest_ms)).unwrap_or(turns.len())
    });
    for turn in &turns[from..] {
        overlay(rows, turn);
    }
}

impl super::ChatGptReader {
    /// The id the page gave the prompt just sent into `chat`, from the stream of its own script; `None` while the stream
    /// has not named it. A background tab whose DOM lags can prove delivery by this.
    pub(crate) async fn accepted_prompt_id(&mut self, chat: &str, text: &str, clicked_ms: u64) -> Option<String> {
        let items = self.cdp.ring_events(chat).await?;
        accepted_prompt(&items, chat, text, clicked_ms)
    }

    /// How many answer streams the page's script is reading now; `None` for a page without the script (an older version of it
    /// does not say) or a failed look. A long call of a tool is silence on an open stream, not a lost end.
    pub(crate) async fn network_streams_open(&mut self) -> Option<u64> {
        self.cdp.evaluate(super::reload::STREAMS_JS).await.ok().and_then(|value| value.as_u64())
    }

    /// The turns of the chat that ended, from the stream of the page's own script; empty when the stream said nothing whole
    /// (no script, a stream cut before the end of the answer, a turn with no end).
    pub(crate) async fn confirmed_turns(&mut self, chat: &str) -> Vec<Confirmed> {
        self.cdp.ring_events(chat).await.map(|items| confirmed_turns(&items, chat)).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CHAT: &str = "6b2b8c27-fab0-83e8-84e9-782dd4d8bd0c";
    const OTHER: &str = "6b2b8c27-fab0-83e8-84e9-782dd4d8bd0d";

    fn conversation(chat: &str) -> Value {
        json!({"name": "conversation", "data": {"conversationId": chat, "startedAt": 1}})
    }
    fn answer(chat: &str, id: &str, part: u64, parts: u64, text: &str, complete: bool) -> Value {
        json!({"name": "answer", "data": {"conversationId": chat, "messageId": id, "part": part, "parts": parts, "text": text, "complete": complete}})
    }
    fn done(chat: &str, reason: &str, current: Option<&str>, uncertain: bool) -> Value {
        let mut data = json!({"conversationId": chat, "reason": reason});
        if let Some(id) = current {
            data["currentMessageId"] = json!(id);
        }
        if uncertain {
            data["uncertain"] = json!(true);
        }
        json!({"name": "done", "data": data})
    }
    fn text_of(found: Option<Confirmed>) -> Option<(String, String)> {
        found.map(|found| (found.answer.message_id, found.answer.text))
    }

    #[test]
    fn a_turn_whose_start_was_lost_is_a_turn_of_its_own_and_takes_its_prompt_from_the_page() {
        let prompt = |id: &str| json!({"name": "prompt", "data": {"conversationId": CHAT, "messageId": id, "part": 1, "parts": 1, "text": id}});
        // Live 24.12: neither `conversation` nor `prompt` of the last turn reached herder.
        let events = [conversation(CHAT), prompt("p2"), answer(CHAT, "a2", 1, 1, "two", true), done(CHAT, "turn_complete", Some("a2"), false),
            answer(CHAT, "a3", 1, 1, "three", true), done(CHAT, "turn_complete", Some("a3"), false)];
        let ids = |turns: &[Confirmed]| turns.iter().map(|turn| (turn.prompt.as_ref().map(|p| p.message_id.clone()), turn.answer.message_id.clone())).collect::<Vec<_>>();
        let turns = confirmed_turns(&events, CHAT);
        assert_eq!(ids(&turns), [(Some("p2".into()), "a2".to_owned()), (None, "a3".to_owned())]);
        let shown = |id: &str, text: &str, answers: &[&str]| PagePrompt { id: id.into(), text: text.into(), answers: answers.iter().map(|id| id.to_string()).collect() };
        let page = [shown("x", "other", &["a2"]), shown("p3", "third", &["t", "a3"])];
        let named = with_page_prompts(turns, &page);
        assert_eq!(ids(&named), [(Some("p2".into()), "a2".to_owned()), (Some("p3".into()), "a3".to_owned())]);
        assert_eq!(named[1].prompt.as_ref().unwrap().text, "third");
        // Not a new turn: the end came before its answer, or the stream was cut before the answer ended.
        for (events, turns) in [
            (vec![conversation(CHAT), done(CHAT, "turn_complete", Some("a1"), false), answer(CHAT, "a1", 1, 1, "one", true)], 1),
            (vec![conversation(CHAT), done(CHAT, "done", None, false), answer(CHAT, "a1", 1, 1, "one", true)], 1),
            (vec![conversation(CHAT), answer(CHAT, "a1", 1, 1, "one", true), done(CHAT, "done", None, false), answer(CHAT, "a2", 1, 1, "two", true)], 2),
            (vec![conversation(CHAT), answer(CHAT, "a1", 1, 1, "one", true), done(CHAT, "aborted", None, true), answer(CHAT, "a2", 1, 1, "two", true)], 2),
            (vec![conversation(CHAT), answer(CHAT, "c1", 1, 1, "c", false), done(CHAT, "aborted", None, true), answer(CHAT, "a1", 1, 1, "one", true), done(CHAT, "turn_complete", Some("a1"), false)], 1),
        ] {
            assert_eq!(super::turns(&events, CHAT).len(), turns, "{events:?}");
        }
    }

    #[test]
    fn a_prompt_that_came_after_the_answer_belongs_to_the_next_answer() {
        let prompt = |id: &str| json!({"name": "prompt", "data": {"conversationId": CHAT, "messageId": id, "part": 1, "parts": 1, "text": id}});
        // The end of a cut stream comes late: the owner has asked again by then, and the next `conversation` was lost.
        let events = [conversation(CHAT), prompt("p1"), answer(CHAT, "a1", 1, 1, "one", true), prompt("p2"), done(CHAT, "aborted", None, true),
            answer(CHAT, "a2", 1, 1, "two", true), done(CHAT, "done", None, false)];
        let pairs = |events: &[Value]| confirmed_turns(events, CHAT).iter().map(|turn| (turn.prompt.as_ref().map(|p| p.message_id.clone()), turn.answer.message_id.clone())).collect::<Vec<_>>();
        let first = (Some("p1".to_owned()), "a1".to_owned());
        assert_eq!(pairs(&events), [first.clone(), (Some("p2".into()), "a2".into())]);
        assert_eq!(pairs(&events[..5]), [first], "before the next answer");
    }

    #[test]
    fn table_the_page_shows_which_prompt_a_message_follows() {
        let accepted = |id: &str, text: &str| json!({"accepted": id, "role": null, "id": null, "response": null, "text": text, "buttons": []});
        let response = |id: &str| json!({"accepted": null, "role": null, "id": null, "response": id});
        for (name, nodes, expected) in [
            ("the new layout", vec![accepted("p1", " one "), response("t1"), response("a1")], vec![("p1", "one", vec!["t1", "a1"])]),
            ("roles", vec![json!({"role": "user", "id": "p1", "text": "one"}), json!({"role": "assistant", "id": "a1"})], vec![("p1", "one", vec!["a1"])]),
            ("a marked element around its message", vec![accepted("p1", "one"), json!({"role": "user", "id": "p1", "text": "one"}), response("a1")], vec![("p1", "one", vec!["a1"])]),
            ("a folded prompt", vec![json!({"accepted": "p1", "text": "one\nMore", "buttons": ["", "More"]}), response("a1")], vec![("p1", "one", vec!["a1"])]),
            ("an answer above the first prompt", vec![response("a0"), accepted("p1", "one")], vec![("p1", "one", vec![])]),
            ("a prompt longer than the page is asked for", vec![accepted("p1", &"я".repeat(65537)), response("a1")], vec![]),
            ("a prompt without text or with a bad id", vec![accepted("p1", ""), accepted("/x y", "two")], vec![]),
        ] {
            let nodes: Vec<PageNode> = serde_json::from_value(Value::Array(nodes)).unwrap();
            let found = page_prompts(&nodes);
            let found: Vec<_> = found.iter().map(|p| (p.id.as_str(), p.text.as_str(), p.answers.iter().map(String::as_str).collect::<Vec<_>>())).collect();
            assert_eq!(found, expected, "{name}");
        }
    }

    #[test]
    fn a_done_that_names_a_message_without_text_takes_the_last_whole_answer_but_an_unknown_name_still_refuses() {
        let silent = json!({"name": "silent", "data": {"conversationId": CHAT, "ids": ["t1"]}});
        let base = |named: &str| [conversation(CHAT), answer(CHAT, "a1", 1, 1, "whole answer", true), silent.clone(), done(CHAT, "turn_complete", Some(named), false)];
        assert_eq!(text_of(confirmed(&base("t1"), CHAT)), Some(("a1".into(), "whole answer".into())));
        assert_eq!(confirmed(&base("other"), CHAT), None);
    }

    #[test]
    fn the_whole_answer_of_a_turn_is_confirmed_by_the_message_the_page_names() {
        let items = [conversation(CHAT), answer(CHAT, "a1", 1, 2, "whole ", true), answer(CHAT, "a1", 2, 2, "answer", true), done(CHAT, "turn_complete", Some("a1"), false)];
        assert_eq!(text_of(confirmed(&items, CHAT)), Some(("a1".into(), "whole answer".into())));
        // The stream's own end names nothing: the last whole answer is the answer.
        let items = [conversation(CHAT), answer(CHAT, "a1", 1, 1, "text", true), done(CHAT, "done", None, false)];
        assert_eq!(text_of(confirmed(&items, CHAT)), Some(("a1".into(), "text".into())));
    }

    /// Live 24.12, the summarizer of the autopilot: the whole answer, `stream_end {aborted}`, and no end from the socket.
    #[test]
    fn a_whole_answer_of_a_cut_stream_is_the_answer() {
        let items = [conversation(CHAT), answer(CHAT, "a1", 1, 1, "whole", true), done(CHAT, "aborted", None, true)];
        assert_eq!(text_of(confirmed(&items, CHAT)), Some(("a1".into(), "whole".into())));
    }

    #[test]
    fn nothing_is_confirmed_unless_the_turn_ended_the_answer_is_whole_and_it_is_the_one_named() {
        let named = |id: &str| done(CHAT, "turn_complete", Some(id), false);
        for (name, items) in [
            ("no done yet", vec![conversation(CHAT), answer(CHAT, "a1", 1, 1, "t", true)]),
            ("a cut stream without the end of the answer", vec![conversation(CHAT), answer(CHAT, "a1", 1, 1, "t", false), done(CHAT, "aborted", None, true)]),
            ("a cut stream whose last message is not whole", vec![conversation(CHAT), answer(CHAT, "a1", 1, 1, "t", true), answer(CHAT, "a2", 1, 1, "u", false), done(CHAT, "aborted", None, true)]),
            ("the message is not complete", vec![conversation(CHAT), answer(CHAT, "a1", 1, 1, "t", false), named("a1")]),
            ("a chunk is missing", vec![conversation(CHAT), answer(CHAT, "a1", 1, 3, "a", true), answer(CHAT, "a1", 3, 3, "c", true), named("a1")]),
            ("the page names another message", vec![conversation(CHAT), answer(CHAT, "a1", 1, 1, "t", true), named("a2")]),
            ("no conversation event", vec![answer(CHAT, "a1", 1, 1, "t", true), named("a1")]),
            ("another chat", vec![conversation(OTHER), answer(OTHER, "a1", 1, 1, "t", true), done(OTHER, "done", None, false)]),
        ] {
            assert_eq!(confirmed(&items, CHAT), None, "{name}");
        }
    }

    #[test]
    fn an_older_turn_never_answers_for_the_new_one() {
        let items = [
            conversation(CHAT), answer(CHAT, "old", 1, 1, "old answer", true), done(CHAT, "done", None, false),
            conversation(CHAT),
        ];
        assert_eq!(confirmed(&items, CHAT), None, "the new turn runs");
        let items = [
            conversation(CHAT), answer(CHAT, "old", 1, 1, "old answer", true), done(CHAT, "done", None, false),
            conversation(CHAT), answer(CHAT, "new", 1, 1, "new answer", true), done(CHAT, "turn_complete", Some("new"), false),
        ];
        assert_eq!(text_of(confirmed(&items, CHAT)), Some(("new".into(), "new answer".into())));
    }

    #[test]
    fn a_resumed_stream_replaces_the_text_and_a_turn_with_tools_keeps_each_message() {
        let items = [
            conversation(CHAT),
            answer(CHAT, "a1", 1, 1, "cut", false), answer(CHAT, "a1", 1, 1, "cut and the rest", true),
            answer(CHAT, "a2", 1, 1, "second", true),
            done(CHAT, "turn_complete", Some("a1"), false),
        ];
        assert_eq!(text_of(confirmed(&items, CHAT)), Some(("a1".into(), "cut and the rest".into())));
        let named_second = [items[0].clone(), items[1].clone(), items[2].clone(), items[3].clone(), done(CHAT, "turn_complete", Some("a2"), false)];
        assert_eq!(text_of(confirmed(&named_second, CHAT)), Some(("a2".into(), "second".into())));
    }

    fn row(id: &str, text: &str) -> NormalizedMessage {
        NormalizedMessage { id: id.into(), role: Role::Assistant, text: text.into(), attachments: vec![], create_time: Some(1.0), model: None, phase: None, completion_status: None, end_turn: None }
    }

    /// Live 23.12: the hidden tab showed 84 characters of an answer of 2573, with no end of the turn.
    #[test]
    fn the_stream_text_replaces_the_part_a_lagging_cache_shows_and_adds_the_end() {
        let (partial, whole) = ("a".repeat(84), "b".repeat(2573));
        let mut rows = vec![row("u1", "prompt"), row("a1", &partial)];
        overlay(&mut rows, &Confirmed { prompt: None, answer: Answer { message_id: "a1".into(), text: whole.clone() }, at_ms: None });
        assert_eq!((rows[1].text.len(), rows[1].end_turn, rows[1].completion_status.as_deref(), rows[1].phase.as_deref()), (2573, Some(true), Some("finished_successfully"), Some("final")));
        assert_eq!(rows[0].text, "prompt");
        // A cache that does not have the message at all gets a row for it.
        let mut rows = vec![row("u1", "prompt")];
        overlay(&mut rows, &Confirmed { prompt: None, answer: Answer { message_id: "a1".into(), text: whole }, at_ms: None });
        assert_eq!((rows.len(), rows[1].id.as_str(), rows[1].end_turn), (2, "a1", Some(true)));
    }

    fn prompt_event(chat: &str, id: &str, text: &str) -> Value {
        json!({"name": "prompt", "data": {"conversationId": chat, "messageId": id, "part": 1, "parts": 1, "text": text}})
    }
    fn user_row(id: &str, text: &str) -> NormalizedMessage {
        NormalizedMessage { role: Role::User, ..row(id, text) }
    }

    /// The commonest case: the held tab's data stops at the previous answer (`ГРУША`); the stream carries the new prompt
    /// and its answer. Both rows appear, in order, once; when the page has caught up nothing is added twice.
    #[test]
    fn a_cache_that_stops_at_the_previous_answer_gets_the_new_prompt_and_answer_in_order() {
        let items = [
            conversation(CHAT), prompt_event(CHAT, "u2", "second prompt"), answer(CHAT, "a2", 1, 1, "second answer", true), done(CHAT, "turn_complete", Some("a2"), false),
        ];
        let confirmed = confirmed(&items, CHAT).unwrap();
        assert_eq!(confirmed.prompt.as_ref().map(|prompt| (prompt.message_id.as_str(), prompt.text.as_str())), Some(("u2", "second prompt")));
        let mut rows = vec![user_row("u1", "first prompt"), row("a1", "ГРУША")];
        overlay(&mut rows, &confirmed);
        let shown: Vec<_> = rows.iter().map(|row| (row.id.as_str(), row.text.as_str())).collect();
        assert_eq!(shown, [("u1", "first prompt"), ("a1", "ГРУША"), ("u2", "second prompt"), ("a2", "second answer")]);
        // The page catches up with the prompt only, then with both: no row twice, the order stays.
        let mut caught = vec![user_row("u1", "first prompt"), row("a1", "ГРУША"), user_row("u2", "second prompt")];
        overlay(&mut caught, &confirmed);
        assert_eq!(caught.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), ["u1", "a1", "u2", "a2"]);
        let mut both = vec![user_row("u1", "first prompt"), row("a1", "ГРУША"), user_row("u2", "second prompt"), row("a2", "second ans")];
        overlay(&mut both, &confirmed);
        assert_eq!((both.len(), both[3].text.as_str(), both[3].end_turn), (4, "second answer", Some(true)));
        // What the ask side reads: the rows say that the answer ended, in the words `remote_answer` takes.
        let last = serde_json::to_value(&rows[3]).unwrap();
        assert_eq!((last["endTurn"].as_bool(), last["completionStatus"].as_str(), last["role"].as_str()), (Some(true), Some("finished_successfully"), Some("assistant")));
    }

    /// Live 24.12: the page kept `u1, a1`; the stream had two more turns, and only the latest was laid over.
    #[test]
    fn table_every_turn_newer_than_the_page_is_added_in_order_and_no_older_one() {
        let turn = |n: u64| {
            let (id, answer_id) = (format!("u{n}"), format!("a{n}"));
            let mut end = done(CHAT, "aborted", None, true);
            end["ts"] = json!(n * 10_000);
            [conversation(CHAT), prompt_event(CHAT, &id, "p"), answer(CHAT, &answer_id, 1, 1, "t", true), end]
        };
        let items: Vec<Value> = (1..=3).flat_map(turn).collect();
        let at = |row: NormalizedMessage, seconds: f64| NormalizedMessage { create_time: Some(seconds), ..row };
        let page = |n: u64| vec![at(user_row(&format!("u{n}"), "p"), n as f64 * 10.0 - 2.0), at(row(&format!("a{n}"), "t"), n as f64 * 10.0 - 1.0)];
        for (name, mut rows, expected) in [
            ("the page stops at the first turn", page(1), "u1 a1 u2 a2 u3 a3"),
            ("the page stops before all of them", page(0).into_iter().map(|row| at(row, 1.0)).collect(), "u0 a0 u1 a1 u2 a2 u3 a3"),
            ("a window of the latest messages", page(3), "u3 a3"),
            ("the window ends before the last", page(2), "u2 a2 u3 a3"),
            ("newer turns that this browser did not make", page(9), "u9 a9"),
            ("nothing read", vec![], "u1 a1 u2 a2 u3 a3"),
        ] {
            overlay_turns(&mut rows, &confirmed_turns(&items, CHAT));
            assert_eq!(rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>().join(" "), expected, "{name}");
        }
    }

    /// Live 24.12, chat 6b2d33d1: the site keeps the answer of a turn under another id than its stream named. The stream's
    /// row went to the end of the chat, after the finished answer of the next turn, and the autopilot waited for good.
    #[test]
    fn an_answer_the_site_renamed_stays_in_its_own_turn_and_the_next_answer_ends_the_chat() {
        use super::super::autopilot_turn::{Status, Turn, classify_turn};
        use std::time::Duration;
        let ended = |id: &str| NormalizedMessage { phase: Some("final".into()), completion_status: Some("finished_successfully".into()), end_turn: Some(true), ..row(id, id) };
        let items = [conversation(CHAT), prompt_event(CHAT, "u1", "p"), answer(CHAT, "stream-a1", 1, 1, "one", true), done(CHAT, "aborted", None, true)];
        let mut rows = vec![user_row("u1", "p"), ended("site-a1"), user_row("u2", "p"), ended("a2")];
        overlay_turns(&mut rows, &confirmed_turns(&items, CHAT));
        assert_eq!(rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), ["u1", "site-a1", "stream-a1", "u2", "a2"]);
        let (now, limit) = (Duration::from_secs(1), Duration::from_secs(1800));
        assert!(matches!(classify_turn(&rows, Status::Ended, Some("u2"), now, now, limit), Turn::Completed { assistant_id, .. } if assistant_id == "a2"));
    }

    #[test]
    fn a_prompt_the_stream_did_not_name_adds_no_row() {
        let items = [conversation(CHAT), answer(CHAT, "a2", 1, 1, "text", true), done(CHAT, "done", None, false)];
        let confirmed = confirmed(&items, CHAT).unwrap();
        assert!(confirmed.prompt.is_none());
        let mut rows = vec![user_row("u1", "p")];
        overlay(&mut rows, &confirmed);
        assert_eq!(rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), ["u1", "a2"]);
    }

    #[test]
    fn table_the_prompt_just_sent_is_named_by_the_stream_or_not_at_all() {
        let named = |ts: u64, id: &str, text: &str| {
            let mut event = prompt_event(CHAT, id, text);
            event["ts"] = json!(ts);
            event
        };
        let click = 100_000;
        for (name, items, expected) in [
            ("named after the click", vec![named(100_500, "u2", "second  prompt")], Some("u2")),
            ("named a moment before the click (clocks)", vec![named(97_000, "u2", "second prompt")], Some("u2")),
            ("the same text sent an hour ago", vec![named(1_000, "u1", "second prompt")], None),
            ("another text", vec![named(100_500, "u2", "other")], None),
            ("another chat", vec![{ let mut e = named(100_500, "u2", "second prompt"); e["data"]["conversationId"] = json!(OTHER); e }], None),
            ("the newest of two with that text", vec![named(100_100, "u2", "second prompt"), named(100_900, "u3", "second prompt")], Some("u3")),
            ("a piece missing", vec![json!({"name": "prompt", "ts": 100_500, "data": {"conversationId": CHAT, "messageId": "u2", "part": 2, "parts": 2, "text": "prompt"}})], None),
            ("the request failed", vec![{ let mut e = named(100_500, "u2", "second prompt"); e["data"]["unconfirmed"] = json!(true); e }], None),
            ("nothing", vec![], None),
        ] {
            assert_eq!(accepted_prompt(&items, CHAT, "second prompt", click).as_deref(), expected, "{name}");
        }
    }
}
