//! Live chat step. `plan` is pure: tick decides, executor maps each new intent to a Step.
//! `execute` is the only effect loop and dispatches each Step to an edge that wraps an
//! existing function (see docs/design/autopilot-glue.md). The production implementation is
//! `production_edges::Production`; its unwired methods answer with an explicit error.
use super::{
    ask_queue::Ask,
    executor::{self, Step},
    chat_level, effect_receipt, live_admit, new_chat, prompts, session_source, stop_receipt,
    tick::{self, Effect, Handed, Intent, Observation},
    ChatRecord,
};
use std::collections::HashSet;

/// How the messages of an account are written, from its settings.
#[derive(Clone, Copy, Debug, Default)]
pub struct Voice<'a> {
    /// The app the corrections name.
    pub mention: Option<&'a str>,
    /// The model label every message goes out on.
    pub model: Option<&'a str>,
    /// The level of the person's turn as the page shows it now (`chat_level`), to remember.
    pub seen: Option<&'a str>,
}

/// Pure: returns the next record and the Steps for intents this tick produced, in order, then an
/// `Admit` Step when the record holds a claimed start without a job record. Stops and callbacks owed
/// by an earlier save come first, so an unfinished one is handed out again on the next tick.
/// Other intents already pending before the tick are not returned again: they were handed out earlier.
pub fn plan(chat: ChatRecord, observation: Observation<'_>, now_ms: u64) -> (ChatRecord, Vec<Step>) {
    plan_with(chat, observation, now_ms, false, Voice::default())
}

/// Pure: `plan` with the delivery policy of the chat's transport. `redeliver` (session transport) hands
/// out again every delivery and notice without a receipt, under its own key: the chat dedups by key.
/// A callback is handed out at most `CALLBACK_ATTEMPTS` times; the save counts each handout, and a
/// callback past the limit is dropped (`exhausted_keys` names it for the sweep warning).
/// A correction made by this tick names the app of `voice`; the record keeps that text and the model it goes out on, so
/// a repeat is the same message even when the settings changed in between.
pub fn plan_with(chat: ChatRecord, observation: Observation<'_>, now_ms: u64, redeliver: bool, voice: Voice<'_>) -> (ChatRecord, Vec<Step>) {
    let chat = hand(chat_level::remember(drop_exhausted(chat), voice.seen), voice.model);
    let known: HashSet<String> = chat.runtime.pending.iter().chain(&chat.runtime.callbacks).map(|intent| intent.key.clone()).collect();
    let owed: Vec<Step> = stop_receipt::owed_steps(&chat.runtime.pending)
        .into_iter()
        .chain(effect_receipt::owed_callbacks(&chat.runtime.callbacks))
        .collect();
    let (mut next, effects) = tick::tick(chat, observation, now_ms);
    for intent in next.runtime.pending.iter_mut().filter(|intent| !known.contains(&intent.key)) {
        if let Effect::SendCorrection { text, .. } = &mut intent.effect {
            *text = prompts::with_mention(voice.mention, text);
        }
    }
    let mut next = hand(next, voice.model);
    // Redelivery reads the record the tick left: a correction the tick removed (an off, the end of the run) is not sent.
    let redelivery = if redeliver { redelivery_steps(&next.runtime.pending, &known) } else { vec![] };
    let fresh: Vec<Step> = next
        .runtime
        .pending
        .iter()
        .chain(&next.runtime.callbacks)
        .filter(|intent| !known.contains(&intent.key))
        .map(executor::step)
        .collect();
    let handed: HashSet<String> = owed.iter().chain(&fresh).filter_map(callback_key).collect();
    for intent in next.runtime.callbacks.iter_mut().filter(|intent| handed.contains(&intent.key)) {
        intent.attempts = intent.attempts.saturating_add(1);
    }
    let waits = effects
        .iter()
        .filter(|effect| matches!(effect, Effect::Backoff { .. }))
        .map(|effect| executor::step(&Intent { key: String::new(), effect: effect.clone(), receipt: None, attempts: 0, handed: None }));
    let admit = live_admit::decide(&next).map(|run_key| Step::Admit { run_key });
    let steps = owed.into_iter().chain(redelivery).chain(fresh).chain(waits).chain(admit).collect();
    (next, steps)
}

