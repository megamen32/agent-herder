//! A turn the page's script reported as started and never as ended (a lost `done`: live 23.12, leader chat of the
//! autopilot, the answer was on the page two seconds after the prompt). After a minute without an end, ONE page read of
//! the chat settles it: the page's own data names the prompt and a finished final answer after it.
use super::{Config, RpcError, Value, json};
use std::{collections::HashMap, sync::Mutex};

/// A running turn with no event for this long is looked at (a page load, once per turn).
pub(super) const STUCK_MS: u64 = 60_000;
/// A running turn younger than this is not asked about at all (no ring read).
const LOOK_AFTER_MS: u64 = 10_000;

/// Pure: the status says `running` since a time that is at least [`STUCK_MS`] old and no cooldown asks for quiet.
pub(super) fn is_stuck(status: &Value, now_ms: u64, cooling: Option<u64>) -> bool {
    cooling.is_none() && status["turn"] == "running" && status["turn_at_ms"].as_u64().is_some_and(|at| now_ms.saturating_sub(at) >= STUCK_MS)
}

/// Pure: the bridge dropped events of the page script (`bezbrowser.dropped {count}`, bezbrowser 0.8.4) after `at`: the
/// `done` of the turn may be among them, so the turn is looked at without waiting for the minute.
pub(super) fn dropped_since(items: &[Value], at: u64) -> bool {
    items.iter().any(|event| event["name"].as_str().is_some_and(|name| name == "dropped" || name.ends_with(".dropped")) && event["ts"].as_u64().is_some_and(|ts| ts >= at))
}

/// Pure: the id of the prompt of the chat's latest turn, as the page's script named it.
pub(super) fn prompt_id(items: &[Value], chat: &str) -> Option<String> {
    let of_chat = |event: &&Value| event["data"]["conversationId"] == chat;
    let mine: Vec<&Value> = items.iter().filter(of_chat).collect();
    let start = mine.iter().rposition(|event| event["name"] == "conversation")?;
    mine[start..].iter().rev().find(|event| event["name"] == "prompt").and_then(|event| event["data"]["messageId"].as_str()).map(str::to_owned)
}

/// Pure: the page shows the prompt of the turn.
fn has_prompt(rows: &Value, prompt: &str) -> bool {
    rows.as_array().is_some_and(|rows| rows.iter().any(|row| row["id"] == prompt && row["role"] == "user"))
}

/// What the first read of the chat leads to.
#[derive(Debug, PartialEq)]
enum AfterRead { Judge(Value), Reload }

/// Pure: rows that show the prompt are judged. A failed read, or a page without the prompt that was sent from it (its
/// copy of the chat is old), leads to one reload. After a cut stream (`cut`) rows without the end of the answer do too:
/// the page got no more of it than the stream did. So does an answer the page only drew (`doubted`: events were dropped, or
/// an earlier look has seen the same): its data stopped before this turn and will never tell the end.
fn after_read(read: Option<Value>, prompt: &str, cut: bool, doubted: bool) -> AfterRead {
    let enough = |rows: &Value| if cut { ended_by_rows(rows, prompt) } else { has_prompt(rows, prompt) && !(doubted && only_drawn(rows, prompt)) };
    read.filter(enough).map_or(AfterRead::Reload, AfterRead::Judge)
}

/// Pure: the last answer after the prompt comes from the drawn page: the page's data gives every message a status.
fn only_drawn(rows: &Value, prompt: &str) -> bool {
    let Some(rows) = rows.as_array() else { return false };
    let at = rows.iter().position(|row| row["id"] == prompt);
    at.is_some_and(|at| rows[at + 1..].last().is_some_and(|last| last["role"] == "assistant" && last["_herder_index"]["completionStatus"].is_null()))
}

/// The word of a turn whose stream the site cut and whose end nothing named.
const CUT: &str = "ended_guess";

/// A socket really ended this turn, but the stream was cut before its exact final answer arrived.
#[derive(Debug, PartialEq)]
struct SocketCut<'a> { started: u64, answer: &'a str }

