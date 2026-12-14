#[cfg(test)]
#[path = "tick_tests.rs"]
mod tests;
use super::backoff::{self, Backoff};
use crate::adapters::chatgpt::autopilot_loop::{self, Action, Event, Phase, State};
use crate::adapters::chatgpt::autopilot_review::Verdict;
use crate::adapters::chatgpt::passive::ConversationSnapshot;
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq)]
pub struct TickRecord {
    pub chat: super::ChatRecord,
    pub run: Option<Run>,
    pub own_ids: HashSet<String>,
    pub callback_claude: bool,
}
pub fn tick_snapshot(mut record: TickRecord, snapshot: Option<&ConversationSnapshot>, now_ms: u64) -> (TickRecord, Vec<Effect>) {
    let off = record.run.as_ref().is_some_and(|run| record.chat.active.as_ref().is_some_and(|active| active.off_requested && active.start.manual_key == run.state.run_key));
    if off {
        let (run, effects) = tick(record.run.take().unwrap(), Input::Off, now_ms);
        record.run = Some(run);
        return (record, effects);
    }
    let mut human = None;
    if let Some(snapshot) = snapshot {
        if let Some(cursor) = record.chat.cursor.as_deref() {
            let start = if cursor.is_empty() { Some(0) } else { snapshot.messages.iter().position(|m| m.id == cursor).map(|i| i + 1) };
            if let Some(start) = start {
                human = snapshot.messages[start..].iter().filter(|m| m.role == crate::adapters::chatgpt::Role::User && !record.own_ids.contains(&m.id) && !m.text.trim().starts_with("/autopilot")).last().map(|m| m.id.clone());
            }
        }
        match super::apply_complete_snapshot(&record.chat, snapshot, &record.own_ids) {
            Ok(chat) => record.chat = chat,
            Err(_) => {
                if let Some(run) = record.run.take() {
                    let (run, effects) = tick(run, Input::Failed, now_ms);
                    record.run = Some(run);
                    return (record, effects);
                }
                return (record, vec![]);
            }
        }
    }
    if let Some(run) = record.run.take() {
        let off = record.chat.active.as_ref().is_some_and(|active| active.off_requested && active.start.manual_key == run.state.run_key);
        let input = if off { Input::Off } else if let Some(id) = human { Input::HumanInput(id) } else { Input::Idle };
        let (run, mut effects) = tick(run, input, now_ms);
        if record.callback_claude {
            effects.extend(effects.clone().into_iter().filter_map(|effect| match effect { Effect::NotifyPaused(reason) => Some(Effect::CallbackClaude(reason)), _ => None }));
        }
        record.run = Some(run);
        return (record, effects);
    }
    (record, vec![])
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub state: State,
    pub backoff: Backoff,
    pub expected_user: Option<String>,
    pub summary_pending: Option<String>,
    pub leader_pending: Option<String>,
    pub emitted_keys: HashSet<String>,
}
impl Run {
    pub fn new(key: String, at_ms: u64) -> Self {
        Self { state: State::new(key, at_ms / 1000), backoff: Backoff::default(), expected_user: None, summary_pending: None, leader_pending: None, emitted_keys: HashSet::new() }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    Idle,
    Off,
    StartBlocked(String),
    HumanInput(String),
    Result { id: String, fingerprint: String },
    SummaryReady { result_id: String },
    Verdict { result_id: String, verdict: Verdict },
    Confirmed { result_id: String, user_id: String },
    Failed,
    RateLimited { base_ms: u64, cap_ms: u64, jitter_ms: u64 },
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    AskSummarizer { result_id: String },
    AskLeader { result_id: String },
    SendCorrection { text: String, delivery_key: String },
    NotifyPaused(String),
    CallbackClaude(String),
    StopRun { reason: String },
    Backoff { until: u64 },
}
pub fn tick(mut run: Run, input: Input, now_ms: u64) -> (Run, Vec<Effect>) {
    let at = now_ms / 1000;
    if matches!(input, Input::Off) { return apply(run, Event::CommandOff); }
    if matches!(run.state.phase, Phase::Stopped { .. }) { return (run, vec![]); }
    if run.state.pause_deadline.is_some_and(|deadline| at >= deadline) {
        return apply(run, Event::PauseExpired { at });
    }
    if let Input::HumanInput(id) = input {
        if run.expected_user.as_deref() == Some(&id) { return (run, vec![]); }
        run.expected_user = Some(id);
        run.summary_pending = None;
        run.leader_pending = None;
        return apply(run, Event::HumanInput { at });
    }
    if let Input::RateLimited { base_ms, cap_ms, jitter_ms } = input {
        if now_ms < run.backoff.until_ms { let until = run.backoff.until_ms; return (run, vec![Effect::Backoff { until }]); }
        run.backoff = backoff::rate_limited(run.backoff, now_ms, base_ms, cap_ms, jitter_ms);
        let until = run.backoff.until_ms;
        return (run, vec![Effect::Backoff { until }]);
    }
    if now_ms < run.backoff.until_ms { let until = run.backoff.until_ms; return (run, vec![Effect::Backoff { until }]); }
    match input {
        Input::Idle => (run, vec![]),
        Input::StartBlocked(reason) => apply(run, Event::StartBlocked { reason, at }),
        Input::Result { id, fingerprint } => {
            run.backoff = backoff::success(run.backoff);
            run.expected_user = None;
            apply(run, Event::ResultCompleted { id, fingerprint, at })
        }
        Input::SummaryReady { result_id } if run.summary_pending.as_deref() == Some(&result_id)
            && run.state.phase == (Phase::Reviewing { result_id: result_id.clone() }) => {
                run.summary_pending = None;
                run.leader_pending = Some(result_id.clone());
                (run, vec![Effect::AskLeader { result_id }])
            }
        Input::Verdict { result_id, verdict } if run.leader_pending.as_deref() == Some(&result_id) => {
            run.leader_pending = None;
            apply(run, Event::VerdictReceived { result_id, verdict, at })
        }
        Input::Confirmed { result_id, user_id } => {
            run.expected_user = Some(user_id);
            apply(run, Event::CorrectionConfirmed { result_id, at })
        }
        Input::Failed => apply(run, Event::TurnFailed),
        _ => (run, vec![]),
    }
}
fn apply(mut run: Run, event: Event) -> (Run, Vec<Effect>) {
    let (state, action) = autopilot_loop::advance(run.state, event);
    run.state = state;
    let effects = match action {
        Action::RequestReview { result_id } => {
            run.summary_pending = Some(result_id.clone());
            vec![Effect::AskSummarizer { result_id }]
        }
        Action::SendCorrection { text, delivery_key } => if run.emitted_keys.insert(delivery_key.clone()) { vec![Effect::SendCorrection { text, delivery_key }] } else { vec![] },
        Action::NotifyPaused { reason } => vec![Effect::NotifyPaused(reason)],
        Action::Stop { reason } => vec![Effect::StopRun { reason }],
        Action::Noop => vec![],
    };
    (run, effects)
}
