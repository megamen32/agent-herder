//! How soon a child on another instance is asked again. The pace lives in memory
//! only: every save rewrites the whole job file, and after a restart a child is
//! simply asked at once.

use super::*;

const REMOTE_POLL_MAX_MS: u64 = 30_000;
/// Paces of asks that ended are forgotten after this time.
const FORGET_MS: u64 = 10 * 60_000;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RemotePace {
    /// The turn this pace belongs to: a corrected or repeated ask begins anew.
    turn: (String, Option<String>),
    activity: Option<String>,
    pause_ms: u64,
    next_ms: u64,
    pub(crate) cursor_refused: bool,
}

impl RemotePace {
    /// What is known about this turn; another turn begins anew.
    pub(crate) fn of(known: Option<&Self>, session_ref: &str, turn_id: Option<&str>) -> Self {
        let turn = (session_ref.to_owned(), turn_id.map(str::to_owned));
        known.filter(|known| known.turn == turn).cloned().unwrap_or(Self { turn, ..Self::default() })
    }

    pub(crate) fn is_due(&self, now_ms: u64) -> bool {
        self.next_ms <= now_ms
    }

    /// After a poll: a silent child is asked ever less often, one that moved at
    /// the usual pace. A failed read keeps its own retry time, so it holds nothing back.
    pub(crate) fn after(self, activity: Option<&str>, cursor_refused: bool, failed: bool, now_ms: u64) -> Self {
        let pause_ms = pause_ms(self.pause_ms, activity != self.activity.as_deref());
        Self {
            activity: activity.map(str::to_owned),
            pause_ms,
            next_ms: if failed { 0 } else { now_ms.saturating_add(pause_ms) },
            cursor_refused: self.cursor_refused || cursor_refused,
            ..self
        }
    }
}

fn pause_ms(previous_ms: u64, activity_changed: bool) -> u64 {
    if activity_changed || previous_ms < REMOTE_POLL_MS {
        REMOTE_POLL_MS
    } else {
        previous_ms.saturating_mul(2).min(REMOTE_POLL_MAX_MS)
    }
}

/// Keeps `pace` under `key` and drops what was not polled for a long time.
pub(crate) fn keep_pace(paces: &mut BTreeMap<String, (u64, RemotePace)>, key: &str, pace: RemotePace, now_ms: u64) {
    paces.retain(|_, (seen_ms, _)| now_ms.saturating_sub(*seen_ms) < FORGET_MS);
    paces.insert(key.to_owned(), (now_ms, pace));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_silent_child_is_asked_ever_less_often_and_a_moving_one_at_the_usual_pace() {
        let mut pace = RemotePace::of(None, "child", Some("turn-1"));
        assert!(pace.is_due(0), "a new ask is polled at once");
        let mut now = 0;
        for (activity, pause) in [("a", 5_000), ("a", 10_000), ("a", 20_000), ("a", 30_000), ("a", 30_000), ("b", 5_000)] {
            pace = pace.after(Some(activity), false, false, now);
            assert!(!pace.is_due(now + pause - 1) && pace.is_due(now + pause), "{activity} {pause}");
            now += pause;
        }
        assert!(pace.after(None, false, true, now).is_due(now), "a failed read has its own retry time");
    }

    #[test]
    fn a_refused_cursor_is_remembered_for_the_turn_only() {
        let pace = RemotePace::of(None, "child", Some("turn-1")).after(Some("a"), true, false, 0);
        let pace = pace.after(Some("a"), false, false, 5_000);
        assert_eq!(RemotePace::of(Some(&pace), "child", Some("turn-1")), pace);
        assert!(pace.cursor_refused);
        for (session, turn) in [("child", Some("turn-2")), ("child", None), ("other", Some("turn-1"))] {
            let other = RemotePace::of(Some(&pace), session, turn);
            assert!(!other.cursor_refused && other.is_due(0), "{session} {turn:?}");
        }
    }

    #[test]
    fn paces_of_ended_asks_are_forgotten() {
        let mut paces = BTreeMap::new();
        keep_pace(&mut paces, "old", RemotePace::default(), 0);
        keep_pace(&mut paces, "new", RemotePace::default(), FORGET_MS - 1);
        assert_eq!(paces.len(), 2);
        keep_pace(&mut paces, "new", RemotePace::default(), FORGET_MS);
        assert_eq!(paces.into_keys().collect::<Vec<_>>(), ["new"]);
    }
}
