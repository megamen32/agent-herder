use super::{Digest, Sha256, State, hex};
use serde_json::Value;

/// One admitted read attempt at the existing native observation boundary.
pub(super) fn observe(control: &dyn crate::application::scoped_stop::mcp_stop::BrowserInputInterrupt,
    address: &crate::domain::address::SessionAddress) -> Option<Value> {
    crate::application::read_census::record_internal(crate::application::read_census::InternalOrigin::WatchdogObserve);
    control.watchdog_observe(address)
}

// Keep the sample for diagnosis, never use it as proof for an interrupt.
pub(super) fn unbound(s: &mut State, v: Option<&Value>, now: u64) -> bool {
    let Some(v) = v.filter(|v| v["status"] == "running" && s.pending.is_none()) else {
        return false;
    };
    let Some(text) = v["assistant"].as_str() else {
        return false;
    };
    s.unbound = Some((now, hex(&Sha256::digest(text.as_bytes()))));
    s.interrupted_sample = true;
    true
}

/// Pause the failing read asked for (rate limit, profile cooldown), when it said so.
pub(super) fn retry_hint(v: Option<&Value>) -> Option<u64> {
    let v = v?;
    [&v["retry_after_ms"], &v["retryAfterMs"], &v["error"]["data"]["retry_after_ms"]]
        .into_iter()
        .find_map(Value::as_u64)
}

/// Far enough that only a send wakes the session.
pub(super) const UNTIL_SENT: u64 = 30 * 24 * 3600;

/// Edge of the unreadable-sample path: the next look, with the one diagnostic line when the
/// provider asked for a pause. A rate limit skips the tick; it is never an error.
pub(super) fn skip_until(s: &State, session: &str, reason: Reason, observation: Option<&Value>, enabled: bool, now: u64, interval: u64) -> u64 {
    // A chat with no mounted tab and no callback waiting is not looked at again until something is sent to it
    // (`candidates::WOKEN` makes it due at once then): the registry decides, no runner call (live 24.12: ~40 chats every 2 minutes).
    if reason == Reason::NoTab && s.pending.is_none() {
        return now.saturating_add(UNTIL_SENT);
    }
    let hint = retry_hint(observation);
    let due = retry(s, reason, hint, enabled, now, interval);
    if let Some(ms) = hint {
        crate::application::log_queue::line(format!("{}", rate_limit_note(session, ms, due.saturating_sub(now))));
    }
    due
}

/// One line per skipped tick while the provider asks for a pause; never an error.
pub(super) fn rate_limit_note(session: &str, asked_ms: u64, wait_secs: u64) -> String {
    let suffix = session
        .get(session.len().saturating_sub(8)..)
        .filter(|s| s.bytes().all(|b| b.is_ascii_hexdigit()))
        .unwrap_or("redacted");
    format!("INFO stall watchdog: session=…{suffix} rate_limited asked_ms={asked_ms} next_look_in_secs={wait_secs}")
}

pub(super) fn miss(reason: Reason) -> crate::domain::poll_backoff::Miss {
    use crate::domain::poll_backoff::Miss;
    match reason {
        Reason::NoTab => Miss::Unmounted,
        Reason::ReadFailed => Miss::ReadFailed,
        _ => Miss::Other,
    }
}

pub(super) fn retry(s: &State, reason: Reason, hint: Option<u64>, enabled: bool, now: u64, interval: u64) -> u64 {
    let due = crate::domain::poll_backoff::next_poll(miss(reason), enabled, now, interval, s.failures, hint);
    if s.unbound.as_ref().is_some_and(|(at, _)| *at == now) {
        due.min(now.saturating_add(interval.max(crate::domain::poll_backoff::MIN_POLL)))
    } else {
        due
    }
}

