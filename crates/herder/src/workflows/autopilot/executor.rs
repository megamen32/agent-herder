//! Effect executor plan. Pure: intents, backoff state and flags in, one step out.
//! Edges perform each step through the existing functions listed in
//! docs/design/autopilot-glue.md (ask queue, native submit, callbacks, cancel).
use super::{
    ask_queue::{self, Ask, Queue, Role},
    ask_run,
    backoff::{self, Backoff, Poll},
    tick::{Effect, Intent},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Join the per-session ask queue; the head of that session owns the chat turn.
    Enqueue(Ask),
    /// Reconcile an ask whose delivery receipt is unknown by reading its role chat.
    Reconcile(Ask),
    /// Send into the existing working tab with the intent's delivery key.
    Deliver { key: String, text: String, model: Option<String> },
    /// Post the pause notice into the working chat under the intent's key.
    Notify { key: String, text: String, model: Option<String> },
    /// Callback to the Claude project thread: the pause notice or the end-of-run text.
    Callback { key: String, thread: String, text: String },
    /// Open a new chat of the same account with `text` as its first message.
    Open { key: String, text: String, model: Option<String> },
    /// Release the run through the existing cancel path.
    Stop { run_key: String, reason: String },
    /// Wait on the stored backoff deadline; no request is made before it.
    Wait { until_ms: u64 },
    /// Admit the claimed start that has no job record yet. Not an effect of an intent: the
    /// tick claims the start, and `live_run` performs the admission with the store it owns.
    Admit { run_key: String },
}

pub fn pause_text(reason: &str) -> String {
    format!("Автопилот на паузе: {reason}")
}

pub fn step(intent: &Intent) -> Step {
    let model = intent.handed.as_ref().and_then(|handed| handed.model.clone());
    match &intent.effect {
        Effect::AskSummarizer { session, prompt, .. } => enqueue(intent, session, Role::Summarizer, prompt),
        Effect::AskLeader { session, prompt, .. } => enqueue(intent, session, Role::Leader, prompt),
        Effect::SendCorrection { text, delivery_key } => Step::Deliver {
            key: send_key(delivery_key, intent.attempts),
            text: text.clone(),
            model,
        },
        Effect::NotifyPaused(reason) => Step::Notify {
            key: send_key(&intent.key, intent.attempts),
            text: pause_text(reason),
            model,
        },
        Effect::CallbackClaude { thread, reason } => Step::Callback {
            key: intent.key.clone(),
            thread: thread.clone(),
            text: pause_text(reason),
        },
        Effect::CallbackFinish { thread, text, .. } => Step::Callback {
            key: intent.key.clone(),
            thread: thread.clone(),
            text: text.clone(),
        },
        Effect::OpenChat { text, .. } => Step::Open { key: intent.key.clone(), text: text.clone(), model },
        Effect::StopRun { run_key, reason } => Step::Stop {
            run_key: run_key.clone(),
            reason: reason.clone(),
        },
        Effect::Backoff { until } => Step::Wait { until_ms: *until },
    }
}

/// Pure: the request key of a message after `refused` sends that provably reached nothing. A refused key is
/// spent (the owner answers it with the same refusal), so each such refusal moves to a new one; an unknown
/// outcome keeps its key and is only asked about. The first key is the intent's own.
pub fn send_key(key: &str, refused: u32) -> String {
    ask_run::run_key(key, refused.saturating_add(1))
}

/// Pure: the key that follows a refused `key`, and how many refusals that makes. The key itself carries the count.
pub fn next_send_key(key: &str) -> (String, u32) {
    let (base, attempt) = key
        .rsplit_once(":attempt:")
        .and_then(|(base, attempt)| Some((base, attempt.parse::<u32>().ok()?)))
        .unwrap_or((key, 1));
    (send_key(base, attempt), attempt)
}

fn enqueue(intent: &Intent, session: &str, role: Role, prompt: &str) -> Step {
    Step::Enqueue(Ask {
        key: intent.key.clone(),
        session: session.to_owned(),
        role,
        prompt: prompt.to_owned(),
    })
}

/// Pure: inspect the role chat before deciding whether an unknown delivery may be repeated.
pub(super) fn reconcile(intent: &Intent, session: &str, role: Role, prompt: &str) -> Step {
    Step::Reconcile(Ask {
        key: intent.key.clone(),
        session: session.to_owned(),
        role,
        prompt: prompt.to_owned(),
    })
}

