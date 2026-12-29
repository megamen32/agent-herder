//! Commit the returned record via chat CAS before consuming the new intents.
//! Pending intents are for reconciliation by key, never a request to resend.
use super::{
    Active, ChatRecord, NormalizedMessage, Role, apply_complete_snapshot, backoff, baseline::{self, with_entry}, declared::{Brief, claims_end, refresh},
    detect_commands, finish, prompts, text_runs,
    roles::{self, Reservation},
};
use crate::adapters::chatgpt::{
    autopilot_loop::{self, Action, Event, MAX_CORRECTIONS, Phase, State, review_event},
    autopilot_review::{OWNER_STOP_REFUSED, Verdict, parse_verdict, review_context},
    autopilot_turn::{Status, Turn, classify_turn},
    passive::ConversationSnapshot,
};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, time::Duration};

#[path = "tick_expiry.rs"]
mod expiry;
use expiry::expiry;

#[cfg(test)]
#[path = "tick_tests.rs"]
mod tests;

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Runtime {
    pub run: Option<Run>,
    pub pending: Vec<Intent>,
    pub own_ids: HashSet<String>,
    pub backoff: backoff::Backoff,
    /// Callbacks owed to the Claude thread. Kept apart from `pending`, so a run that ends with one
    /// owed does not block the next run, and a human reply does not clear it.
    #[serde(default)]
    pub callbacks: Vec<Intent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<super::chat_level::ChatLevel>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub state: State,
    pub cursor: String,
    pub expected_user: Option<String>,
    pub human: Vec<String>,
    pub goal: Option<String>,
    pub result: String,
    pub callback: Option<String>,
    pub reservation: Reservation,
    pub progress: Option<(String, String)>,
    /// The executor's claim about its goal (`declared::refresh`): the one the leader reviews, else of the last read.
    #[serde(default)]
    pub declared: Option<serde_json::Value>,
    /// When the run's command was written, once a read has shown it.
    #[serde(default)]
    pub command_ms: Option<i64>,
    /// What herder saw itself about the last result (`facts::collect`).
    #[serde(default)]
    pub facts: Option<serde_json::Value>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Intent {
    pub key: String,
    pub effect: Effect,
    pub receipt: Option<String>,
    /// Handouts of a callback so far (`live::plan_with`); a callback past the limit is dropped.
    #[serde(default)]
    pub attempts: u32,
    /// How the message went out under its present key; None while nothing went out under it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handed: Option<Handed>,
}
/// What a repeat under the same key has to name again: the owner takes another model for another request.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Handed {
    pub model: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Effect {
    AskSummarizer {
        session: String,
        result_id: String,
        prompt: String,
    },
    AskLeader {
        session: String,
        result_id: String,
        prompt: String,
    },
    SendCorrection {
        text: String,
        delivery_key: String,
    },
    NotifyPaused(String),
    CallbackClaude {
        thread: String,
        reason: String,
    },
    /// The end of a run: its result and the chat id, sent once to the thread.
    CallbackFinish {
        run_key: String,
        thread: String,
        text: String,
    },
    /// The task goes on in a new chat (`new_chat`), whose first message is `text`.
    OpenChat { run_key: String, text: String, fallback: Option<Box<Effect>> },
    StopRun { run_key: String, reason: String },
    Backoff {
        until: u64,
    },
}
#[derive(Clone)]
pub struct Receipt {
    pub key: String,
    pub body: String,
}
pub enum Observation<'a> {
    /// Nothing was seen of the chat: no open tab, or a page that could not be read.
    Missing,
    RateLimited {
        base_ms: u64,
        cap_ms: u64,
        jitter_ms: u64,
    },
    View {
        snapshot: &'a ConversationSnapshot,
        status: Status<'a>,
        roles: &'a Reservation,
        others: &'a [Reservation],
        callback: Option<&'a str>,
        receipt: Option<Receipt>,
        /// Cursor for a chat that has no cursor yet (see `baseline::entry_for`). None keeps the
        /// first-observation exemption of the history.
        entry_cursor: Option<String>,
        declared: Option<Brief<'a>>,
    },
}

/// Seconds without progress after which a run is stopped (`expiry`). Visibility names it in the sweep.
pub const PROGRESS_TIMEOUT_S: u64 = 1800;

