//! Effect executor plan. Pure: intents, backoff state and flags in, one step out.
//! Edges perform each step through the existing functions listed in
//! docs/design/autopilot-glue.md (ask queue, native submit, callbacks, cancel).
use super::{
    ask_queue::{self, Ask, Queue, Role},
    backoff::{self, Backoff, Poll},
    tick::{Effect, Intent},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Join the per-session ask queue; the head of that session owns the chat turn.
    Enqueue(Ask),
    /// Send into the existing working tab with the intent's delivery key.
    Deliver { key: String, text: String },
    /// Post the pause notice into the working chat under the intent's key.
    Notify { key: String, text: String },
    /// Callback to the Claude project thread, keyed by the pause episode.
    Callback { key: String, thread: String, reason: String },
    /// Release the run through the existing cancel path.
    Stop { run_key: String, reason: String },
    /// Wait on the stored backoff deadline; no request is made before it.
    Wait { until_ms: u64 },
}

pub fn pause_text(reason: &str) -> String {
    format!("Автопилот на паузе: {reason}")
}

pub fn step(intent: &Intent) -> Step {
    match &intent.effect {
        Effect::AskSummarizer { session, prompt, .. } => enqueue(intent, session, Role::Summarizer, prompt),
        Effect::AskLeader { session, prompt, .. } => enqueue(intent, session, Role::Leader, prompt),
        Effect::SendCorrection { text, delivery_key } => Step::Deliver {
            key: delivery_key.clone(),
            text: text.clone(),
        },
        Effect::NotifyPaused(reason) => Step::Notify {
            key: intent.key.clone(),
            text: pause_text(reason),
        },
        Effect::CallbackClaude { thread, reason } => Step::Callback {
            key: intent.key.clone(),
            thread: thread.clone(),
            reason: reason.clone(),
        },
        Effect::StopRun { run_key, reason } => Step::Stop {
            run_key: run_key.clone(),
            reason: reason.clone(),
        },
        Effect::Backoff { until } => Step::Wait { until_ms: *until },
    }
}

fn enqueue(intent: &Intent, session: &str, role: Role, prompt: &str) -> Step {
    Step::Enqueue(Ask {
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

/// Discovery stays off unless the explicit flag value is given.
pub fn discovery_enabled(flag: Option<&str>) -> bool {
    matches!(flag, Some("1" | "true"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn intent(key: &str, effect: Effect) -> Intent {
        Intent { key: key.into(), effect, receipt: None }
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
                Step::Deliver { key: "dk".into(), text: "t".into() },
            ),
            (
                Effect::NotifyPaused("clarify".into()),
                Step::Notify { key: "k".into(), text: "Автопилот на паузе: clarify".into() },
            ),
            (
                Effect::CallbackClaude { thread: "th".into(), reason: "why".into() },
                Step::Callback { key: "k".into(), thread: "th".into(), reason: "why".into() },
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

    #[test]
    fn autopilot_discovery_is_off_by_default() {
        for (flag, expected) in [(None, false), (Some(""), false), (Some("0"), false), (Some("1"), true), (Some("true"), true)] {
            assert_eq!(discovery_enabled(flag), expected, "{flag:?}");
        }
    }
}
