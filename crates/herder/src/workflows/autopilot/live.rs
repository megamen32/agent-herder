//! Live chat step. `plan` is pure: tick decides, executor maps each new intent to a Step.
//! `execute` is the only effect loop and dispatches each Step to an edge that wraps an
//! existing function (see docs/design/autopilot-glue.md). No edge is wired in production yet.
use super::{
    ask_queue::Ask,
    executor::{self, Step},
    tick::{self, Effect, Intent, Observation},
    ChatRecord,
};
use std::collections::HashSet;

/// Pure: returns the next record and the Steps for intents this tick produced, in order.
/// Intents already pending before the tick are not returned again: they were handed out earlier.
pub fn plan(chat: ChatRecord, observation: Observation<'_>, now_ms: u64) -> (ChatRecord, Vec<Step>) {
    let known: HashSet<String> = chat.runtime.pending.iter().map(|intent| intent.key.clone()).collect();
    let (next, effects) = tick::tick(chat, observation, now_ms);
    let fresh: Vec<Step> = next
        .runtime
        .pending
        .iter()
        .filter(|intent| !known.contains(&intent.key))
        .map(executor::step)
        .collect();
    let waits = effects
        .iter()
        .filter(|effect| matches!(effect, Effect::Backoff { .. }))
        .map(|effect| executor::step(&Intent { key: String::new(), effect: effect.clone(), receipt: None }));
    let steps = fresh.into_iter().chain(waits).collect();
    (next, steps)
}

/// One method per Step kind. Each implementation wraps an existing function and must be
/// idempotent by key: a Step may be handed out again after a crash, never resent blindly.
pub trait Edges {
    fn enqueue(&self, ask: &Ask) -> Result<(), String>;
    fn deliver(&self, key: &str, text: &str) -> Result<(), String>;
    fn notify(&self, key: &str, text: &str) -> Result<(), String>;
    fn callback(&self, key: &str, thread: &str, reason: &str) -> Result<(), String>;
    fn stop(&self, run_key: &str, reason: &str) -> Result<(), String>;
}

/// Runs every step in order. A failed step does not stop later steps: each carries its own key.
pub fn execute(edges: &dyn Edges, steps: &[Step]) -> Vec<Result<(), String>> {
    steps
        .iter()
        .map(|step| match step {
            Step::Enqueue(ask) => edges.enqueue(ask),
            Step::Deliver { key, text } => edges.deliver(key, text),
            Step::Notify { key, text } => edges.notify(key, text),
            Step::Callback { key, thread, reason } => edges.callback(key, thread, reason),
            Step::Stop { run_key, reason } => edges.stop(run_key, reason),
            Step::Wait { .. } => Ok(()),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::autopilot::{ask_queue::Role, tick::Runtime};

    fn empty() -> ChatRecord {
        ChatRecord::new("maha", "chat-1")
    }

    #[test]
    fn autopilot_live_plan_without_observation_produces_no_steps() {
        let (next, steps) = plan(empty(), Observation::Missing, 0);
        assert!(steps.is_empty());
        assert_eq!(next.version, 1);
        assert!(next.runtime.pending.is_empty());
    }

    #[test]
    fn autopilot_live_plan_keeps_pending_intents_out_of_steps() {
        let mut chat = empty();
        chat.runtime = Runtime {
            pending: vec![Intent {
                key: "old".into(),
                effect: Effect::NotifyPaused("earlier".into()),
                receipt: None,
            }],
            ..Runtime::default()
        };
        let (next, steps) = plan(chat, Observation::Missing, 0);
        assert!(steps.is_empty());
        assert_eq!(next.runtime.pending.len(), 1);
    }

    #[derive(Default)]
    struct Log {
        calls: std::cell::RefCell<Vec<String>>,
        fail_deliver: bool,
    }

    impl Edges for Log {
        fn enqueue(&self, ask: &Ask) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("enqueue:{}:{:?}", ask.key, ask.role));
            Ok(())
        }
        fn deliver(&self, key: &str, text: &str) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("deliver:{key}:{text}"));
            if self.fail_deliver { Err("refused".into()) } else { Ok(()) }
        }
        fn notify(&self, key: &str, text: &str) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("notify:{key}:{text}"));
            Ok(())
        }
        fn callback(&self, key: &str, thread: &str, reason: &str) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("callback:{key}:{thread}:{reason}"));
            Ok(())
        }
        fn stop(&self, run_key: &str, reason: &str) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("stop:{run_key}:{reason}"));
            Ok(())
        }
    }

    #[test]
    fn autopilot_live_execute_dispatches_each_step_in_order_and_continues_after_failure() {
        let log = Log { fail_deliver: true, ..Log::default() };
        let steps = vec![
            Step::Enqueue(Ask { key: "a".into(), session: "s".into(), role: Role::Leader, prompt: String::new() }),
            Step::Deliver { key: "d".into(), text: "fix".into() },
            Step::Notify { key: "n".into(), text: "pause".into() },
            Step::Callback { key: "c".into(), thread: "t".into(), reason: "why".into() },
            Step::Stop { run_key: "r".into(), reason: "off".into() },
            Step::Wait { until_ms: 9 },
        ];
        let results = execute(&log, &steps);
        assert_eq!(
            results,
            vec![Ok(()), Err("refused".to_string()), Ok(()), Ok(()), Ok(()), Ok(())],
        );
        assert_eq!(
            *log.calls.borrow(),
            vec!["enqueue:a:Leader", "deliver:d:fix", "notify:n:pause", "callback:c:t:why", "stop:r:off"],
        );
    }
}