pub fn tick(
    mut chat: ChatRecord,
    observation: Observation<'_>,
    now_ms: u64,
) -> (ChatRecord, Vec<Effect>) {
    let Some(version) = chat.version.checked_add(1) else {
        return (chat, vec![]);
    };
    let task = chat.active.as_ref().and_then(|active| active.start.task());
    let effects = decide(&mut chat, observation, now_ms);
    chat.version = version;
    if let Some(stop) = super::last_stop_of(&effects, now_ms / 1000) {
        chat.last_stop = Some(super::LastStop { task, ..stop });
    }
    for (index, effect) in effects.iter().enumerate() {
        // Backoff is a deadline in the record, not a delivery to acknowledge.
        let key = match effect {
            Effect::Backoff { .. } => continue,
            Effect::SendCorrection { delivery_key, .. } => delivery_key.clone(),
            Effect::StopRun { run_key, .. } => format!("{run_key}:stop"),
            Effect::CallbackFinish { run_key, .. } => format!("{run_key}:finish"),
            Effect::OpenChat { run_key, .. } => format!("{run_key}:open"),
            _ => format!(
                "{}:{version}:{index}",
                chat.active.as_ref().unwrap().start.manual_key
            ),
        };
        let intent = Intent {
            key,
            effect: effect.clone(),
            receipt: None,
            attempts: 0,
            handed: None,
        };
        match effect {
            Effect::CallbackClaude { .. } | Effect::CallbackFinish { .. } | Effect::OpenChat { .. } => chat.runtime.callbacks.push(intent),
            _ => chat.runtime.pending.push(intent),
        }
    }
    (chat, effects)
}

