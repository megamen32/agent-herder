use super::*;
use std::time::{Duration, Instant};

type Failure = (&'static str, &'static str);

fn target_failure(previous: Option<Failure>, code: &'static str) -> Option<Failure> {
    match code {
        "scope_unavailable" => Some(("target", code)),
        "scope_busy" => previous.or(Some(("target", code))),
        _ => None,
    }
}

#[derive(Default)]
pub(super) struct FailureLog(Option<(Failure, Instant)>);

impl FailureLog {
    fn report(&mut self, now: Instant, failure: Option<Failure>) -> bool {
        let Some(error) = failure else {
            self.0 = None;
            return false;
        };
        if let Some((previous, at)) = self.0
            && previous == error
            && now.duration_since(at) < Duration::from_secs(60)
        {
            return false;
        }
        self.0 = Some((error, now));
        true
    }
}

impl Watchdog {
    fn diagnostic(&self, owner: &str, failure: Option<Failure>) {
        let mut log = self.failures.lock().unwrap_or_else(|e| e.into_inner());
        if log.report(Instant::now(), failure)
            && let Some((stage, code)) = failure
        {
            eprintln!("stall watchdog: {code} owner={owner:?} stage={stage}; retrying next tick");
        }
    }
}

#[derive(Default)]
pub(super) struct TickLog(Vec<String>);

impl TickLog {
    pub(super) fn record(&mut self, id: &str, action: &Action) {
        let short = if id.len() > 8
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b":_-".contains(&b))
        {
            format!("…{}", &id[id.len() - 8..])
        } else {
            "[redacted]".to_owned()
        };
        self.0.push(format!("{short}={action:?}"));
    }

    fn line(&self, empty_tick: usize) -> Option<String> {
        let count = self.0.len();
        if count == 0 {
            return empty_tick
                .is_multiple_of(60)
                .then(|| "INFO stall watchdog: 0 targets".to_owned());
        }
        let noun = if count == 1 { "target" } else { "targets" };
        Some(format!(
            "INFO stall watchdog: {count} {noun} {}",
            self.0.join(" ")
        ))
    }
}

impl WaitAutomationApplication {
    pub(in super::super) async fn tick_with_watchdog(&self, identity: &ConnectionIdentity) {
        self.reconcile_registered(identity).await;
        self.reconcile_unknown_sends(identity);
        self.tick_handoffs(identity).await;
        let Some(w) = &self.watchdog else { return };
        let owner = &self.source.instance.instance_id;
        let candidates;
        let targets = match &w.targets {
            // GenUI handoffs can be enabled independently of stall monitoring.
            Targets::Explicit(targets) if targets.is_empty() => return,
            Targets::Explicit(targets) => targets,
            Targets::Auto => match self.registered_candidates(identity, w) {
                Ok(rows) => {
                    candidates = rows;
                    &candidates
                }
                Err(code) => {
                    w.diagnostic(owner, Some(("discovery", code)));
                    return;
                }
            },
        };
        let mut log = TickLog::default();
        let mut failure = None;
        for target in targets {
            if let Err(code) = self.check_stall(identity, w, target, &mut log).await {
                if let Some(scope) = target_failure(failure, code) {
                    failure = Some(scope);
                } else {
                    eprintln!("stall watchdog: {code} owner={owner:?} stage=target");
                }
            }
        }
        w.diagnostic(owner, failure);
        if failure.is_some() && log.0.is_empty() {
            return;
        }
        let empty_tick = if log.0.is_empty() {
            w.empty_ticks.fetch_add(1, Ordering::Relaxed)
        } else {
            0
        };
        if let Some(line) = log.line(empty_tick) {
            eprintln!("{line}");
        }
    }
}

#[test]
fn watchdog_log_is_one_line_with_only_short_refs_and_decisions() {
    let mut log = TickLog::default();
    for (id, action) in [
        ("session:abcdef0123456789", Action::Noop),
        ("session:abcdef0123456790", Action::TakeSnapshot),
        ("session:abcdef0123456791", Action::StopAndContinue),
        ("session:abcdef0123456792", Action::Escalate),
    ] {
        log.record(id, &action);
    }
    assert_eq!(
        log.line(1).unwrap(),
        "INFO stall watchdog: 4 targets …23456789=Noop …23456790=TakeSnapshot …23456791=StopAndContinue …23456792=Escalate"
    );
    let mut unsafe_ref = TickLog::default();
    unsafe_ref.record("session:abc\nsecret", &Action::Noop);
    assert_eq!(
        unsafe_ref.line(0).unwrap(),
        "INFO stall watchdog: 1 target [redacted]=Noop"
    );
}

#[test]
fn watchdog_contention_does_not_hide_unavailable_scope_or_other_errors() {
    let busy = target_failure(None, "scope_busy");
    let unavailable = Some(("target", "scope_unavailable"));
    assert_eq!(target_failure(busy, "scope_unavailable"), unavailable);
    assert_eq!(target_failure(unavailable, "scope_busy"), unavailable);
    assert_eq!(target_failure(busy, "store_unavailable"), None);
}

#[test]
fn watchdog_failure_backoff_is_local_and_resets_on_recovery() {
    let start = std::time::Instant::now();
    let mut first = FailureLog::default();
    let mut second = FailureLog::default();
    let error = Some(("discovery", "scope_unavailable"));
    assert!(first.report(start, error));
    assert!(!first.report(start + std::time::Duration::from_secs(59), error));
    assert!(second.report(start, error));
    let later = start + std::time::Duration::from_secs(60);
    assert!(first.report(later, error));
    assert!(!first.report(later, None));
    assert!(first.report(later, error));
}

#[test]
fn watchdog_empty_ticks_are_quiet_between_summaries() {
    let log = TickLog::default();
    for tick in [0, 60, 120] {
        assert_eq!(log.line(tick).unwrap(), "INFO stall watchdog: 0 targets");
    }
    for tick in 1..60 {
        assert_eq!(log.line(tick), None);
    }
}
