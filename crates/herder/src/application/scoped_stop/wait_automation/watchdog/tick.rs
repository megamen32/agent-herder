use super::*;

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
        self.tick_handoffs(identity).await;
        let Some(w) = &self.watchdog else { return };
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
                    eprintln!("stall watchdog: {code}");
                    return;
                }
            },
        };
        let mut log = TickLog::default();
        for target in targets {
            if let Err(code) = self.check_stall(identity, w, target, &mut log).await {
                eprintln!("stall watchdog: {code}");
            }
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
fn watchdog_empty_ticks_are_quiet_between_summaries() {
    let log = TickLog::default();
    for tick in [0, 60, 120] {
        assert_eq!(log.line(tick).unwrap(), "INFO stall watchdog: 0 targets");
    }
    for tick in 1..60 {
        assert_eq!(log.line(tick), None);
    }
}
