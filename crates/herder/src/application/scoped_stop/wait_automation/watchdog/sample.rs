use super::{Digest, Sha256, State, hex};
use serde_json::Value;

// Keep the sample for diagnosis, never use it as proof for an interrupt.
pub(super) fn unbound(s: &mut State, v: Option<&Value>, now: u64, interval: u64) -> bool {
    let Some(v) = v.filter(|v| v["status"] == "running" && s.pending.is_none()) else {
        return false;
    };
    let Some(text) = v["assistant"].as_str() else {
        return false;
    };
    s.hash = Some(hex(&Sha256::digest(text.as_bytes())));
    s.at = now;
    s.unbound_at = Some(now);
    s.interrupted_sample = true;
    s.failures = 0;
    s.due = now.saturating_add(interval);
    true
}

#[test]
fn unbound_never_authorizes_a_stop() {
    use super::{Action, advance};
    let mut s = State::default();
    let v = serde_json::json!({"status":"running","assistant":""});
    assert!(unbound(&mut s, Some(&v), 10, 60));
    assert_eq!(s.unbound_at, Some(10));
    assert!(s.hash.is_some());
    assert_eq!(advance(s, 70, Some(""), 60, 60).1, Action::TakeSnapshot);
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
