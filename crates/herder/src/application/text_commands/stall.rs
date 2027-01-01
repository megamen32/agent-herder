//! A chat whose turn waits on the same last message for too long: the page's own copy of the chat may get no new turns
//! until its tab is loaded again (and the event that tells of the answer may be lost). The tab is loaded again, first after
//! `first_s`, then each time after twice as long as before. When herder asks for the missing answer: `nudge`.

/// The first reload comes this long after the wait began, in seconds (`AGENT_HERDER_TEXT_RUN_STALL_S`).
pub const FIRST_S: u64 = 60;

/// Pure: a reload is due, `since_s` seconds after the wait began or after the last reload, `reloads` of them made so far.
pub fn reload_due(first_s: u64, reloads: u32, since_s: u64) -> bool {
    since_s >= first_s.max(1).saturating_mul(1u64 << reloads.min(20))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_the_reloads_of_a_waiting_chat_come_ever_more_rarely() {
        for (first, reloads, since, due) in [
            (60, 0, 0, false),
            (60, 0, 59, false),
            (60, 0, 60, true),
            (60, 1, 60, false),
            (60, 1, 119, false),
            (60, 1, 120, true),
            (60, 2, 239, false),
            (60, 2, 240, true),
            (60, 40, 62_914_559, false), // the pause stops growing at 2^20 times the first
            (60, 40, 62_914_560, true),
            (5, 0, 5, true),
            (0, 0, 0, false),
            (0, 0, 1, true),
        ] {
            assert_eq!(reload_due(first, reloads, since), due, "first={first} reloads={reloads} since={since}");
        }
    }
}
