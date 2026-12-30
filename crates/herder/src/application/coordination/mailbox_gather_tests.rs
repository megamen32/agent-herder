//! When gathered letters about items go: ten minutes after the first of them,
//! at once into a turn that runs anyway, and the same after a restart, since
//! the topic file alone says what waits.

use super::*;
use crate::application::coordination::channel::{due_wakes, fold};
use serde_json::json;

const NOW: i64 = 1_798_535_760_000;
const MINUTE: i64 = MINUTE_MS;

fn at(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).unwrap().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn topic(letters: usize) -> String {
    let join = r#"{"type":"join","from":"b","session":"s-1"}"#.to_owned();
    let letter = |n: usize| {
        let written = NOW + i64::try_from(n).unwrap() * MINUTE;
        json!({"from": "a", "text": format!("item i{n}"), "to": ["b"], "tag": "important",
            "about": {"item": format!("i{n}")}, "at": at(written)}).to_string()
    };
    std::iter::once(join).chain((0..letters).map(letter)).collect::<Vec<_>>().join("\n")
}

fn gathered(since: i64) -> Waits {
    Waits { since_ms: since, news: true, gathered_ms: Some(since) }
}

#[test]
fn gathered_letters_go_ten_minutes_after_the_first() {
    let cooling = Cooling::default();
    let idle = json!({"status": "idle", "lastActivityAt": NOW});
    let running = json!({"status": "running"});
    // (status, minutes since the first letter, held)
    for (status, minutes, held) in [
        (Some(&idle), 0, true),
        (Some(&idle), 9, true),
        (Some(&idle), 10, false),
        (None, 9, true),
        (None, 10, false),
        (Some(&running), 0, false),
    ] {
        assert_eq!(cooling.holds(status, gathered(NOW), NOW + minutes * MINUTE), held, "{status:?} {minutes}");
    }
    let plain = Waits { since_ms: NOW, news: true, gathered_ms: None };
    assert!(cooling.holds(Some(&idle), plain, NOW + 60 * MINUTE), "a report alone still waits for a turn");
}

#[test]
fn the_wait_is_one_setting() {
    let (cooling, warnings) = parse(&json!({"gather_minutes": 3}));
    assert!(warnings.is_empty());
    assert!(cooling.holds(None, gathered(NOW), NOW + 2 * MINUTE));
    assert!(!cooling.holds(None, gathered(NOW), NOW + 3 * MINUTE));
    let (at_once, _) = parse(&json!({"gather_minutes": 0}));
    assert!(!at_once.holds(None, gathered(NOW), NOW), "0 gathers nothing");
    let (_, warnings) = parse(&json!({"gather_minutes": "ten"}));
    assert_eq!(warnings, ["mail.gather_minutes must be a number of minutes; the default stays"]);
}

/// The waker is restarted between the letters: it reads the same file again
/// and still owes one wake with all seven, at the same moment.
#[test]
fn a_restart_loses_no_waiting_letter() {
    let cooling = Cooling::default();
    let file = topic(7);
    let before = due_wakes(&fold(&file), NOW + 6 * MINUTE);
    let waits = before[0].waits.unwrap();
    assert!(cooling.holds(None, waits, NOW + 6 * MINUTE));
    // Restart: nothing but the file is left.
    let after = due_wakes(&fold(&file), NOW + 10 * MINUTE);
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].letters.len(), 7);
    assert_eq!(after[0].waits, Some(waits));
    assert!(!cooling.holds(None, waits, NOW + 10 * MINUTE), "one wake carries all seven");
}

#[test]
fn a_held_gathered_wake_is_asked_about_again_soon() {
    assert_eq!(recheck_ms(&gathered(NOW)), GATHER_RECHECK_MS);
    assert_eq!(recheck_ms(&Waits { since_ms: NOW, news: true, gathered_ms: None }), RECHECK_MS);
    assert!(GATHER_RECHECK_MS < GATHER_MINUTES * MINUTE);
}