/// Pure: the record whose messages go out on `model`. One already handed out under its key keeps the model it had.
fn hand(mut chat: ChatRecord, model: Option<&str>) -> ChatRecord {
    for intent in chat.runtime.pending.iter_mut().chain(&mut chat.runtime.callbacks) {
        let message = matches!(intent.effect, Effect::SendCorrection { .. } | Effect::NotifyPaused(_) | Effect::OpenChat { .. });
        if message && intent.receipt.is_none() {
            intent.handed.get_or_insert_with(|| Handed { model: model.map(str::to_owned) });
        }
    }
    chat
}

/// Pure: the record without the callbacks that used up their attempts. A new chat that never opened leaves the
/// report of its run in its place.
fn drop_exhausted(mut chat: ChatRecord) -> ChatRecord {
    let exhausted = |intent: &Intent| session_source::callback_exhausted(intent.attempts);
    let reports: Vec<Intent> = chat.runtime.callbacks.iter().filter(|intent| exhausted(intent)).filter_map(new_chat::report).collect();
    chat.runtime.callbacks.retain(|intent| !exhausted(intent));
    chat.runtime.callbacks.extend(reports);
    chat
}

/// Pure: the keys of the callbacks `plan_with` drops: the ones that used up their attempts.
pub fn exhausted_keys(callbacks: &[Intent]) -> Vec<String> {
    callbacks.iter().filter(|intent| session_source::callback_exhausted(intent.attempts)).map(|intent| intent.key.clone()).collect()
}

/// Pure: the key of a callback step, None for any other step.
fn callback_key(step: &Step) -> Option<String> {
    match step {
        Step::Callback { key, .. } | Step::Open { key, .. } => Some(key.clone()),
        _ => None,
    }
}

/// Pure: the deliveries and notices without a receipt that were pending before the tick (`known`) and
/// are still pending after it, as the steps that hand them out again.
fn redelivery_steps(after: &[Intent], known: &HashSet<String>) -> Vec<Step> {
    after
        .iter()
        .filter(|intent| known.contains(&intent.key) && intent.receipt.is_none())
        .filter(|intent| matches!(intent.effect, Effect::SendCorrection { .. } | Effect::NotifyPaused(_)))
        .map(executor::step)
        .collect()
}

/// One method per Step kind. Each implementation wraps an existing function and must be
/// idempotent by key: a Step may be handed out again after a crash, never resent blindly.
/// `deliver` and `notify` answer with the id of the message the chat accepted, when they have one.
pub trait Edges {
    async fn enqueue(&self, ask: &Ask) -> Result<(), String>;
    async fn reconcile(&self, _ask: &Ask, _now_ms: u64) -> Result<(), String> {
        Err("role-chat reconciliation is not wired for this edge".into())
    }
    async fn deliver(&self, key: &str, text: &str, model: Option<&str>) -> Result<Option<String>, String>;
    async fn notify(&self, key: &str, text: &str, model: Option<&str>) -> Result<Option<String>, String>;
    async fn callback(&self, key: &str, thread: &str, text: &str) -> Result<(), String>;
    async fn stop(&self, run_key: &str, reason: &str) -> Result<(), String>;
    /// Opens a new chat of the same account with `text` as its first message.
    async fn open(&self, key: &str, text: &str, model: Option<&str>) -> Result<(), String>;
}

/// Runs every step in order, one outcome per step: the message id of a delivery, or nothing.
/// A failed step does not stop later steps: each carries its own key.
pub async fn execute<E: Edges>(edges: &E, steps: &[Step]) -> Vec<Result<Option<String>, String>> {
    execute_at(edges, steps, crate::workflows::util::unix_ms()).await
}