/// Pure: only an aborted stream of the latest turn, followed by its own sure socket end, needs this look.
/// A whole answer in the ring is enough; a failed request without a stream uses the existing uncertain-end path.
fn socket_cut<'a>(items: &'a [Value], chat: &str) -> Option<SocketCut<'a>> {
    let mine = |event: &&Value| event["data"]["conversationId"] == chat;
    let start = items.iter().rposition(|event| mine(&event) && event["name"] == "conversation")?;
    let turn = &items[start..];
    let end = turn.iter().rposition(|event| mine(&event) && event["name"] == "done")?;
    let done = &turn[end]["data"];
    let answer = done["currentMessageId"].as_str().filter(|id| !id.is_empty())?;
    if done["reason"] != "turn_complete" || done["uncertain"] == true
        || !turn[..end].iter().any(|event| mine(&event) && event["name"] == "stream_end" && event["data"]["reason"] == "aborted")
        || turn[end + 1..].iter().any(|event| mine(&event) && event["name"] == "prompt")
        // A socket is shared by the chat: a delayed end may name an answer of an older turn.
        || items[..start].iter().any(|event| mine(&event) && event["name"] == "answer" && event["data"]["messageId"] == answer)
        || crate::adapters::chatgpt::answer_events::confirmed(items, chat).is_some() { return None; }
    Some(SocketCut { started: turn[0]["ts"].as_u64()?, answer })
}

/// Pure: a socket-named final answer belongs to the same prompt, not a newer turn or an older cached answer.
fn socket_answer_shown(rows: &Value, prompt: &str, answer: &str) -> bool {
    ended_by_rows(rows, prompt) && rows.as_array().is_some_and(|rows| {
        let Some(at) = rows.iter().position(|row| row["id"] == prompt && row["role"] == "user") else { return false };
        rows.last().is_some_and(|row| row["id"] == answer) && !rows[at + 1..].iter().any(|row| row["role"] == "user")
    })
}

/// Pure: the page's rows hold the prompt, and after it the last row is a finished final answer.
pub(super) fn ended_by_rows(rows: &Value, prompt: &str) -> bool {
    let Some(rows) = rows.as_array() else { return false };
    let Some(at) = rows.iter().position(|row| row["id"] == prompt && row["role"] == "user") else { return false };
    let Some(last) = rows.last().filter(|_| at + 1 < rows.len()) else { return false };
    let meta = &last["_herder_index"];
    last["role"] == "assistant" && meta["completionStatus"] == "finished_successfully" && meta["endTurn"] == true && (meta["phase"].is_null() || meta["phase"] == "final")
}

/// A final answer this young is not taken for the end of the turn: the tool calls of the next step of a turn with tools
/// follow its first final message within seconds (live 24.12: 6 s, a step may wait longer).
const QUIET_MS: u64 = 30_000;

/// Pure: the last row is older than [`QUIET_MS`] at `now_ms` (a row without a time is taken as old: nothing to wait for).
fn quiet(rows: &Value, now_ms: u64) -> bool {
    let at = rows.as_array().and_then(|rows| rows.last()).and_then(|row| row["timestamp"].as_str())
        .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok()).map(|time| time.timestamp_millis().max(0) as u64);
    at.is_none_or(|at| now_ms.saturating_sub(at) >= QUIET_MS)
}

/// Pure: `answer` is a message the script named for a turn BEFORE the one that started at `at` (live 24.12: a page copy
/// mixed from cache and drawn rows ended with the final answer of the turn before, after the prompt of the new one).
fn answered_before(items: &[Value], chat: &str, at: u64, answer: &str) -> bool {
    items.iter().any(|event| event["name"] == "answer" && event["data"]["conversationId"] == chat && event["data"]["messageId"] == answer
        && event["ts"].as_u64().is_some_and(|ts| ts < at))
}

/// How long the stream of the page's script must have been quiet before the tab is loaded again: a turn with tools says
/// nothing for a while between its steps, and a reload ends the stream the script reads.
const QUIET_BEFORE_RELOAD_MS: u64 = 120_000;

