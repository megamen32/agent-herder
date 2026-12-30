//! When a session the watchdog looked at and could do nothing about is looked at again. A session that stays due (its look
//! ended without a new `due`: held, a question open, a blocking rule) was read again on every pass over the due sessions,
//! about once a minute each, for as long as it existed (live 23.12: ~30 old chats of one profile, ~20 reads a minute).
//! Fresh sessions (sent to within a day) keep the short pause; old ones, whose state will not change by itself, wait long.
use rusqlite::Connection;

/// The pause after a look of a session that was sent to within [`STALE_AFTER`] seconds: the floor of `poll_backoff`.
pub(super) const FRESH_PARK: u64 = crate::domain::poll_backoff::MIN_POLL;
/// Older than this since its last send, a session counts as old.
pub(super) const STALE_AFTER: u64 = 24 * 3600;
/// The pause after a look of an old session.
pub(super) const STALE_PARK: u64 = 30 * 60;

/// Pure: the next look of a session after a look that left nothing to do. `age` is the time since its last send, `None` when
/// unknown (then the short pause: nothing is slowed on a guess).
pub(super) fn park_until(now: u64, age: Option<u64>) -> u64 {
    match age {
        Some(age) if age >= STALE_AFTER => now.saturating_add(STALE_PARK),
        _ => now.saturating_add(FRESH_PARK),
    }
}

/// Pure: the session was last sent to a day ago or more. Such a chat gets no blind continuation and a look at most every
/// half an hour while its page cannot be read (its state will not change by itself). Unknown age is not old.
pub(super) fn stale(age: Option<u64>) -> bool {
    age.is_some_and(|age| age >= STALE_AFTER)
}

/// Seconds since the newest intent sent to `session`; `None` when there is none or its time cannot be read.
pub(super) fn last_sent_age(conn: &Connection, session: &str, now: u64) -> Option<u64> {
    let at: String = conn
        .query_row("SELECT MAX(updated_at) FROM intents WHERE target=?1", [session], |row| row.get::<_, Option<String>>(0))
        .ok()??;
    let sent = chrono::DateTime::parse_from_rfc3339(&at).ok()?.timestamp();
    Some(now.saturating_sub(u64::try_from(sent).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_a_fresh_or_unknown_session_keeps_the_short_pause_and_an_old_one_waits_long() {
        for (age, expected) in [
            (None, 1_000 + FRESH_PARK),
            (Some(0), 1_000 + FRESH_PARK),
            (Some(STALE_AFTER - 1), 1_000 + FRESH_PARK),
            (Some(STALE_AFTER), 1_000 + STALE_PARK),
            (Some(30 * STALE_AFTER), 1_000 + STALE_PARK),
        ] {
            assert_eq!(park_until(1_000, age), expected, "{age:?}");
        }
    }

    #[test]
    fn only_a_known_old_age_is_stale() {
        for (age, expected) in [(None, false), (Some(0), false), (Some(STALE_AFTER - 1), false), (Some(STALE_AFTER), true)] {
            assert_eq!(stale(age), expected, "{age:?}");
        }
    }

    #[test]
    fn the_age_comes_from_the_newest_intent_of_the_session() {
        let db = crate::store::unfenced_schema();
        db.execute_batch(
            "INSERT INTO intents SELECT 'a','a','p','s','a','','confirmed',NULL,'2026-12-01T00:00:00Z','2026-12-01T00:00:00Z','';
             INSERT INTO intents SELECT 'b','b','p','s','b','','confirmed',NULL,'2026-12-02T00:00:00Z','2026-12-02T00:00:00Z','';",
        )
        .unwrap();
        let day2 = chrono::DateTime::parse_from_rfc3339("2026-12-02T00:00:00Z").unwrap().timestamp() as u64;
        assert_eq!(last_sent_age(&db, "s", day2 + 90), Some(90));
        assert_eq!(last_sent_age(&db, "nobody", day2), None);
    }

    /// Asked for every due session on every look: the answer must cost one
    /// session, not the whole table (live 30.12: 7 % of all state.db reads).
    #[test]
    fn the_age_of_a_session_does_not_read_the_sends_of_the_others() {
        let db = crate::store::unfenced_schema();
        crate::application::scoped_stop::registration::index_receipts(&db).unwrap();
        db.execute_batch(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<20000)
             INSERT INTO intents SELECT 'old'||x,'old'||x,'p','t'||(x%100),'old'||x,'','confirmed',NULL,'2026-12-01T00:00:00Z','2026-12-01T00:00:00Z','' FROM n;
             INSERT INTO intents SELECT 'a','a','p','s','a','','confirmed',NULL,'2026-12-02T00:00:00Z','2026-12-02T00:00:00Z','';",
        )
        .unwrap();
        let day2 = chrono::DateTime::parse_from_rfc3339("2026-12-02T00:00:00Z").unwrap().timestamp() as u64;
        let steps = crate::store::count_steps(&db);
        assert_eq!(last_sent_age(&db, "s", day2 + 90), Some(90));
        let steps = steps.load(std::sync::atomic::Ordering::Relaxed);
        assert!(steps < 100, "the query took {steps} steps over the whole store");
    }

    /// The outer boundary: thirty old sessions that are always due, a tick every two seconds that takes at most four of them
    /// (the batch of the watchdog), each look parking its session: an hour is at most sixty looks, not thousands.
    #[test]
    fn thirty_old_sessions_get_at_most_sixty_looks_an_hour() {
        let mut due = vec![0u64; 30];
        let mut looks = 0;
        for tick in 0..1_800u64 {
            let now = tick * 2;
            let mut taken = 0;
            for session in due.iter_mut() {
                if *session <= now && taken < 4 {
                    taken += 1;
                    looks += 1;
                    *session = park_until(now, Some(3 * STALE_AFTER));
                }
            }
        }
        assert!(looks <= 60, "{looks} looks in an hour");
        assert!(looks >= 30, "every session is still looked at: {looks}");
    }
}
