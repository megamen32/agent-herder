//! When a stop that a child did not confirm is asked for again. Each try writes
//! the job store and calls the child's adapter, and a child that is gone never
//! confirms, so the tries grow rarer and end after about a day.

use serde_json::Value;

/// Tries at the pace of the tick; most children confirm within them.
const AT_ONCE: u64 = 5;
const LONGEST_MS: u64 = 5 * 60_000;
/// About a day at the longest pause.
const LAST_TRY: u64 = 300;

/// The pause after the `tries`-th try.
fn pause_ms(tries: u64) -> u64 {
    match tries.checked_sub(AT_ONCE) {
        None => 0,
        Some(more) => (1000_u64 << more.min(20)).min(LONGEST_MS),
    }
}

/// Whether a child is to be asked to stop now, by the events of its run.
pub(super) fn is_due(metadata: Option<&Value>, child: &str, now_ms: u64) -> bool {
    let events = metadata.and_then(|metadata| metadata["events"].as_array()).into_iter().flatten();
    let tried = events.into_iter().find(|event| event["kind"] == "cancel" && event["key"] == child);
    tried.filter(|event| event["outcome"] != "confirmed").is_none_or(|event| {
        let tried_at = event["tried_at_ms"].as_u64().unwrap_or(0);
        // A clock set back must not hold the cancellation.
        now_ms < tried_at || now_ms - tried_at >= pause_ms(event["tries"].as_u64().unwrap_or(0))
    })
}

/// Whether nobody will confirm this stop any more. The run may end then: a run that
/// waits for ever keeps its whole journal in the job store and shows work that is over.
pub(super) fn given_up(event: &Value) -> bool {
    event["tries"].as_u64().is_some_and(|tries| tries >= LAST_TRY)
}

/// Counts one more try in the event of a child.
pub(super) fn count_try(event: &mut Value, now_ms: u64) {
    event["tries"] = (event["tries"].as_u64().unwrap_or(0) + 1).into();
    event["tried_at_ms"] = now_ms.into();
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn table_unconfirmed_stops_are_asked_for_ever_more_rarely() {
        let cases = [(0, 0), (4, 0), (5, 1000), (6, 2000), (10, 32_000), (14, LONGEST_MS), (5000, LONGEST_MS)];
        for (tries, pause) in cases {
            assert_eq!(pause_ms(tries), pause, "{tries}");
        }
    }

    #[test]
    fn table_when_a_child_is_asked_again() {
        let cancel = |key: &str, outcome: &str, tries: u64| json!({"kind":"cancel","key":key,"outcome":outcome,"tries":tries,"tried_at_ms":10_000});
        let cases = [
            ("nothing tried", json!([]), 10_000, true),
            ("another event", json!([{"kind":"provider","key":"a"}]), 10_000, true),
            ("from an older herder", json!([{"kind":"cancel","key":"a","outcome":"accepted"}]), 10_000, true),
            ("first tries", json!([cancel("a", "accepted", 4)]), 10_000, true),
            ("in the pause", json!([cancel("a", "accepted", 6)]), 11_999, false),
            ("after it", json!([cancel("a", "accepted", 6)]), 12_000, true),
            ("only another child is in its pause", json!([cancel("b", "accepted", 9)]), 10_001, true),
            ("confirmed", json!([cancel("a", "confirmed", 9)]), 10_001, true),
            ("clock set back", json!([cancel("a", "accepted", 9)]), 9_000, true),
        ];
        for (name, events, now, due) in cases {
            assert_eq!(is_due(Some(&json!({"events": events})), "a", now), due, "{name}");
        }
        assert!(is_due(None, "a", 0));
    }

    #[test]
    fn table_when_the_tries_end() {
        for (event, over) in [(json!({}), false), (json!({"tries":299}), false), (json!({"tries":300}), true), (json!({"tries":660}), true)] {
            assert_eq!(given_up(&event), over, "{event}");
        }
        let day: u64 = (0..LAST_TRY).map(pause_ms).sum();
        assert!((20..28).contains(&(day / 3_600_000)), "{day} ms");
    }

    #[test]
    fn a_try_is_counted_in_the_event() {
        let mut event = json!({"kind":"cancel"});
        count_try(&mut event, 7);
        count_try(&mut event, 9);
        assert_eq!(event, json!({"kind":"cancel","tries":2,"tried_at_ms":9}));
    }
}