/// Pure: nothing came from the page's script for [`QUIET_BEFORE_RELOAD_MS`] (the stall note is a timer, not news).
pub(super) fn calm_for_reload(items: &[Value], now_ms: u64) -> bool {
    items.iter().filter(|event| event["name"] != "stream_stalled").filter_map(|event| event["ts"].as_u64()).max()
        .is_none_or(|last| now_ms.saturating_sub(last) >= QUIET_BEFORE_RELOAD_MS)
}

/// Looks per turn: the first at once when the turn is stuck, then one every [`LOOK_EVERY_MS`], at most [`LOOKS`].
const LOOK_EVERY_MS: u64 = 120_000;
const LOOKS: u8 = 5;

/// Pure: whether a look is due, given the looks made so far for this turn (`count`, time of the last).
pub(super) fn look_due(count: u8, last_ms: u64, now_ms: u64) -> bool {
    count == 0 || (count < LOOKS && now_ms.saturating_sub(last_ms) >= LOOK_EVERY_MS)
}

static TRIED: Mutex<Option<HashMap<String, (u64, u8, u64)>>> = Mutex::new(None);

/// Books a look of the turn of `chat` (named by the time of its start) when one is due: how many were made before it.
pub(super) fn book_look(chat: &str, turn_at: u64, now_ms: u64) -> Option<u8> {
    let mut tried = TRIED.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let map = tried.get_or_insert_with(HashMap::new);
    let (count, last) = match map.get(chat) { Some((at, count, last)) if *at == turn_at => (*count, *last), _ => (0, 0) };
    if !look_due(count, last, now_ms) { return None; }
    map.insert(chat.to_owned(), (turn_at, count + 1, now_ms));
    Some(count)
}

/// A read of the messages was refused, perhaps because the turn is thought to run: whether that turn is over after all.
pub(super) async fn over_after_look(config: &Config, params: &Value, sessions: &mut super::Sessions) -> bool {
    if config.provider != super::Provider::ChatGpt { return false; }
    let route = super::session_id(params).and_then(|session| super::Sessions::cached_route(config, session));
    let Ok(route) = route else { return false };
    let cooling = config.browser_id.as_deref().and_then(crate::adapters::chatgpt::cooldown_remaining);
    settle(config, params, Some(&route), Some(sessions), Ok(json!({"turn": "running"})), cooling).await.is_ok_and(|status| status["turn"] == "ended")
}

