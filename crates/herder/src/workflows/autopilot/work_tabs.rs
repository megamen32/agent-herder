//! The tabs of the chats a run works through. The browser holds a limited number of tabs and herder closes its own
//! old ones to make room, while a sweep sees only open tabs: a work chat without its tab would never be read again.
//! So the chats are held from the tick that starts them, and a chat that lost its tab all the same is opened again.
use super::{ChatRecord, baseline::{Baseline, established}, session_edge};
use crate::auth::identity::ConnectionIdentity;
use crate::mcp::transport::ApplicationPort;

const MINUTE_MS: u64 = 60_000;
/// How long a new chat is held for its first read. Its first turn can run for many minutes; a chat nobody could
/// read for an hour is left alone, so an old chat is never opened again.
const FIRST_READ_MS: u64 = 3_600_000;

/// Pure: the chats to hold before a settle: the ones the account already works through and the ones settled now
/// (a settle can start a run and hand out its first question, which needs a tab, before the next tick).
pub fn held(working: &[String], read: &[String]) -> Vec<String> {
    let new = read.iter().filter(|chat| !working.contains(chat));
    working.iter().chain(new).cloned().collect()
}

/// Pure: the record a tick works on. One that was never saved is first seen now; a saved one keeps its time, and one
/// saved before the time was stored keeps none, so an old chat is never taken for a new one.
pub fn first_seen(record: ChatRecord, saved: bool, now_ms: u64) -> ChatRecord {
    if saved { record } else { ChatRecord { seen_ms: Some(now_ms), ..record } }
}

/// Pure: the chats still waiting for their first read, which may hold a new `/autopilot`: the listed ones without a
/// record, and the ones first seen within the last hour whose record has no established cursor. The chats of the
/// baseline were there before the autopilot and are not held.
pub fn awaiting_first_read(records: &[ChatRecord], listed: &[String], baseline: Option<&Baseline>, now_ms: u64) -> Vec<String> {
    let unread = |record: &&ChatRecord| {
        !established(record.cursor.as_deref()) && record.seen_ms.is_some_and(|seen| now_ms < seen.saturating_add(FIRST_READ_MS))
    };
    let known = |chat: &String| records.iter().any(|record| record.chat == *chat);
    let seen = records.iter().filter(unread).map(|record| &record.chat);
    seen.chain(listed.iter().filter(|chat| !known(chat)))
        .filter(|chat| !baseline.is_some_and(|baseline| baseline.chats.contains(chat)))
        .cloned()
        .collect()
}

/// Pure: the work chat to open again in this tick, one a minute. Several take turns, so one that cannot be opened
/// does not keep the others waiting. A failed account listing (None) is not evidence that a tab was closed.
pub fn lost(working: &[String], listed: &[Option<String>], now_ms: u64) -> Option<String> {
    if listed.iter().any(Option::is_none) {
        return None;
    }
    let lost: Vec<&String> = working.iter().filter(|chat| !listed.iter().flatten().any(|open| open == *chat)).collect();
    let turn = (now_ms / MINUTE_MS) as usize;
    (!lost.is_empty()).then(|| lost[turn % lost.len()].clone())
}

/// Pure: the chats to settle without a read: the ones that wait for their turn, then the work chats that were not
/// settled in this tick (their tab is closed or their read failed). Each chat once.
pub fn unread(waiting: &[String], working: &[String], settled: &[String]) -> Vec<String> {
    let closed = working.iter().filter(|chat| !waiting.contains(chat));
    waiting.iter().chain(closed).filter(|chat| !settled.contains(chat)).cloned().collect()
}

