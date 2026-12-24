//! The tabs of the chats a run works through. The browser holds a limited number of tabs and herder closes its own
//! old ones to make room, while a sweep sees only open tabs: a work chat without its tab would never be read again.
//! So the chats are held from the tick that starts them, and a chat that lost its tab all the same is opened again.
use super::session_edge;
use crate::auth::identity::ConnectionIdentity;
use crate::mcp::transport::ApplicationPort;

const MINUTE_MS: u64 = 60_000;

/// Pure: the chats to hold before a settle: the ones the account already works through and the ones settled now
/// (a settle can start a run and hand out its first question, which needs a tab, before the next tick).
pub fn held(working: &[String], read: &[String]) -> Vec<String> {
    let new = read.iter().filter(|chat| !working.contains(chat));
    working.iter().chain(new).cloned().collect()
}

/// Pure: the work chat to open again in this tick, one a minute. Several take turns, so one that cannot be opened
/// does not keep the others waiting.
pub fn lost(working: &[String], listed: &[Option<String>], now_ms: u64) -> Option<String> {
    let lost: Vec<&String> = working.iter().filter(|chat| !listed.iter().flatten().any(|open| open == *chat)).collect();
    let turn = (now_ms / MINUTE_MS) as usize;
    (!lost.is_empty()).then(|| lost[turn % lost.len()].clone())
}

/// Effect: reads the chat through the owner's session, which opens a tab for it; the tab of a held chat stays open.
/// The next tick finds it. A failure is a warning and the next tick tries again.
pub async fn open_again(port: &dyn ApplicationPort, identity: &ConnectionIdentity, instance: &str, chat: &str) -> String {
    let read = match session_edge::session_of_chat(port, identity, instance, chat).await {
        Ok(session) => session_edge::answer_of(port.call(identity, session_edge::messages_request(&session, None)).await.as_ref()),
        Err(reason) => return format!("chat {chat}: its tab is closed and its session was not found: {reason}"),
    };
    match read["code"].as_str() {
        None => format!("chat {chat}: its tab was closed; opened again"),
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
    fn autopilot_work_tabs_open_one_lost_chat_a_minute_in_turn() {
        let working = chats(&["a", "b", "c"]);
        let listed = [None, Some("b".to_owned()), Some("other".to_owned())];
        assert_eq!(lost(&working, &listed, 0).as_deref(), Some("a"));
        assert_eq!(lost(&working, &listed, 59_999).as_deref(), Some("a"));
        assert_eq!(lost(&working, &listed, 60_000).as_deref(), Some("c"));
        assert_eq!(lost(&chats(&["b"]), &listed, 0), None);
        assert_eq!(lost(&[], &listed, 0), None);
    }
}
