//! The reads that follow the one read of a minute tick. A read takes what the open tab already holds and asks the
//! provider for nothing, so every chat the autopilot works through may be read in the same tick. With one read per
//! minute three parallel runs waited: live 25.12.2026 the leader answered at 04:30:32 and its correction went out at
//! 04:36:12, because the chat's own turn to be read came only then.
use super::{
    discovery::{is_absent, is_failed_read},
    pace::{Pace, attempt_stamps, may_read, stalest_first},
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

/// Pure: the next working chat to read in a tick that has read `read` chats since `started_ms`. The stalest allowed
/// one goes; `touched` chats (read, absent or failed in this tick) are not tried again. None before the first read:
/// that one is `pace::pick_read_skipping`'s.
pub fn next(listed: &[String], state: &Pace, now_ms: u64, active: &[String], touched: &[String], read: usize, started_ms: u64) -> Option<String> {
    if read == 0 || read >= PER_TICK || now_ms >= started_ms.saturating_add(BUDGET_MS) {
        return None;
    }
    stalest_first(listed, &attempt_stamps(state))
        .into_iter()
        .find(|chat| active.contains(chat) && !touched.contains(chat) && may_read(state, chat, now_ms, true))
}

#[cfg(test)]
#[path = "working_reads_tests.rs"]
mod tests;
