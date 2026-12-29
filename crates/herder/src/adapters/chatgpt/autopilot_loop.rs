//! Pure autopilot transition and delivery-intent logic; timestamps are supplied by the caller.
use super::autopilot_review::{Verdict, is_owner_message};
use sha2::{Digest, Sha256};

#[cfg(test)]
#[path = "autopilot_loop/tests.rs"]
mod tests;

pub const PAUSE_SECONDS: u64 = 24 * 60 * 60;
/// Corrections in a row without a word from a person or the thread that gave the task. At the limit the run
/// pauses and asks; the answer starts the count again.
pub const MAX_CORRECTIONS: usize = 60;
/// Results in a row that change nothing before the run pauses and asks.
pub const MAX_SAME_RESULTS: usize = 3;
/// Turns in a row that end without a final answer and are only told to go on; at the next one the run pauses and asks.
pub const MAX_BROKEN_TURNS: usize = 3;
/// Turns in a row without a tool call that are only told to call; the next one goes to the leader. The word brings a
/// call back in a chat that has worked, once; one that has stopped for good (12 turns, 26.12.2026) takes no more of them.
pub const MAX_IDLE_TURNS: usize = 2;
/// What the executor is told after a turn without a tool call.
pub const CALL_NOW: &str = "В прошлом ходе не было ни одного вызова инструмента. Вызови его сейчас и ответь по его результату.";
/// What the executor is told when its turn broke off.
const GO_ON_AFTER_BREAK: &str = "Прошлый ответ оборвался. Проверь, что из него уже сделано, не повторяй сделанное и продолжай с этого места.";
/// Done or blocked claims of the executor the leader returns before the run pauses and asks.
pub const MAX_RETURNED_CLAIMS: usize = 5;
/// Minutes the run waits for a tool that is down or a check that runs before the executor tries again, wait after wait: two hours in all.
/// Then the run pauses and asks.
pub const OUTAGE_WAITS_MIN: [u64; 6] = [2, 5, 10, 20, 30, 60];
/// What a run that waits for a tool or a check says about itself.
pub const OUTAGE: &str = "ждёт инструмент или проверку, автопилот продолжит сам";
/// What a run says about itself while it waits to open the next chat of its task.
pub const QUIET: &str = "ChatGPT не вызывает инструмент, автопилот сам продолжит в новом чате";
/// The stop reason of a run the owner ended with a message in the session.
pub const OWNER_STOP: &str = "остановлено владельцем";
/// The stop reason of a run whose task goes on in a new chat.
pub const MOVED: &str = "продолжено в новом чате";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Phase {
    Waiting,
    Reviewing { result_id: String },
    Paused { reason: String },
    Stopped { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Correction {
    pub result_id: String,
    pub text: String,
    pub confirmed: bool,
}

/// What a run does by itself when its wait is over: it sends this correction, or opens a new chat with it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Resume {
    pub at: u64,
    pub result_id: String,
    pub text: String,
    /// `text` is the first message of the chat the task goes on in.
    #[serde(default)]
    pub new_chat: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct State {
    pub run_key: String,
    pub phase: Phase,
    pub corrections: Vec<Correction>,
    pub results: Vec<(String, String)>,
    pub correction_count: usize,
    /// Results in a row whose text the run has already seen.
    #[serde(default)]
    pub repeats: usize,
    /// Where the results after the last human input start: older ones do not count as repeated.
    #[serde(default)]
    pub series_from: usize,
    /// Done or blocked claims of the executor the leader has returned since the last human input.
    #[serde(default)]
    pub returned_claims: usize,
    /// The leader has named a stop by the owner that no message of the owner backs, for the current result.
    #[serde(default)]
    pub owner_stop_refused: bool,
    /// Turns in a row that ended without a final answer.
    #[serde(default)]
    pub broken_turns: usize,
    /// Turns in a row that ended without a tool call, in an account whose executor works through an app.
    #[serde(default)]
    pub idle_turns: usize,
    /// The executor's last answer to a turn that called a tool; None while this chat has called none.
    #[serde(default)]
    pub worked: Option<String>,
    /// Since when the page has not worked on the open turn.
    #[serde(default)]
    pub idle_since: Option<u64>,
    /// Waits for a tool in a row.
    #[serde(default)]
    pub outage_waits: usize,
    /// Set while the pause is a wait for a tool.
    #[serde(default)]
    pub resume: Option<Resume>,
    pub last_progress_at: u64,
    pub pause_started_at: Option<u64>,
    pub pause_deadline: Option<u64>,
}

impl State {
    pub fn new(run_key: String, at: u64) -> Self {
        Self { run_key, phase: Phase::Waiting, corrections: Vec::new(), results: Vec::new(),
            correction_count: 0, repeats: 0, series_from: 0, returned_claims: 0, owner_stop_refused: false, outage_waits: 0, broken_turns: 0, idle_turns: 0, worked: None, idle_since: None, resume: None, last_progress_at: at, pause_started_at: None, pause_deadline: None }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    StartBlocked { reason: String, at: u64 },
    ResultCompleted { id: String, fingerprint: String, at: u64 },
    /// `claimed`: the executor had called its goal done or blocked.
    VerdictReceived { result_id: String, verdict: Verdict, claimed: bool, at: u64 },
    OwnerStopRefused { result_id: String, at: u64 },
    CorrectionConfirmed { result_id: String, at: u64 },
    HumanInput { at: u64 },
    CommandOff,
    TurnFailed,
    /// The turn on the message `input` ended without a final answer.
    TurnBrokeOff { input: String, at: u64 },
    /// The turn ended with the answer `id` and called no tool.
    TurnWithoutCall { id: String, at: u64 },
    /// The task leaves this chat after the answer `id`, in `wait_s` seconds; `text` opens the next chat.
    MoveChat { id: String, text: String, wait_s: u64, at: u64 },
    TimedOut,
    LeaderTimedOut,
    PauseExpired { at: u64 },
    /// A minute has passed; a wait for a tool may be over.
    Tick { at: u64 },
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    RequestReview { result_id: String },
    SendCorrection { text: String, delivery_key: String },
    NotifyPaused { reason: String },
    Stop { reason: String },
    Noop,
}

/// Pure: what the leader's verdict means for the run. A stop by the owner counts only with the id of a
/// message the owner has really written.
pub fn review_event(result_id: String, verdict: Verdict, owner_messages: usize, claimed: bool, at: u64) -> Event {
    match &verdict {
        Verdict::OwnerStop(id) if !is_owner_message(id, owner_messages) => Event::OwnerStopRefused { result_id, at },
        _ => Event::VerdictReceived { result_id, verdict, claimed, at },
    }
}

pub fn delivery_key(run_key: &str, result_id: &str) -> String {
    format!("{}:{}{}", run_key.len(), run_key, result_id)
}

/// Pure: the digest of a result, whitespace ignored. The state keeps one per result, so it stays small in a long run.
fn digest(text: &str) -> String {
    let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
    Sha256::digest(words).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn stop(mut state: State, reason: &str) -> (State, Action) {
    let reason = reason.to_owned();
    state.phase = Phase::Stopped { reason: reason.clone() };
    state.pause_started_at = None;
    state.pause_deadline = None;
    state.resume = None;
    (state, Action::Stop { reason })
}

/// Sends the leader's text to the executor, unless too many went in a row.
fn correct(mut state: State, result_id: String, text: String, at: u64) -> (State, Action) {
    if state.correction_count >= MAX_CORRECTIONS {
        return pause(state, format!("{MAX_CORRECTIONS} продолжений подряд, цель не достигнута; напишите в сессию, что делать дальше"), at);
    }
    let delivery_key = delivery_key(&state.run_key, &result_id);
    state.corrections.push(Correction { result_id, text: text.clone(), confirmed: false });
    state.phase = Phase::Waiting;
    (state, Action::SendCorrection { text, delivery_key })
}

/// Holds the run until the tool may be back. Nobody is told: the run goes on by itself.
fn hold(state: State, result_id: String, text: String, at: u64) -> (State, Action) {
    let Some(minutes) = OUTAGE_WAITS_MIN.get(state.outage_waits) else {
        return pause(state, format!("инструмент или проверка не готовы после {} ожиданий подряд; последнее: {text}", OUTAGE_WAITS_MIN.len()), at);
    };
    let (mut state, _) = pause(state, OUTAGE.into(), at);
    state.outage_waits += 1;
    // The answers of an outage look alike: they do not count as results that change nothing.
    state.repeats = 0;
    state.series_from = state.results.len();
    state.resume = Some(Resume { at: at.saturating_add(minutes * 60), result_id, text, new_chat: false });
    (state, Action::Noop)
}

fn pause(mut state: State, reason: String, at: u64) -> (State, Action) {
    state.phase = Phase::Paused { reason: reason.clone() };
    state.pause_started_at = Some(at);
    state.pause_deadline = Some(at.saturating_add(PAUSE_SECONDS));
    (state, Action::NotifyPaused { reason })
}

pub fn advance(mut state: State, event: Event) -> (State, Action) {
    if matches!(state.phase, Phase::Stopped { .. }) {
        return (state, Action::Noop);
    }
    if matches!(event, Event::CommandOff) {
        return stop(state, "disabled by human");
    }
    match event {
        Event::HumanInput { at } => {
            if state.pause_deadline.is_some_and(|deadline| at >= deadline) {
                return stop(state, "pause expired");
            }
            if let Some(started) = state.pause_started_at.take() {
                state.last_progress_at = state.last_progress_at.saturating_add(at.saturating_sub(started.max(state.last_progress_at)));
            }
            state.pause_deadline = None;
            state.resume = None;
            state.outage_waits = 0;
            state.broken_turns = 0;
            state.idle_turns = 0;
            state.correction_count = 0;
            state.repeats = 0;
            state.returned_claims = 0;
            state.series_from = state.results.len();
            state.phase = Phase::Waiting;
        }
        Event::StartBlocked { reason, at } if matches!(state.phase, Phase::Waiting) => {
            return pause(state, reason, at);
        }
        Event::ResultCompleted { id, fingerprint, at } if matches!(state.phase, Phase::Waiting) => {
            if state.results.iter().any(|(seen, _)| *seen == id) { return (state, Action::Noop); }
            let fingerprint = digest(&fingerprint);
            let seen = state.results.iter().skip(state.series_from).any(|(_, seen)| *seen == fingerprint);
            state.repeats = if seen { state.repeats + 1 } else { 0 };
            state.owner_stop_refused = false;
            state.broken_turns = 0;
            state.results.push((id.clone(), fingerprint));
            state.last_progress_at = at;
            if state.repeats + 1 >= MAX_SAME_RESULTS {
                return pause(state, format!("{MAX_SAME_RESULTS} хода подряд без изменений; напишите в сессию, что делать дальше"), at);
            }
            state.phase = Phase::Reviewing { result_id: id.clone() };
            return (state, Action::RequestReview { result_id: id });
        }
        Event::VerdictReceived { result_id, verdict, claimed, at }
            if state.phase == (Phase::Reviewing { result_id: result_id.clone() }) => {
            state.last_progress_at = at;
            match verdict {
                Verdict::Done => return stop(state, "done"),
                Verdict::OwnerStop(_) => return stop(state, OWNER_STOP),
                Verdict::NewChat(_) => return stop(state, MOVED),
                Verdict::Blocked(reason) => {
                    return pause(state, reason, at);
                }
                Verdict::Wait(text) => return hold(state, result_id, text, at),
                Verdict::Continue(text) => {
                    state.outage_waits = 0;
                    if claimed && state.returned_claims >= MAX_RETURNED_CLAIMS {
                        return pause(state, format!("исполнитель {MAX_RETURNED_CLAIMS} раз заявил, что закончил, и каждый раз не всё сделано; последнее: {text}"), at);
                    }
                    state.returned_claims += usize::from(claimed);
                    return correct(state, result_id, text, at);
                }
            }
        }
        Event::OwnerStopRefused { result_id, at }
            if state.phase == (Phase::Reviewing { result_id: result_id.clone() }) => {
            state.last_progress_at = at;
            if state.owner_stop_refused {
                return pause(state, "лидер дважды сообщил, что работу остановил владелец, но такого сообщения нет".into(), at);
            }
            state.owner_stop_refused = true;
            return (state, Action::RequestReview { result_id });
        }
        Event::CorrectionConfirmed { result_id, at } => {
            if let Some(c) = state.corrections.iter_mut().find(|c| c.result_id == result_id && !c.confirmed) {
                c.confirmed = true;
                state.correction_count += 1;
                state.last_progress_at = at;
            }
        }
        Event::Tick { at } if state.resume.as_ref().is_some_and(|resume| at >= resume.at) => {
            if let Some(resume) = state.resume.take() {
                if resume.new_chat { return stop(state, MOVED); }
                state.pause_started_at = None;
                state.pause_deadline = None;
                state.last_progress_at = at;
                return correct(state, resume.result_id, resume.text, at);
            }
        }
        Event::TurnBrokeOff { input, at } if matches!(state.phase, Phase::Waiting) => {
            state.broken_turns += 1;
            state.idle_since = None;
            state.last_progress_at = at;
            if state.broken_turns > MAX_BROKEN_TURNS {
                return pause(state, format!("ответ обрывается {} раза подряд; напишите в сессию, что делать дальше", MAX_BROKEN_TURNS + 1), at);
            }
            return correct(state, format!("broke-off:{input}"), GO_ON_AFTER_BREAK.into(), at);
        }
        Event::TurnWithoutCall { id, at } if matches!(state.phase, Phase::Waiting) => {
            state.idle_turns += 1;
            state.broken_turns = 0;
            state.last_progress_at = at;
            return correct(state, id, CALL_NOW.into(), at);
        }
        // The leader has judged the answer, or it is the first one of the chat and nothing was asked about it.
        Event::MoveChat { id, text, wait_s, at }
            if state.phase == (Phase::Reviewing { result_id: id.clone() }) || state.phase == Phase::Waiting && state.results.is_empty() => {
            state.last_progress_at = at;
            if wait_s == 0 { return stop(state, MOVED); }
            let (mut state, _) = pause(state, QUIET.into(), at);
            state.resume = Some(Resume { at: at.saturating_add(wait_s), result_id: id, text, new_chat: true });
            return (state, Action::Noop);
        }
        Event::TurnFailed => return stop(state, "turn failed"),
        Event::TimedOut if !matches!(state.phase, Phase::Paused { .. }) => return stop(state, "progress timed out"),
        Event::LeaderTimedOut if !matches!(state.phase, Phase::Paused { .. }) => return stop(state, "leader timed out"),
        Event::PauseExpired { at } if state.pause_deadline.is_some_and(|deadline| at >= deadline) => return stop(state, "pause expired"),
        _ => {}
    }
    (state, Action::Noop)
}
