//! When a stop that a child did not confirm is asked for again. Each try writes
//! the job store and calls the child's adapter, and a child that is gone never
//! confirms, so the tries grow rarer, but they never end.

use serde_json::Value;

/// Tries at the pace of the tick; most children confirm within them.
const AT_ONCE: u64 = 5;
const LONGEST_MS: u64 = 5 * 60_000;

/// The pause after the `tries`-th try.
fn pause_ms(tries: u64) -> u64 {
    match tries.checked_sub(AT_ONCE) {
        None => 0,
        Some(more) => (1000_u64 << more.min(20)).min(LONGEST_MS),
    }
}

/// Whether the cancellation of a run is to be tried now, by its events.
pub(super) fn is_due(metadata: Option<&Value>, now_ms: u64) -> bool {
    let events = metadata.and_then(|metadata| metadata["events"].as_array()).into_iter().flatten();
    let mut open = events.filter(|event| event["kind"] == "cancel" && event["outcome"] != "confirmed").peekable();
    open.peek().is_none()
        || open.any(|event| {
            let tried_at = event["tried_at_ms"].as_u64().unwrap_or(0);
            // A clock set back must not hold the cancellation.
            now_ms < tried_at || now_ms - tried_at >= pause_ms(event["tries"].as_u64().unwrap_or(0))
        })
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
    fn table_when_a_cancellation_is_due() {
        let cancel = |outcome: &str, tries: u64| json!({"kind":"cancel","outcome":outcome,"tries":tries,"tried_at_ms":10_000});
        let cases = [
            ("nothing tried", json!([]), 10_000, true),
            ("another event", json!([{"kind":"provider"}]), 10_000, true),
            ("from an older herder", json!([{"kind":"cancel","outcome":"accepted"}]), 10_000, true),
            ("first tries", json!([cancel("accepted", 4)]), 10_000, true),
            ("in the pause", json!([cancel("accepted", 6)]), 11_999, false),
            ("after it", json!([cancel("accepted", 6)]), 12_000, true),
            ("one of two", json!([cancel("failed", 9), cancel("accepted", 1)]), 10_001, true),
            ("only the open one counts", json!([cancel("confirmed", 1), cancel("accepted", 9)]), 10_001, false),
            ("all confirmed", json!([cancel("confirmed", 9)]), 10_001, true),
            ("clock set back", json!([cancel("accepted", 9)]), 9_000, true),
        ];
        for (name, events, now, due) in cases {
            assert_eq!(is_due(Some(&json!({"events": events})), now), due, "{name}");
        }
        assert!(is_due(None, 0));
    }

    #[test]
    fn a_try_is_counted_in_the_event() {
        let mut event = json!({"kind":"cancel"});
        count_try(&mut event, 7);
        count_try(&mut event, 9);
        assert_eq!(event, json!({"kind":"cancel","tries":2,"tried_at_ms":9}));
    }
}