fn decide(chat: &mut ChatRecord, observation: Observation<'_>, now_ms: u64) -> Vec<Effect> {
    let at = now_ms / 1000;
    if let Some(run) = &chat.runtime.run {
        if chat
            .active
            .as_ref()
            .is_none_or(|a| a.start.manual_key != run.state.run_key)
            || chat.roles.as_ref() != Some(&run.reservation)
        {
            return vec![];
        }
    }
    if chat.active.as_ref().is_some_and(|a| a.off_requested) {
        return stop(chat, "disabled by human".into());
    }
    if let Observation::View {
        snapshot,
        status,
        roles,
        others,
        callback,
        receipt,
        entry_cursor,
        declared,
    } = observation
    {
        if let Some(ask) = text_runs::latest_ask(snapshot) {
            chat.ask = Some(ask);
        } else if let Some(run) = chat.runtime.run.as_ref()
            && let Some(expected) = run.expected_user.as_ref()
            && let Some(text) = chat.runtime.pending.iter().find_map(|intent| match &intent.effect {
                Effect::SendCorrection { text, .. } => Some(text.clone()),
                _ => None,
            })
        {
            if let Some(ask) = chat.ask.as_mut() {
                ask.id = expected.clone();
                ask.text = text;
            }
        }
        let snapshot_with_ask = text_runs::with_ask(snapshot, chat.ask.as_ref());
        let snapshot = snapshot_with_ask.as_ref();
        if let Some(r) = receipt
            && let Some(intent) = chat.runtime.pending.iter_mut().find(|p| p.key == r.key)
        {
            let delivery = matches!(
                intent.effect,
                Effect::SendCorrection { .. } | Effect::NotifyPaused(_)
            );
            let id = intent.receipt.get_or_insert(r.body);
            if delivery && !id.trim().is_empty() {
                chat.runtime.own_ids.insert(id.clone());
            }
        }
        // A read that is not accepted keeps the fresh marker, never its boundary: the boundary would become an
        // established cursor, and the next read would lose the fresh rule (`baseline::unaccepted`).
        let fresh = baseline::fresh_read(chat.cursor.as_deref(), entry_cursor.as_deref());
        let visible = text_runs::view(snapshot);
        text_runs::note_progress(chat.runtime.run.as_mut(), snapshot, &visible, at);
        let entered = with_entry(chat, entry_cursor.clone());
        let snapshot = visible.as_ref();
        let Ok(next) = apply_complete_snapshot(&entered, snapshot, fresh, &chat.runtime.own_ids) else {
            *chat = baseline::unaccepted(chat, entry_cursor);
            // The page may show an old copy of the chat without the place the run stopped at (live 24.12). That says
            // nothing about the turn: the next read may show it, and a run without progress ends by its own clock.
            return expiry(chat, at).unwrap_or_default();
        };
        *chat = next;
        if chat.active.as_ref().is_some_and(|a| a.off_requested) {
            return stop(chat, "disabled by human".into());
        }
        if let Some(e) = expiry(chat, at) {
            return e;
        }
        if now_ms < chat.runtime.backoff.until_ms {
            return vec![];
        }
        chat.runtime.backoff = backoff::success(chat.runtime.backoff);
        if matches!(status, Status::Failed(_)) {
            return fail(chat);
        }
        chat.runtime
            .pending
            .retain(|p| !matches!(p.effect, Effect::StopRun { .. }) || p.receipt.is_none());
        if chat.runtime.run.is_none() {
            if !chat.runtime.pending.is_empty() || !reserve(chat, roles, others, callback, at) {
                return vec![];
            }
        }
        let messages = &snapshot.messages;
        let run = chat.runtime.run.as_mut().unwrap();
        if !chat.runtime.pending.iter().any(|p| matches!(p.effect, Effect::AskLeader { .. })) {
            refresh(run, declared, messages, &chat.active.as_ref().unwrap().start.command_id);
        }
        let run = chat.runtime.run.as_ref().unwrap();
        if !baseline::complete_read(snapshot, Some(&run.cursor), fresh, &chat.runtime.own_ids) {
            return expiry(chat, at).unwrap_or_default();
        }
        let Some(boundary) = messages.iter().position(|m| m.id == run.cursor) else {
            return expiry(chat, at).unwrap_or_default();
        };
        let Ok((_, commands, _)) =
            detect_commands(messages, Some(&run.cursor), &chat.runtime.own_ids, None)
        else {
            return fail(chat);
        };
        let human: Vec<_> = messages[boundary + 1..]
            .iter()
            .filter(|m| {
                m.role == Role::User
                    && !chat.runtime.own_ids.contains(&m.id)
                    && !commands.iter().any(|cmd| cmd.id == m.id)
            })
            .collect();
        // Only a keyed receipt can distinguish our delivery from identical manual input.
        // Discovery may advance, but replay this run's suffix after reconciliation.
        for intent in &chat.runtime.pending {
            if matches!(
                intent.effect,
                Effect::SendCorrection { .. } | Effect::NotifyPaused(_)
            ) {
                match intent.receipt.as_deref() {
                    Some(id) if id.trim().is_empty() => return fail(chat),
                    None if !human.is_empty() => return vec![],
                    _ => {}
                }
            }
        }
        chat.runtime.run.as_mut().unwrap().cursor = messages.last().unwrap().id.clone();
        // A confirmed delivery counts even when a later human message supersedes its answer.
        if let Some(i) = chat
            .runtime
            .pending
            .iter()
            .position(|p| p.receipt.is_some() && matches!(p.effect, Effect::SendCorrection { .. }))
        {
            let intent = chat.runtime.pending.remove(i);
            if let Some(e) = receive(chat, intent.effect, intent.receipt.unwrap(), at) {
                return e;
            }
        }
        if let Some(last) = human.last() {
            let run = chat.runtime.run.as_mut().unwrap();
            run.human.extend(human.iter().map(|m| m.text.clone()));
            run.expected_user = Some(last.id.clone());
            run.progress = None;
            run.state.last_progress_at = human_input_progress(&run.state, at);
            refresh(run, declared, messages, &chat.active.as_ref().unwrap().start.command_id);
            chat.runtime.pending.clear();
            apply(chat, Event::HumanInput { at });
        } else if let Some(i) = chat.runtime.pending.iter().position(|p| p.receipt.is_some()) {
            let effect = &chat.runtime.pending[i].effect;
            if matches!(status, Status::Running)
                && matches!(effect, Effect::AskLeader { .. } | Effect::AskSummarizer { .. })
            {
                return vec![];
            }
            let intent = chat.runtime.pending.remove(i);
            if let Some(effects) = receive(chat, intent.effect, intent.receipt.unwrap(), at) {
                return effects;
            }
        }
        return observe_turn(chat, messages, status, at);
    }
    if let Some(e) = expiry(chat, at) {
        return e;
    }
    match observation {
        Observation::RateLimited {
            base_ms,
            cap_ms,
            jitter_ms,
        } if now_ms >= chat.runtime.backoff.until_ms => {
            let b = backoff::rate_limited(chat.runtime.backoff, now_ms, base_ms, cap_ms, jitter_ms);
            chat.runtime.backoff = b;
            vec![Effect::Backoff { until: b.until_ms }]
        }
        _ => vec![],
    }
}

