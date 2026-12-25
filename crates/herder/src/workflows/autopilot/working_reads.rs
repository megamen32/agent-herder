//! The reads that follow the one read of a minute tick. A read takes what the open tab already holds and asks the
//! provider for nothing, so several chats may be read in the same tick, those the autopilot works through first. With one read per
//! minute three parallel runs waited: live 25.12.2026 the leader answered at 04:30:32 and its correction went out at
//! 04:36:12, because the chat's own turn to be read came only then. The same day `/autopilot` sent in a known idle chat was never
//! seen: idle chats had one read per five minutes, and the tab was closed first.
use super::{
    discovery::{is_absent, is_failed_read},
    pace::{Pace, attempt_stamps, may_read, only_failed, stalest_first},
};
use crate::adapters::chatgpt::passive::{ConversationSnapshot, PassiveError};

/// Chats read in one tick at most, the first read included.
pub const PER_TICK: usize = 5;
/// No further read starts this long after the first one: a slow bridge must not hold the next minute's sweep.
pub const BUDGET_MS: u64 = 30_000;

/// What a chat read means for the rest of its tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum After {
    /// No page was reached (no tab, or a dead one): the chat is not stamped as read, and another one is tried in its place.
    NotRead,
    /// The chat was read: the chats of open runs may follow.
    Read,
    /// The provider or the account refused: the chat counts as read, and the tick reads nothing more.
    Stop,
}

/// Pure: what the outcome of one chat read means for the rest of the tick.
pub fn after(result: &Result<Option<ConversationSnapshot>, PassiveError>) -> After {
    if is_absent(result) || is_failed_read(result) {
        After::NotRead
    } else if result.is_ok() {
        After::Read
    } else {
        After::Stop
    }
}

/// Pure: the next chat to read in a tick that has read `read` chats since `started_ms`: the stalest allowed working
/// chat, and after them the stalest allowed idle one, so a command sent in a chat herder has already read is seen in
/// minutes, not after every other open chat had its turn. `touched` chats (read, absent or failed in this tick) are not
/// tried again. An idle chat whose every read failed may carry an unseen command, so one such chat per tick goes before
/// the idle ones: the first read alone would starve it, since newly opened tabs always win that one. None before the first
/// read: that one is `pace::pick_read_skipping`'s.
pub fn next(listed: &[String], state: &Pace, now_ms: u64, active: &[String], touched: &[String], read: usize, started_ms: u64) -> Option<String> {
    if read == 0 || read >= PER_TICK || now_ms >= started_ms.saturating_add(BUDGET_MS) {
        return None;
    }
    let (working, idle): (Vec<String>, Vec<String>) = stalest_first(listed, &attempt_stamps(state))
        .into_iter()
        .filter(|chat| !touched.contains(chat) && may_read(state, chat, now_ms, active.contains(chat)))
        .partition(|chat| active.contains(chat));
    let (retry, idle): (Vec<String>, Vec<String>) = idle.into_iter().partition(|chat| only_failed(state, chat));
    let retried = touched.iter().any(|chat| only_failed(state, chat));
    working.into_iter().chain(retry.into_iter().filter(|_| !retried)).chain(idle).next()
}

#[cfg(test)]
#[path = "working_reads_tests.rs"]
mod tests;