#[test]
fn unbound_never_authorizes_a_stop() {
    use super::{Action, advance};
    let mut s = advance(State::default(), 1, Some("old"), 60, 60).0;
    s.attempts = 3;
    s.escalated = true;
    s.failures = 2;
    let v = serde_json::json!({"status":"running","assistant":""});
    assert!(unbound(&mut s, Some(&v), 10));
    assert_eq!(s.unbound.as_ref().unwrap().0, 10);
    assert_eq!(s.failures, 2);
    assert_eq!(retry(&s, Reason::MissingText, None, false, 10, 60), 70);
    // Never sooner than the floor, however short the old ramp was.
    assert_eq!(retry(&s, Reason::MissingText, None, true, 10, 1800), 70);
    let (unchanged, action) = advance(s.clone(), 70, Some("old"), 60, 60);
    assert_eq!(action, Action::TakeSnapshot);
    assert!(unchanged.escalated && unchanged.attempts == 3);
    assert_eq!(advance(s, 70, Some(""), 60, 60).0.attempts, 0);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Reason {
    Bound,
    NoObservation,
    CacheMiss,
    NoTab,
    ReadFailed,
    MissingReceipt,
    MissingInput,
    InputMismatch,
    StatusNotWorking,
    MissingText,
}

pub(super) fn classify(v: Option<&Value>, expected: Option<&str>) -> Reason {
    use Reason::*;
    let Some(v) = v else { return NoObservation };
    match v["cacheMiss"].as_str() {
        Some("no_mounted_tab") => return NoTab,
        Some("read_failed") => return ReadFailed,
        Some(_) => return CacheMiss,
        None => (),
    }
    if !matches!(v["status"].as_str(), Some("running" | "idle")) {
        return StatusNotWorking;
    }
    let Some(id) = expected else {
        return MissingReceipt;
    };
    let Some(input) = v["input"].as_str() else {
        return MissingInput;
    };
    if input != id {
        return InputMismatch;
    }
    if v["status"] == "running" && !v["assistant"].is_string() {
        return MissingText;
    }
    Bound
}

pub(super) fn diagnostic(session: &str, reason: Reason, unbound: bool) -> String {
    use Reason::*;
    let code = match reason {
        Bound => "bound",
        NoObservation => "no_observation",
        CacheMiss => "cache_miss",
        NoTab => "no_mounted_tab",
        ReadFailed => "read_failed",
        MissingReceipt => "missing_receipt",
        MissingInput => "missing_input",
        InputMismatch => "input_mismatch",
        StatusNotWorking => "status_not_working",
        MissingText => "missing_text",
    };
    let suffix = session
        .get(session.len().saturating_sub(8)..)
        .filter(|s| s.bytes().all(|b| b.is_ascii_hexdigit()))
        .unwrap_or("redacted");
    let (level, kind) = if unbound {
        ("INFO", "unbound")
    } else {
        ("WARN", "skipped")
    };
    format!("{level} stall watchdog: session=…{suffix} reason={code} snapshot={kind}")
}

#[test]
fn reasons_do_not_log_content_or_receipts() {
    use serde_json::json;
    for (v, reason) in [
        (None, "no_observation"),
        (Some(json!({"cacheMiss":"snapshot"})), "cache_miss"),
        (
            Some(json!({"status":"running","input":"other","assistant":"private"})),
            "input_mismatch",
        ),
        (
            Some(json!({"status":"unknown","input":"secret"})),
            "status_not_working",
        ),
    ] {
        let line = diagnostic(
            "session:00000000deadbeef",
            classify(v.as_ref(), Some("secret")),
            false,
        );
        assert_eq!(
            line,
            format!("WARN stall watchdog: session=…deadbeef reason={reason} snapshot=skipped")
        );
    }
}

#[test]
fn unmounted_and_failed_reads_back_off_and_obey_the_provider() {
    let mut s = State::default();
    s.failures = 3;
    assert_eq!(retry(&s, Reason::NoTab, None, true, 1000, 1800), 1240);
    assert_eq!(retry(&s, Reason::ReadFailed, None, true, 1000, 1800), 1240);
    assert_eq!(retry(&s, Reason::ReadFailed, Some(600_000), true, 1000, 1800), 1600);
    s.failures = 40;
    assert_eq!(retry(&s, Reason::NoTab, None, true, 1000, 1800), 2800);
    assert_eq!(retry(&s, Reason::ReadFailed, None, true, 1000, 1800), 1300);
}

#[test]
fn rate_limit_hint_is_read_from_the_observation() {
    use serde_json::json;
    for v in [
        json!({"cacheMiss":"read_failed","retry_after_ms":4000}),
        json!({"cacheMiss":"read_failed","retryAfterMs":4000}),
        json!({"error":{"data":{"retry_after_ms":4000}}}),
    ] {
        assert_eq!(retry_hint(Some(&v)), Some(4000));
    }
    assert_eq!(retry_hint(Some(&json!({"status":"idle"}))), None);
    assert_eq!(retry_hint(None), None);
}

#[test]
fn rate_limit_note_names_no_content() {
    assert_eq!(
        rate_limit_note("chatgpt::abc12345", 4000, 60),
        "INFO stall watchdog: session=…abc12345 rate_limited asked_ms=4000 next_look_in_secs=60"
    );
    assert!(rate_limit_note("secret-token", 1, 2).contains("redacted"));
}

#[test]
fn a_chat_with_no_tab_and_no_callback_waits_for_a_send_and_one_with_a_callback_keeps_backing_off() {
    let mut s = State::default();
    assert_eq!(skip_until(&s, "x", Reason::NoTab, None, true, 1000, 1800), 1000 + UNTIL_SENT);
    assert_eq!(skip_until(&s, "x", Reason::ReadFailed, None, true, 1000, 1800), retry(&s, Reason::ReadFailed, None, true, 1000, 1800));
    s.pending = Some("k".into());
    assert_eq!(skip_until(&s, "x", Reason::NoTab, None, true, 1000, 1800), retry(&s, Reason::NoTab, None, true, 1000, 1800));
}