/// A background request may run only when the stored backoff deadline has passed.
pub fn gate(state: Backoff, now_ms: u64) -> Option<u64> {
    match backoff::poll(state, now_ms) {
        Poll::Now => None,
        Poll::Pause(ms) => Some(ms),
    }
}

/// The ask may be sent only when it is the head of its session in the shared queue.
pub fn owns_turn(queue: &Queue, session: &str, key: &str) -> bool {
    ask_queue::next(queue, session).is_some_and(|ask| ask.key == key)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn intent(key: &str, effect: Effect) -> Intent {
        Intent { key: key.into(), effect, receipt: None, attempts: 0, handed: None }
    }

    #[test]
    fn autopilot_effects_map_to_existing_edges() {
        let ask = |role| Ask { key: "k".into(), session: "s".into(), role, prompt: "p".into() };
        let cases = [
            (
                Effect::AskSummarizer { session: "s".into(), result_id: "r".into(), prompt: "p".into() },
                Step::Enqueue(ask(Role::Summarizer)),
            ),
            (
                Effect::AskLeader { session: "s".into(), result_id: "r".into(), prompt: "p".into() },
                Step::Enqueue(ask(Role::Leader)),
            ),
            (
                Effect::SendCorrection { text: "t".into(), delivery_key: "dk".into() },
                Step::Deliver { key: "dk".into(), text: "t".into(), model: None },
            ),
            (
                Effect::NotifyPaused("clarify".into()),
                Step::Notify { key: "k".into(), text: "Автопилот на паузе: clarify".into(), model: None },
            ),
            (
                Effect::CallbackClaude { thread: "th".into(), reason: "why".into() },
                Step::Callback { key: "k".into(), thread: "th".into(), text: "Автопилот на паузе: why".into() },
            ),
            (
                Effect::CallbackFinish { run_key: "rk".into(), thread: "th".into(), text: "end".into() },
                Step::Callback { key: "k".into(), thread: "th".into(), text: "end".into() },
            ),
            (
                Effect::StopRun { run_key: "rk".into(), reason: "off".into() },
                Step::Stop { run_key: "rk".into(), reason: "off".into() },
            ),
            (Effect::Backoff { until: 42 }, Step::Wait { until_ms: 42 }),
        ];
        for (effect, expected) in cases {
            assert_eq!(step(&intent("k", effect)), expected);
        }
    }

    #[test]
    fn autopilot_next_send_key_table() {
        let cases = [("k", ("k:attempt:2", 1)), ("k:attempt:2", ("k:attempt:3", 2)), ("k:attempt:x", ("k:attempt:x:attempt:2", 1))];
        for (key, (next, refusals)) in cases {
            assert_eq!(next_send_key(key), (next.to_owned(), refusals), "{key}");
        }
    }

    #[test]
    fn autopilot_send_key_table() {
        for (refused, expected) in [(0, "k"), (1, "k:attempt:2"), (2, "k:attempt:3")] {
            assert_eq!(send_key("k", refused), expected);
            let notice = Intent { attempts: refused, ..intent("k", Effect::NotifyPaused("p".into())) };
            assert_eq!(step(&notice), Step::Notify { key: expected.into(), text: pause_text("p"), model: None });
        }
    }

    #[test]
    fn autopilot_gate_waits_only_before_deadline() {
        let state = Backoff { failures: 1, until_ms: 1000 };
        for (now, expected) in [(0, Some(1000)), (999, Some(1)), (1000, None), (5000, None)] {
            assert_eq!(gate(state, now), expected, "now={now}");
        }
        assert_eq!(gate(Backoff::default(), 0), None);
    }

    #[test]
    fn autopilot_only_session_head_may_send() {
        let mut queue = Queue::default();
        for (key, session) in [("a", "shared"), ("b", "shared"), ("c", "other")] {
            queue = ask_queue::enqueue(&queue, Ask {
                key: key.into(),
                session: session.into(),
                role: Role::Leader,
                prompt: String::new(),
            })
            .unwrap();
        }
        for (session, key, expected) in [
            ("shared", "a", true),
            ("shared", "b", false),
            ("other", "c", true),
            ("missing", "a", false),
        ] {
            assert_eq!(owns_turn(&queue, session, key), expected, "{session}/{key}");
        }
    }
}
