use super::*;

fn record() -> Run {
    Run::new("run".into(), 0)
}

#[test]
fn autopilot_tick_blocked_human_and_rate_limit() {
    let (run, effects) = tick(record(), Input::StartBlocked("missing".into()), 0);
    assert_eq!(effects, vec![Effect::NotifyPaused("missing".into())]);
    let (run, effects) = tick(run, Input::HumanInput("human".into()), 1000);
    assert!(effects.is_empty());
    assert!(matches!(run.state.phase, Phase::Waiting));
    let (run, effects) = tick(run, Input::RateLimited { base_ms: 1000, cap_ms: 4000, jitter_ms: 0 }, 1000);
    assert_eq!(effects, vec![Effect::Backoff { until: 2000 }]);
    let (run, effects) = tick(run, Input::Result { id: "r".into(), fingerprint: "answer".into() }, 1999);
    assert_eq!(effects, vec![Effect::Backoff { until: 2000 }]);
    let (_, effects) = tick(run, Input::Result { id: "r".into(), fingerprint: "answer".into() }, 2000);
    assert_eq!(effects, vec![Effect::AskSummarizer { result_id: "r".into() }]);
}

#[test]
fn autopilot_tick_duplicate_correction_is_not_sent() {
    let (run, _) = tick(record(), Input::Result { id: "r".into(), fingerprint: "answer".into() }, 0);
    let (run, _) = tick(run, Input::SummaryReady { result_id: "r".into() }, 0);
    let verdict = Input::Verdict { result_id: "r".into(), verdict: Verdict::Continue("fix".into()) };
    let (run, effects) = tick(run, verdict.clone(), 0);
    assert_eq!(effects, vec![Effect::SendCorrection { text: "fix".into(), delivery_key: autopilot_loop::delivery_key("run", "r") }]);
    let (_, effects) = tick(run, verdict, 0);
    assert!(effects.is_empty());
}

#[test]
fn autopilot_tick_off_precedes_backoff_and_expiration() {
    let (run, _) = tick(record(), Input::RateLimited { base_ms: 9999, cap_ms: 9999, jitter_ms: 0 }, 0);
    let (_, effects) = tick(run, Input::Off, 1);
    assert!(matches!(effects.as_slice(), [Effect::StopRun { .. }]));
    let (run, _) = tick(record(), Input::StartBlocked("missing".into()), 0);
    let (_, effects) = tick(run, Input::Idle, 86_400_000);
    assert!(matches!(effects.as_slice(), [Effect::StopRun { .. }]));
}

#[test]
fn autopilot_snapshot_record_delivers_off_without_tab() {
    let start = super::super::Start { command_id: "a".into(), manual_key: "run".into(), hint: None, preceding: vec![], previous_answer: None, blocked_reason: None };
    let mut chat = super::super::ChatRecord::new("p", "c");
    chat.active = Some(super::super::Active { start, off_requested: true, run_id: None });
    let record = TickRecord { chat, run: Some(record()), own_ids: Default::default(), callback_claude: false };
    let (record, effects) = tick_snapshot(record, None, 1000);
    assert!(matches!(effects.as_slice(), [Effect::StopRun { .. }]));
    assert!(matches!(record.run.unwrap().state.phase, Phase::Stopped { .. }));
}