/// A stuck `running` read once through the page: the turn ends when the page's data say so. Any failure keeps `running`.
/// A turn with a cut stream (`ended_guess`) and no whole answer in the events is looked at the same way.
/// `chat` is the id in the chat's address (the script's events carry it); a session herder created has an id of its own.
pub(super) async fn settle(config: &Config, params: &Value, chat: Option<&str>, sessions: Option<&mut super::Sessions>, result: Result<Value, RpcError>, cooling: Option<u64>) -> Result<Value, RpcError> {
    let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
    let (Ok(mut value), Some(sessions), Some(chat)) = (result.clone(), sessions, chat) else { return result };
    let (Some(browser), Some(mcp), Ok(session)) = (config.browser_id.as_deref(), config.bezbrowser.clone(), super::session_id(params)) else { return result };
    let ended = value["turn"] == "ended";
    if (!ended && value["turn"] != "running" && value["turn"] != CUT) || cooling.is_some() { return result; }
    if !ended && value["turn_at_ms"].as_u64().is_some_and(|at| now.saturating_sub(at) < LOOK_AFTER_MS) { return result; }
    let Some(items) = super::super::page::ring_events(mcp, browser, chat).await else { return result };
    // A status read from the tab itself says `running` without a time: the events know when the turn started.
    let Some((word, at)) = super::super::ring_turn::turn_at(&items, chat) else { return result };
    let socket = (word == "ended" && ended).then(|| socket_cut(&items, chat)).flatten();
    if (ended || !matches!(word, "running" | CUT)) && socket.is_none() { return result; }
    let cut = word == CUT || socket.is_some();
    if word == CUT && crate::adapters::chatgpt::answer_events::confirmed(&items, chat).is_some() { return result; }
    value["turn_at_ms"] = json!(at);
    // A sure socket end needs no stall timer: the answer (not the end) is what is missing.
    let lost = socket.is_some() || (now.saturating_sub(at) >= LOOK_AFTER_MS && (cut || dropped_since(&items, at)));
    if !lost && !is_stuck(&value, now, cooling) { return result; }
    let Some(earlier) = book_look(chat, at, now) else { return result };
    if lost { crate::adapters::chatgpt::diag_emit(if cut { "chatgpt answer stream was cut before its end; the page is asked" } else { "chatgpt bridge dropped events of the page script during a running turn" }); }
    let Some(prompt) = prompt_id(&items, chat) else { return result };
    let read = super::super::page::settling(sessions.messages(config, session, 6)).await;
    let shown = |rows: &Value| socket.as_ref().is_none_or(|end| socket_answer_shown(rows, &prompt, end.answer));
    let rows = match after_read(read.ok().filter(shown), &prompt, cut, lost || earlier > 0) {
        AfterRead::Judge(rows) => rows,
        // Dropped or cut events are looked at early on purpose; there the open-stream check of the page decides (reread).
        AfterRead::Reload if !lost && !calm_for_reload(&items, now) => return result,
        AfterRead::Reload => match super::super::page::settling(super::super::sessions::reread::reread(config, chat, session, 6, |rows| has_prompt(rows, &prompt) && shown(rows))).await.shown() {
            Some(rows) => rows,
            None => return result,
        },
    };
    let last = rows.as_array().and_then(|rows| rows.last()).and_then(|row| row["id"].as_str()).unwrap_or_default();
    // Events the bridge dropped (`lost`) are looked at early on purpose: the half-minute of quiet is for a turn that only went silent.
    let started = socket.as_ref().map_or(at, |end| end.started);
    if ended_by_rows(&rows, &prompt) && shown(&rows) && (lost || quiet(&rows, now)) && !answered_before(&items, chat, started, last) {
        if socket.is_some() {
            crate::adapters::chatgpt::diag_emit("chatgpt cut answer settled by page read after the socket ended its turn");
        } else {
            crate::adapters::chatgpt::diag_emit("chatgpt stuck turn settled by one page read: the answer was there, the end was lost");
            super::super::page::settled::record(chat, at, now, last);
        }
        // Like the old page-read path, the pre-read status sample must not be reused against the old ring time.
        value["turn_at_ms"] = json!(now);
        value["turn"] = json!("ended");
        value["turn_settled"] = json!("page_read");
        return Ok(value);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHAT: &str = "6b26ccc5-cc68-83ed-8328-7ccfd1d063c0";

    #[test]
    fn a_socket_end_needs_a_look_only_for_the_latest_cut_with_no_whole_answer() {
        let ev = |name: &str, ts: u64, chat: &str, extra: Value| {
            let mut data = json!({"conversationId": chat});
            data.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            json!({"name": name, "ts": ts, "data": data})
        };
        let start = ev("conversation", 10, CHAT, json!({"startedAt": 10}));
        let prompt = ev("prompt", 11, CHAT, json!({"messageId": "p1"}));
        let answer = |complete| ev("answer", 12, CHAT, json!({"messageId": "a1", "part": 1, "parts": 1, "text": "reply", "complete": complete}));
        let cut = ev("stream_end", 13, CHAT, json!({"reason": "aborted"}));
        let done = ev("done", 14, CHAT, json!({"reason": "turn_complete", "currentMessageId": "a1"}));
        let partial = vec![start.clone(), prompt.clone(), answer(false), cut.clone(), done.clone()];
        assert_eq!(socket_cut(&partial, CHAT), Some(SocketCut { started: 10, answer: "a1" }));
        assert!(!answered_before(&partial, CHAT, 10, "a1"), "the partial answer of this turn is not older");
        assert_eq!(socket_cut(&partial, "other"), None);
        // Late socket end of an already observed older answer: not a reason to look at the new turn.
        let older = ev("answer", 9, CHAT, json!({"messageId": "a0", "part": 1, "parts": 1, "text": "old", "complete": true}));
        let mut delayed = vec![older];
        delayed.extend_from_slice(&partial[..4]);
        delayed.push(ev("done", 14, CHAT, json!({"reason": "turn_complete", "currentMessageId": "a0"})));
        assert_eq!(socket_cut(&delayed, CHAT), None, "late socket end of prior answer must not cause a read or reload");
        let unobserved = [start.clone(), prompt.clone(), cut.clone(), done.clone()];
        assert_eq!(socket_cut(&unobserved, CHAT), Some(SocketCut { started: 10, answer: "a1" }), "the socket may name an answer whose events were all lost");
        let mut newer = partial.clone();
        newer.push(ev("conversation", 15, CHAT, json!({"startedAt": 15})));
        newer.push(ev("done", 16, CHAT, json!({"reason": "turn_complete", "currentMessageId": "a2"})));
        assert_eq!(socket_cut(&newer, CHAT), None, "previous cut is not evidence of this turn");
        let mut next_prompt = partial.clone();
        next_prompt.push(ev("prompt", 15, CHAT, json!({"messageId": "p2"})));
        assert_eq!(socket_cut(&next_prompt, CHAT), None, "a newer prompt makes the old cut stale");
        assert_eq!(socket_cut(&[start.clone(), prompt.clone(), answer(true), cut.clone(), done.clone()], CHAT), None, "whole answer");
        assert_eq!(socket_cut(&[start.clone(), prompt.clone(), done.clone()], CHAT), None, "no stream at all");
        assert_eq!(socket_cut(&[start, prompt, answer(false), cut, ev("done", 14, CHAT, json!({"reason": "aborted", "uncertain": true}))], CHAT), None, "existing uncertain-end path");
    }

    #[test]
    fn a_socket_named_answer_must_be_the_exact_final_row_of_the_same_prompt() {
        let user = |id: &str| json!({"id": id, "role": "user"});
        let final_row = |id: &str| json!({"id": id, "role": "assistant", "_herder_index": {"completionStatus": "finished_successfully", "endTurn": true, "phase": "final"}});
        assert!(socket_answer_shown(&json!([user("p1"), final_row("a1")]), "p1", "a1"));
        assert!(!socket_answer_shown(&json!([user("p1"), final_row("old")]), "p1", "a1"));
        assert!(!socket_answer_shown(&json!([user("p1"), user("p2"), final_row("a1")]), "p1", "a1"));
        assert!(!socket_answer_shown(&json!([user("p0"), final_row("a1")]), "p1", "a1"));
    }

    #[test]
    fn table_a_running_turn_is_stuck_after_a_minute_without_cooldown() {
        let status = |turn: &str, at: Option<u64>| match at { Some(at) => json!({"turn": turn, "turn_at_ms": at}), None => json!({"turn": turn}) };
        for (value, now, cooling, expected) in [
            (status("running", Some(1_000)), 61_000, None, true),
            (status("running", Some(1_000)), 60_999, None, false),
            (status("running", Some(1_000)), 200_000, Some(30_000), false),
            (status("ended", Some(1_000)), 200_000, None, false),
            (status("running", None), 200_000, None, false),
        ] {
            assert_eq!(is_stuck(&value, now, cooling), expected, "{value} {now} {cooling:?}");
        }
    }

    #[test]
    fn table_dropped_events_after_the_turn_started_are_a_reason_to_look() {
        let dropped = |name: &str, ts: u64| json!({"name": name, "ts": ts, "data": {"count": 3}});
        for (items, expected) in [
            (vec![dropped("dropped", 20)], true),
            (vec![dropped("bezbrowser.dropped", 20)], true),
            (vec![dropped("dropped", 5)], false),
            (vec![dropped("ready", 20)], false),
            (vec![], false),
        ] {
            assert_eq!(dropped_since(&items, 10), expected, "{items:?}");
        }
    }

    #[test]
    fn the_prompt_of_the_latest_turn_is_the_one_after_the_last_conversation_event() {
        let ev = |name: &str, extra: Value| { let mut data = json!({"conversationId": CHAT}); data.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone()); json!({"name": name, "data": data}) };
        let items = [ev("conversation", json!({})), ev("prompt", json!({"messageId": "old"})), ev("done", json!({})), ev("conversation", json!({})), ev("prompt", json!({"messageId": "new"}))];
        assert_eq!(prompt_id(&items, CHAT).as_deref(), Some("new"));
        assert_eq!(prompt_id(&items[..3], CHAT).as_deref(), Some("old"));
        assert_eq!(prompt_id(&items, "other"), None);
        assert_eq!(prompt_id(&[ev("conversation", json!({}))], CHAT), None);
    }

    #[test]
    fn table_the_page_ends_the_turn_only_when_its_data_hold_the_prompt_and_a_finished_final_answer_after_it() {
        let user = |id: &str| json!({"id": id, "role": "user"});
        let assistant = |id: &str, status: &str, end: bool, phase: Value| json!({"id": id, "role": "assistant", "_herder_index": {"completionStatus": status, "endTurn": end, "phase": phase}});
        for (name, rows, expected) in [
            ("answer after the prompt", json!([user("p0"), assistant("a0", "finished_successfully", true, json!("final")), user("p1"), assistant("a1", "finished_successfully", true, json!("final"))]), true),
            ("no phase counts as final", json!([user("p1"), assistant("a1", "finished_successfully", true, Value::Null)]), true),
            ("the prompt is not on the page yet: the older answer is not ours", json!([user("p0"), assistant("a0", "finished_successfully", true, json!("final"))]), false),
            ("the prompt is the last row", json!([user("p1")]), false),
            ("answer still writing", json!([user("p1"), assistant("a1", "in_progress", false, json!("final"))]), false),
            ("the last row is a commentary", json!([user("p1"), assistant("a1", "finished_successfully", true, json!("commentary"))]), false),
            ("not rows", json!({"x": 1}), false),
        ] {
            assert_eq!(ended_by_rows(&rows, "p1"), expected, "{name}");
        }
    }

    // The events of turn 9 (live 24.12, times in seconds since 12:58:00): prompt 19, stall note 49, and the page was loaded
    // again at 12:59:21 by this look. With the rule the look stays away until the stream has been quiet for two minutes.
    #[test]
    fn table_a_tab_is_loaded_again_only_after_two_quiet_minutes() {
        let event = |name: &str, ts: u64| json!({"name": name, "ts": ts});
        let turn9 = [event("conversation", 19_000), event("prompt", 19_000), event("stream_stalled", 49_000)];
        for (items, now, expected) in [
            (&turn9[..], 81_000, false), // 12:59:21: the prompt is a minute old
            (&turn9[..], 138_999, false),
            (&turn9[..], 139_000, true),
            (&[][..], 1_000, true),
            (&[event("ready", 100_000), event("stream_stalled", 130_000)][..], 200_000, false),
        ] {
            assert_eq!(calm_for_reload(items, now), expected, "{now}");
        }
    }

    #[test]
    fn the_answer_of_an_earlier_turn_after_the_prompt_of_this_one_is_not_its_end() {
        let answer = |id: &str, ts: u64| json!({"name": "answer", "ts": ts, "data": {"conversationId": CHAT, "messageId": id}});
        let items = [answer("old", 100), answer("older", 50)];
        assert!(answered_before(&items, CHAT, 200, "old"));
        assert!(!answered_before(&items, CHAT, 200, "new"), "an answer the events do not know");
        assert!(!answered_before(&items, CHAT, 100, "old"), "an answer of this very turn");
        assert!(!answered_before(&items, "other", 200, "old"), "another chat");
    }

    #[test]
    fn table_a_final_answer_younger_than_half_a_minute_does_not_end_the_turn_yet() {
        let at = |ms: u64| chrono::DateTime::from_timestamp_millis(ms as i64).unwrap().to_rfc3339();
        let rows = |stamp: Option<String>| { let mut last = json!({"id": "a1", "role": "assistant"}); if let Some(stamp) = stamp { last["timestamp"] = json!(stamp); } json!([{"id": "p1", "role": "user"}, last]) };
        for (stamp, now, expected) in [(Some(at(100_000)), 100_000, false), (Some(at(100_000)), 129_999, false), (Some(at(100_000)), 130_000, true), (None, 100_000, true)] {
            assert_eq!(quiet(&rows(stamp.clone()), now), expected, "{stamp:?} {now}");
        }
    }

    // Live 24.12 (pro100, turn 9): the page was read while a first-step final answer (end_turn true) was the last visible
    // message; read.js now gives such a message `endTurn: false` when tool calls follow it, so the rows do not end the turn.
    #[test]
    fn a_first_step_answer_with_tool_calls_after_it_does_not_end_the_turn_but_the_last_final_answer_does() {
        let user = json!({"id": "p9", "role": "user"});
        let answer = |id: &str, end: bool| json!({"id": id, "role": "assistant", "_herder_index": {"completionStatus": "finished_successfully", "endTurn": end, "phase": "final"}});
        assert!(!ended_by_rows(&json!([user.clone(), answer("f3e6c792", false)]), "p9"), "the middle of the turn");
        assert!(ended_by_rows(&json!([user.clone(), answer("f3e6c792", false), answer("9a99b586", true)]), "p9"), "the real end");
    }

    #[test]
    fn table_a_page_that_does_not_show_the_prompt_has_an_old_copy() {
        for (rows, expected) in [
            (json!([{"id": "p1", "role": "user"}]), true),
            (json!([{"id": "p0", "role": "user"}, {"id": "a0", "role": "assistant"}]), false),
            (json!([{"id": "p1", "role": "assistant"}]), false),
            (json!([]), false),
            (Value::Null, false),
        ] {
            assert_eq!(has_prompt(&rows, "p1"), expected, "{rows}");
            let next = if expected { AfterRead::Judge(rows.clone()) } else { AfterRead::Reload };
            assert_eq!(after_read(Some(rows), "p1", false, false), next);
        }
        assert_eq!(after_read(None, "p1", false, false), AfterRead::Reload, "a failed read");
    }

    #[test]
    fn after_a_cut_stream_only_a_page_with_the_end_of_the_answer_is_not_loaded_again() {
        let rows = |end: bool| json!([{"id": "p1", "role": "user"}, {"id": "a1", "role": "assistant", "_herder_index": {"completionStatus": "finished_successfully", "endTurn": end, "phase": "final"}}]);
        assert_eq!(after_read(Some(rows(true)), "p1", true, true), AfterRead::Judge(rows(true)));
        assert_eq!(after_read(Some(rows(false)), "p1", true, true), AfterRead::Reload);
        assert_eq!(after_read(Some(rows(false)), "p1", false, true), AfterRead::Judge(rows(false)), "a running turn is left to write");
    }

    #[test]
    fn table_an_answer_the_page_only_drew_is_loaded_again_when_its_end_is_in_doubt() {
        let drawn = json!([{"id": "p1", "role": "user"}, {"id": "a1", "role": "assistant", "_herder_index": {"completionStatus": null}}]);
        let known = json!([{"id": "p1", "role": "user"}, {"id": "a1", "role": "assistant", "_herder_index": {"completionStatus": "in_progress"}}]);
        for (name, rows, doubted, reload) in [
            ("drawn, the end may be lost", &drawn, true, true),
            ("drawn, the first look: it may still be written", &drawn, false, false),
            ("the page's data has it", &known, true, false),
            ("no answer yet", &json!([{"id": "p1", "role": "user"}]), true, false),
        ] {
            let expected = if reload { AfterRead::Reload } else { AfterRead::Judge(rows.clone()) };
            assert_eq!(after_read(Some(rows.clone()), "p1", false, doubted), expected, "{name}");
        }
    }

    #[test]
    fn a_stuck_turn_is_looked_at_with_a_backoff_and_a_cap() {
        assert_eq!(book_look("chat-back", 10, 1_000), Some(0));
        assert_eq!(book_look("chat-back", 10, 60_000), None, "too soon");
        assert_eq!(book_look("chat-back", 10, 121_000), Some(1));
        assert_eq!(book_look("chat-back", 20, 122_000), Some(0), "the next turn starts anew");
        for (count, last, now, due) in [(0, 0, 0, true), (1, 0, 119_999, false), (1, 0, 120_000, true), (5, 0, 10_000_000, false)] {
            assert_eq!(look_due(count, last, now), due, "{count} {last} {now}");
        }
    }
}