/// Effect: reads the chat through the owner's session, which opens a tab for it; the tab of a held chat stays open.
/// The next tick finds it. The owner can also answer from what it holds, so an answer does not prove a tab. A failure is a warning and the next tick tries again.
pub async fn open_again(port: &dyn ApplicationPort, identity: &ConnectionIdentity, instance: &str, chat: &str) -> String {
    let read = match session_edge::session_of_chat(port, identity, instance, chat).await {
        Ok(session) => session_edge::answer_of(port.call(identity, session_edge::messages_request(&session, None)).await.as_ref()),
        Err(reason) => return format!("chat {chat}: its tab is closed and its session was not found: {reason}"),
    };
    match read["code"].as_str() {
        None => format!("chat {chat}: its tab is closed; the chat was read through its session"),
        Some(code) => format!("chat {chat}: its tab is closed and was not opened again ({code}); tried again on a later minute"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chats(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    #[test]
    fn autopilot_work_tabs_hold_the_chat_from_the_tick_that_starts_it() {
        for (working, read, expected) in [
            (&[][..], &["new"][..], &["new"][..]),
            (&["old"], &["new"], &["old", "new"]),
            (&["old"], &["old"], &["old"]),
            (&["old"], &[], &["old"]),
        ] {
            assert_eq!(held(&chats(working), &chats(read)), chats(expected), "{working:?} {read:?}");
        }
    }

    #[test]
    fn autopilot_work_tabs_stamp_only_a_record_that_was_never_saved() {
        for (saved, seen_ms, expected) in [(false, None, Some(9)), (true, Some(5), Some(5)), (true, None, None)] {
            let record = ChatRecord { seen_ms, ..ChatRecord::new("p", "a") };
            assert_eq!(first_seen(record, saved, 9).seen_ms, expected, "{saved} {seen_ms:?}");
        }
    }

    #[test]
    fn autopilot_work_tabs_wait_for_the_first_read_of_a_new_chat_for_an_hour() {
        let record = |cursor: Option<&str>, seen_ms| ChatRecord { cursor: cursor.map(str::to_owned), seen_ms, ..ChatRecord::new("p", "a") };
        let old = Baseline { at_ms: 0, chats: chats(&["a", "b"]) };
        let hour = FIRST_READ_MS;
        for (name, records, listed, baseline, now, expected) in [
            ("just seen, tab closed", vec![record(None, Some(5))], &[][..], None, 6, &["a"][..]),
            ("the first read was cut short", vec![record(Some(""), Some(5))], &[], None, 6, &["a"]),
            ("read", vec![record(Some("m1"), Some(5))], &["a"], None, 6, &[]),
            ("the hour is over", vec![record(None, Some(5))], &["a"], None, 5 + hour, &[]),
            ("a record without the time", vec![record(None, None)], &["a"], None, 6, &[]),
            ("listed for the first time", vec![], &["b"], None, 6, &["b"]),
            ("there before the autopilot", vec![record(None, Some(5))], &["b"], Some(&old), 6, &[]),
        ] {
            assert_eq!(awaiting_first_read(&records, &chats(listed), baseline, now), chats(expected), "{name}");
        }
    }

    #[test]
    fn autopilot_work_tabs_open_one_lost_chat_a_minute_in_turn() {
        let working = chats(&["a", "b", "c"]);
        let listed = [Some("b".to_owned()), Some("other".to_owned())];
        assert_eq!(lost(&working, &[None], 0), None);
        assert_eq!(lost(&working, &[], 0).as_deref(), Some("a"));
        assert_eq!(lost(&working, &listed, 0).as_deref(), Some("a"));
        assert_eq!(lost(&working, &listed, 59_999).as_deref(), Some("a"));
        assert_eq!(lost(&working, &listed, 60_000).as_deref(), Some("c"));
        assert_eq!(lost(&chats(&["b"]), &listed, 0), None);
        assert_eq!(lost(&[], &listed, 0), None);
    }

    #[test]
    fn autopilot_work_tabs_settle_the_unread_chats_once() {
        for (waiting, working, settled, expected) in [
            (&["w"][..], &[][..], &[][..], &["w"][..]),
            (&[], &["closed"], &[], &["closed"]),
            (&["w"], &["w", "closed"], &[], &["w", "closed"]),
            (&["w"], &["read", "closed"], &["read"], &["w", "closed"]),
            (&[], &["read"], &["read"], &[]),
        ] {
            assert_eq!(unread(&chats(waiting), &chats(working), &chats(settled)), chats(expected), "{waiting:?} {working:?} {settled:?}");
        }
    }
}