pub async fn execute_at<E: Edges>(edges: &E, steps: &[Step], now_ms: u64) -> Vec<Result<Option<String>, String>> {
    let mut results = Vec::with_capacity(steps.len());
    for step in steps {
        results.push(match step {
            Step::Enqueue(ask) => edges.enqueue(ask).await.map(|()| None),
            Step::Reconcile(ask) => edges.reconcile(ask, now_ms).await.map(|()| None),
            Step::Deliver { key, text, model } => edges.deliver(key, text, model.as_deref()).await,
            Step::Notify { key, text, model } => edges.notify(key, text, model.as_deref()).await,
            Step::Callback { key, thread, text } => edges.callback(key, thread, text).await.map(|()| None),
            Step::Stop { run_key, reason } => edges.stop(run_key, reason).await.map(|()| None),
            Step::Open { key, text, model } => edges.open(key, text, model.as_deref()).await.map(|()| None),
            // Wait is a timer owned by the caller; Admit needs the workflow store and is run by
            // `live_run::run_once` after the save, so `execute` has nothing to do for either.
            Step::Wait { .. } | Step::Admit { .. } => Ok(None),
        });
    }
    results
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
                attempts: 0,
                handed: None,
            }],
            ..Runtime::default()
        };
        let (next, steps) = plan(chat, Observation::Missing, 0);
        assert!(steps.is_empty());
        assert_eq!(next.runtime.pending.len(), 1);
    }

    #[test]
    fn autopilot_live_plan_adds_admit_for_a_claimed_start_without_a_run() {
        let mut chat = empty();
        chat.active = Some(crate::workflows::autopilot::Active {
            start: crate::workflows::autopilot::Start {
                command_id: "cmd".into(),
                manual_key: "k1".into(),
                hint: None,
                goal: None,
                preceding: vec![],
                previous_answer: None,
                blocked_reason: None,
                moves: 0,
            },
            off_requested: false,
            run_id: None,
        });
        let (_, steps) = plan(chat.clone(), Observation::Missing, 0);
        assert_eq!(steps, vec![Step::Admit { run_key: "k1".into() }]);
        chat.active.as_mut().unwrap().run_id = Some("job-1".into());
        let (_, steps) = plan(chat, Observation::Missing, 0);
        assert!(steps.is_empty());
    }

    #[test]
    fn autopilot_live_plan_hands_out_an_owed_stop_until_its_receipt() {
        use crate::workflows::autopilot::tick::Runtime;
        let stop = |receipt: Option<&str>| Intent {
            key: "run-a:stop".into(),
            effect: Effect::StopRun { run_key: "run-a".into(), reason: "done".into() },
            receipt: receipt.map(str::to_owned),
            attempts: 0,
            handed: None,
        };
        let owed_step = Step::Stop { run_key: "run-a".into(), reason: "done".into() };
        for (pending, expected) in [
            (vec![stop(None)], vec![owed_step.clone()]),
            (vec![stop(Some("stopped"))], vec![]),
            (vec![], vec![]),
        ] {
            let mut chat = empty();
            chat.runtime = Runtime { pending, ..Runtime::default() };
            let (_, steps) = plan(chat, Observation::Missing, 0);
            assert_eq!(steps, expected);
        }
    }

    #[derive(Default)]
    struct Log {
        calls: std::cell::RefCell<Vec<String>>,
        fail_deliver: bool,
    }

    impl Edges for Log {
        async fn open(&self, _: &str, _: &str, _: Option<&str>) -> Result<(), String> {
            unreachable!("no new chat in this test")
        }

        async fn enqueue(&self, ask: &Ask) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("enqueue:{}:{:?}", ask.key, ask.role));
            Ok(())
        }
        async fn reconcile(&self, ask: &Ask, _: u64) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("reconcile:{}:{:?}", ask.key, ask.role));
            Ok(())
        }
        async fn deliver(&self, key: &str, text: &str, _: Option<&str>) -> Result<Option<String>, String> {
            self.calls.borrow_mut().push(format!("deliver:{key}:{text}"));
            if self.fail_deliver { Err("refused".into()) } else { Ok(Some("msg-1".into())) }
        }
        async fn notify(&self, key: &str, text: &str, _: Option<&str>) -> Result<Option<String>, String> {
            self.calls.borrow_mut().push(format!("notify:{key}:{text}"));
            Ok(None)
        }
        async fn callback(&self, key: &str, thread: &str, text: &str) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("callback:{key}:{thread}:{text}"));
            Ok(())
        }
        async fn stop(&self, run_key: &str, reason: &str) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("stop:{run_key}:{reason}"));
            Ok(())
        }
    }

    fn block<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(future)
    }

    #[test]
    fn autopilot_live_execute_dispatches_each_step_in_order_and_continues_after_failure() {
        let log = Log { fail_deliver: true, ..Log::default() };
        let steps = vec![
            Step::Enqueue(Ask { key: "a".into(), session: "s".into(), role: Role::Leader, prompt: String::new() }),
            Step::Deliver { key: "d".into(), text: "fix".into(), model: None },
            Step::Notify { key: "n".into(), text: "pause".into(), model: None },
            Step::Callback { key: "c".into(), thread: "t".into(), text: "why".into() },
            Step::Stop { run_key: "r".into(), reason: "off".into() },
            Step::Wait { until_ms: 9 },
        ];
        let results = block(execute(&log, &steps));
        assert_eq!(
            results,
            vec![Ok(None), Err("refused".to_string()), Ok(None), Ok(None), Ok(None), Ok(None)],
        );
        assert_eq!(
            *log.calls.borrow(),
            vec!["enqueue:a:Leader", "deliver:d:fix", "notify:n:pause", "callback:c:t:why", "stop:r:off"],
        );
    }

    fn delivery(key: &str, receipt: Option<&str>) -> Intent {
        Intent {
            key: key.into(),
            effect: Effect::SendCorrection { text: "продолжай".into(), delivery_key: key.into() },
            receipt: receipt.map(str::to_owned),
            attempts: 0,
            handed: None,
        }
    }

    #[test]
    fn autopilot_live_plan_redelivers_unconfirmed_deliveries_only_when_asked() {
        let mut chat = empty();
        chat.runtime.pending = vec![delivery("dk-1", None), delivery("dk-2", Some("msg-2"))];
        let redeliver = Step::Deliver { key: "dk-1".into(), text: "продолжай".into(), model: None };
        let (_, steps) = plan_with(chat.clone(), Observation::Missing, 0, true, Voice::default());
        assert_eq!(steps, vec![redeliver]);
        // The tabs keep the old rule: a delivery without a receipt is never handed out again.
        let (_, steps) = plan_with(chat.clone(), Observation::Missing, 0, false, Voice::default());
        assert!(steps.is_empty());
        assert_eq!(plan(chat, Observation::Missing, 0).1, steps);
    }

    #[test]
    fn autopilot_live_hand_keeps_the_model_of_a_message_already_handed_out() {
        let handed = |model: Option<&str>| Some(Handed { model: model.map(str::to_owned) });
        for (name, before, receipt, setting, expected) in [
            ("first handout", None, None, Some("medium"), handed(Some("medium"))),
            ("first handout on the default model", None, None, None, handed(None)),
            ("the setting was removed", handed(Some("medium")), None, None, handed(Some("medium"))),
            ("the setting was added", handed(None), None, Some("medium"), handed(None)),
            ("already in the chat", None, Some("msg-1"), Some("medium"), None),
        ] {
            let mut chat = empty();
            chat.runtime.pending = vec![Intent { handed: before, ..delivery("dk-1", receipt) }];
            assert_eq!(hand(chat, setting).runtime.pending[0].handed, expected, "{name}");
        }
        let mut stop = empty();
        let effect = Effect::StopRun { run_key: "run-a".into(), reason: "done".into() };
        stop.runtime.pending = vec![Intent { effect, ..delivery("stop", None) }];
        assert_eq!(hand(stop, Some("medium")).runtime.pending[0].handed, None, "not a message");
    }

    #[test]
    fn autopilot_live_plan_redelivery_skips_a_correction_the_tick_removed() {
        let mut off = empty();
        off.active = Some(crate::workflows::autopilot::Active {
            start: crate::workflows::autopilot::Start {
                command_id: "cmd".into(),
                manual_key: "run-a".into(),
                hint: None,
                goal: None,
                preceding: vec![],
                previous_answer: None,
                blocked_reason: None,
                moves: 0,
            },
            off_requested: true,
            run_id: None,
        });
        let mut still_running = off.clone();
        still_running.active.as_mut().unwrap().off_requested = false;
        let cases = [
            // an unconfirmed correction and an off written before the tick: the correction is not sent
            ("off after an unconfirmed correction", off, true, vec![]),
            // an unconfirmed correction of a run that goes on: sent again with its own key
            ("run goes on", still_running.clone(), true, vec!["dk-1"]),
            // the tabs keep the old rule: no redelivery at all
            ("tabs keep the old rule", still_running, false, vec![]),
        ];
        for (name, mut chat, redeliver, expected) in cases {
            chat.runtime.pending = vec![delivery("dk-1", None)];
            let (_, steps) = plan_with(chat, Observation::Missing, 0, redeliver, Voice::default());
            let deliveries: Vec<String> = steps
                .iter()
                .filter_map(|step| match step {
                    Step::Deliver { key, .. } => Some(key.clone()),
                    _ => None,
                })
                .collect();
            assert_eq!(deliveries, expected.iter().map(|key| (*key).to_owned()).collect::<Vec<_>>(), "{name}");
        }
    }

    #[test]
    fn autopilot_live_plan_counts_callback_attempts_and_drops_after_the_limit() {
        let callback = |attempts: u32| Intent {
            key: "run-a:finish".into(),
            effect: Effect::CallbackFinish { run_key: "run-a".into(), thread: "th".into(), text: "end".into() },
            receipt: None,
            attempts,
            handed: None,
        };
        let cases: Vec<(u32, bool, u32)> = vec![
            // (attempts stored, handed out, attempts saved)
            (0, true, 1),
            (9, true, 10),
            (crate::workflows::autopilot::session_source::CALLBACK_ATTEMPTS, false, 0),
        ];
        for (stored, handed, saved) in cases {
            let mut chat = empty();
            chat.runtime.callbacks = vec![callback(stored)];
            let (next, steps) = plan_with(chat, Observation::Missing, 0, false, Voice::default());
            assert_eq!(steps.len(), usize::from(handed), "stored={stored}");
            let kept = next.runtime.callbacks.first().map_or(0, |intent| intent.attempts);
            assert_eq!(kept, saved, "stored={stored}");
            assert_eq!(next.runtime.callbacks.is_empty(), !handed, "stored={stored}");
        }
    }

    #[test]
    fn autopilot_live_plan_hands_out_an_owed_callback_until_it_is_settled() {
        let callback = Intent {
            key: "run-a:finish".into(),
            effect: Effect::CallbackFinish { run_key: "run-a".into(), thread: "th".into(), text: "end".into() },
            receipt: None,
            attempts: 0,
            handed: None,
        };
        let owed = Step::Callback { key: "run-a:finish".into(), thread: "th".into(), text: "end".into() };
        let mut chat = empty();
        chat.runtime.callbacks = vec![callback.clone()];
        let (next, steps) = plan(chat.clone(), Observation::Missing, 0);
        assert_eq!(steps, vec![owed.clone()]);
        // The handout is counted in the saved record.
        assert_eq!(next.runtime.callbacks, vec![Intent { attempts: 1, ..callback }]);
        chat.runtime.callbacks.clear();
        let (_, steps) = plan(chat, Observation::Missing, 0);
        assert!(steps.is_empty());
    }
}