fn reserve(
    chat: &mut ChatRecord,
    candidate: &Reservation,
    others: &[Reservation],
    callback: Option<&str>,
    at: u64,
) -> bool {
    let roles = chat.roles.as_ref().unwrap_or(candidate);
    if [&roles.worker, &roles.summarizer, &roles.leader]
        .iter()
        .any(|s| s.trim().is_empty() || s.trim() != s.as_str())
        || roles::save_decision(true, None, Some(roles), others) != roles::SaveDecision::Save
    {
        return false;
    }
    if chat.active.is_none() {
        if chat.queue.is_empty() || chat.roles.is_some() {
            return false;
        }
        let index = chat
            .queue
            .iter()
            .position(|s| s.blocked_reason.is_none())
            .unwrap_or(0);
        // A start whose task opened the chat waits for its first answer: no run before it.
        if chat.queue[index].is_awaiting() {
            return false;
        }
        let start = chat.queue.remove(index);
        chat.active = Some(Active {
            start,
            off_requested: false,
            run_id: None,
        });
    }
    let start = &chat.active.as_ref().unwrap().start;
    chat.runtime.run = Some(Run {
        state: State::new(start.manual_key.clone(), at),
        cursor: start.command_id.clone(),
        expected_user: None,
        human: vec![],
        goal: start.goal.clone(),
        result: String::new(),
        callback: callback.map(str::to_owned),
        reservation: roles.clone(),
        progress: None,
        declared: None, command_ms: None, facts: None,
    });
    chat.roles = Some(roles.clone());
    true
}

fn observe_turn(
    chat: &mut ChatRecord,
    messages: &[NormalizedMessage],
    status: Status<'_>,
    at: u64,
) -> Vec<Effect> {
    let run = chat.runtime.run.as_mut().unwrap();
    if !matches!(run.state.phase, Phase::Waiting) || !chat.runtime.pending.is_empty() {
        return apply(chat, Event::Tick { at });
    }
    let start = &chat.active.as_ref().unwrap().start;
    let (source, own) = if let Some(user) = run.expected_user.as_deref() {
        let Some(i) = messages.iter().position(|m| m.id == user) else {
            return vec![];
        };
        // A queued start owns its reply, even after discovery has passed that command.
        let end = messages[i + 1..]
            .iter()
            .position(|m| chat.queue.iter().any(|s| s.command_id == m.id))
            .map_or(messages.len(), |offset| i + 1 + offset);
        if let Some(last) = messages[i + 1..end].last().filter(|m| m.role == Role::Assistant) {
            let progress = (last.id.clone(), last.text.clone());
            if run.progress.as_ref() != Some(&progress) {
                run.progress = Some(progress);
                run.state.last_progress_at = at;
            }
        }
        (&messages[..end], end)
    } else {
        if status == Status::Running {
            return vec![];
        }
        if let Some(reason) = &start.blocked_reason {
            return apply(
                chat,
                Event::StartBlocked {
                    reason: reason.clone(),
                    at,
                },
            );
        }
        let Some(answer) = &start.previous_answer else {
            return apply(
                chat,
                Event::StartBlocked {
                    reason: super::MISSING_ANSWER.into(),
                    at,
                },
            );
        };
        (std::slice::from_ref(answer), 0)
    };
    let turn = classify_turn(
        source,
        status,
        run.expected_user.as_deref(),
        Duration::from_secs(at),
        Duration::from_secs(run.state.last_progress_at),
        Duration::from_secs(1800),
    );
    match turn {
        Turn::Waiting => super::broken_turn::go_on(chat, &messages[..own], at),
        Turn::Failed(_) => fail(chat),
        Turn::TimedOut => apply(chat, Event::TimedOut),
        Turn::Completed {
            assistant_id: id,
            text_fingerprint: fingerprint,
        } => {
            let answer = source.iter().find(|m| m.id == id).unwrap();
            run.result = answer.text.clone();
            apply(chat, Event::ResultCompleted { id, fingerprint, at })
        }
    }
}

/// Pure: the leader's review of the run's last result.
fn ask_leader(run: &Run, hint: Option<&str>, goal: &str, result_id: String) -> Effect {
    let sent: Vec<_> = run.state.corrections.iter().filter(|c| c.confirmed).map(|c| c.text.as_str()).collect();
    let prompt = review_context(Some(goal), Some(&run.result), &sent, hint, &run.human, MAX_CORRECTIONS.saturating_sub(run.state.correction_count), run.declared.as_ref(), run.facts.as_ref());
    let prompt = if run.state.owner_stop_refused { format!("{OWNER_STOP_REFUSED}\n\n{prompt}") } else { prompt };
    Effect::AskLeader { result_id, session: run.reservation.leader.clone(), prompt }
}

fn receive(chat: &mut ChatRecord, effect: Effect, body: String, at: u64) -> Option<Vec<Effect>> {
    let run = chat.runtime.run.as_mut().unwrap();
    match effect {
        Effect::AskSummarizer { result_id, .. } => {
            let Some(goal) = prompts::goal_of(&body) else {
                return Some(apply(
                    chat,
                    Event::VerdictReceived {
                        result_id,
                        verdict: Verdict::Blocked("Уточните цель".into()),
                        claimed: false,
                        at,
                    },
                ));
            };
            let goal = run.goal.get_or_insert(goal).clone();
            run.state.last_progress_at = at;
            let hint = chat.active.as_ref().unwrap().start.hint.as_deref();
            Some(vec![ask_leader(run, hint, &goal, result_id)])
        }
        Effect::AskLeader { result_id, .. } => Some(match parse_verdict(&body) {
            Ok(verdict) => {
                let (verdict, open) = super::new_chat::prepared(verdict, chat);
                let run = chat.runtime.run.as_ref().unwrap();
                let event = review_event(result_id, verdict, run.human.len(), claims_end(run), at);
                super::new_chat::followed(apply(chat, event), open)
            }
            Err(_) => fail(chat),
        }),
        Effect::SendCorrection { delivery_key, .. } => {
            let Some(c) = run.state.corrections.iter().find(|c| {
                !c.confirmed
                    && autopilot_loop::delivery_key(&run.state.run_key, &c.result_id) == delivery_key
            }) else {
                return Some(fail(chat));
            };
            if body.trim().is_empty() {
                return Some(fail(chat));
            }
            let result_id = c.result_id.clone();
            run.expected_user = Some(body);
            run.progress = None;
            apply(chat, Event::CorrectionConfirmed { result_id, at });
            None
        }
        _ => None,
    }
}

/// Manual input outside a pause is progress at the input time. During a pause the
/// loop's `HumanInput` transition shifts the clock itself, so the stored value stays.
pub fn human_input_progress(state: &State, at: u64) -> u64 {
    if state.pause_started_at.is_some() {
        state.last_progress_at
    } else {
        at
    }
}

fn fail(chat: &mut ChatRecord) -> Vec<Effect> {
    if chat.runtime.run.is_some() {
        apply(chat, Event::TurnFailed)
    } else if chat.active.is_some() {
        stop(chat, "turn failed".into())
    } else {
        vec![]
    }
}
/// Ends the run in this save. The roles stay reserved until the stop receipt (`stop_receipt`).
fn stop(chat: &mut ChatRecord, reason: String) -> Vec<Effect> {
    // The finish callback reads the run's thread, result and key, so it is taken before they are cleared.
    let finish = finish::effect(chat, &reason);
    let run_key = chat.active.take().unwrap().start.manual_key;
    chat.runtime.run = None;
    chat.runtime.pending.clear();
    std::iter::once(Effect::StopRun { run_key, reason }).chain(finish).collect()
}
pub(super) fn apply(chat: &mut ChatRecord, event: Event) -> Vec<Effect> {
    let run = chat.runtime.run.as_mut().unwrap();
    let (state, action) = autopilot_loop::advance(run.state.clone(), event);
    run.state = state;
    match action {
        Action::RequestReview { result_id } => {
            let start = &chat.active.as_ref().unwrap().start;
            // The goal does not change during a run: once it is known, the result goes straight to the leader.
            if let Some(goal) = run.goal.clone() {
                return vec![ask_leader(run, start.hint.as_deref(), &goal, result_id)];
            }
            let owner = (!run.human.is_empty()).then(|| run.human.join("\n"));
            let prompt = prompts::goal_prompt(&start.preceding, start.hint.as_deref(), owner.as_deref(), &run.result);
            vec![Effect::AskSummarizer {
                session: run.reservation.summarizer.clone(),
                result_id,
                prompt,
            }]
        }
        Action::SendCorrection { text, delivery_key } => {
            // The first correction of the run names the owner as the one who gave the task; `state.corrections`
            // keeps the plain text, so the leader's list of sent corrections never shows the preamble.
            let first = run.state.corrections.len() == 1;
            let opening = chat.active.as_ref().and_then(|a| text_runs::opening(&a.start));
            let text = text_runs::followup(opening, &prompts::correction_text(first, &text));
            vec![Effect::SendCorrection { text, delivery_key }]
        }
        Action::NotifyPaused { reason } => {
            let mut effects = vec![Effect::NotifyPaused(reason.clone())];
            if let Some(thread) = &run.callback {
                effects.push(Effect::CallbackClaude {
                    thread: thread.clone(),
                    reason,
                });
            }
            effects
        }
        Action::Stop { reason } => stop(chat, reason),
        Action::Noop => vec![],
    }
}
