//! One run step per chat: load, plan (pure), commit by CAS, then execute the Steps.
//! Steps run only after the new record is durably saved, so a lost CAS never sends anything.
use super::{
    CasToken, ChatRecord, DiscoveryEdge, effect_receipt::{self, Confirmed}, live_admit,
    executor::Step,
    live::{self, Edges},
    tick::Observation,
    work_tabs,
};

pub const ATTEMPTS: usize = 3;

#[derive(Debug, PartialEq, Eq)]
pub enum Commit {
    Saved,
    Retry,
    Conflict,
}

/// Pure: a rejected CAS reloads and re-plans, up to ATTEMPTS; nothing is executed on a rejection.
pub fn commit_decision(saved: bool, attempt: usize) -> Commit {
    match (saved, attempt + 1 < ATTEMPTS) {
        (true, _) => Commit::Saved,
        (false, true) => Commit::Retry,
        (false, false) => Commit::Conflict,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Settled {
    /// The discovery flag is off: nothing is read or written.
    Disabled,
    /// The interrupted workflow has not yet been reopened by its scheduler.
    Deferred,
    /// Every CAS attempt lost a race; the next cron tick starts again from the stored record.
    Conflict,
    /// Saved, or nothing to save; one result per executed Step, in order.
    Ran(Vec<Result<(), String>>),
}

/// Pure: whether a planned tick has to be saved. The version moves on every plan, so it does not count as a
/// change. With a step to perform the save is made anyway: its CAS lets only one of two ticks act.
pub fn must_save(stored: Option<&ChatRecord>, next: &ChatRecord, steps: &[Step]) -> bool {
    !steps.is_empty() || stored.is_none_or(|stored| changed(stored, next))
}

/// Pure: whether two records of a chat differ in anything but their version.
pub fn changed(stored: &ChatRecord, next: &ChatRecord) -> bool {
    *next != ChatRecord { version: next.version, ..stored.clone() }
}

/// Edge: `store` is the production WorkflowEdge (CAS on the chat record); `edges` performs Steps.
pub async fn run_once<'a, S, E, F>(
    enabled: bool,
    store: &S,
    edges: &E,
    profile: &str,
    chat: &str,
    now_ms: u64,
    observe: F,
) -> Result<Settled, S::Error>
where
    S: DiscoveryEdge,
    S::Error: std::fmt::Display,
    E: Edges,
    F: Fn(&ChatRecord) -> Observation<'a>,
{
    run_once_with(enabled, store, edges, profile, chat, now_ms, false, live::Voice::default(), observe).await
}

/// `run_once` with the delivery policy of the transport: `redeliver` hands out again the deliveries
/// without a receipt (`live::plan_with`). Both production transports set it: they send
/// through herder, which dedups by key. `voice`: how the messages of the account are written.
#[allow(clippy::too_many_arguments)]
pub async fn run_once_with<'a, S, E, F>(
    enabled: bool,
    store: &S,
    edges: &E,
    profile: &str,
    chat: &str,
    now_ms: u64,
    redeliver: bool,
    voice: live::Voice<'_>,
    observe: F,
) -> Result<Settled, S::Error>
where
    S: DiscoveryEdge,
    S::Error: std::fmt::Display,
    E: Edges,
    F: Fn(&ChatRecord) -> Observation<'a>,
{
    if !enabled {
        return Ok(Settled::Disabled);
    }
    for attempt in 0..ATTEMPTS {
        let (record, token): (ChatRecord, CasToken) = store.load(profile, chat)?;
        let stored = token.existed.then(|| record.clone());
        let mut record = work_tabs::first_seen(record, token.existed, now_ms);
        if !store.prepare_tick(&mut record, now_ms)? {
            return Ok(Settled::Deferred);
        }
        let observation = observe(&record);
        let (next, steps) = live::plan_with(record, observation, now_ms, redeliver, voice);
        if !must_save(stored.as_ref(), &next, &steps) {
            return Ok(Settled::Ran(vec![]));
        }
        let saved = store.compare_and_set(&next, token)?;
        match commit_decision(saved, attempt) {
            Commit::Saved => {
                let outcomes = live::execute(edges, &steps).await;
                let confirmed = effect_receipt::confirmed(&steps, &outcomes);
                let mut results: Vec<Result<(), String>> = outcomes.into_iter().map(|outcome| outcome.map(|_| ())).collect();
                // The admit Step is performed here, where the store is: its result takes the
                // Step's own position so results still line up with the steps.
                if let Some(index) = steps.iter().position(|step| matches!(step, Step::Admit { .. })) {
                    results[index] = match live_admit::admit(store, profile, chat) {
                        Ok(outcome) => live_admit::result(&outcome),
                        Err(error) => Err(error.to_string()),
                    };
                }
                settle_effects(store, profile, chat, &steps, &confirmed, &mut results).await?;
                return Ok(Settled::Ran(results));
            }
            Commit::Retry => continue,
            Commit::Conflict => break,
        }
    }
    Ok(Settled::Conflict)
}

/// Records what the steps confirmed (stops, callbacks and delivery receipts) in the chat record with
/// one CAS. A stop or callback whose record save loses every CAS keeps its owed intent and turns its
/// step result into an error; the next tick hands it out again.
async fn settle_effects<S: DiscoveryEdge>(
    store: &S,
    profile: &str,
    chat: &str,
    steps: &[Step],
    confirmed: &Confirmed,
    results: &mut [Result<(), String>],
) -> Result<(), S::Error> {
    if *confirmed == Confirmed::default() {
        return Ok(());
    }
    let mut saved = false;
    for attempt in 0..ATTEMPTS {
        let (record, token): (ChatRecord, CasToken) = store.load(profile, chat)?;
        let Some(next) = effect_receipt::record(&record, confirmed) else {
            saved = true;
            break;
        };
        match commit_decision(store.compare_and_set(&next, token)?, attempt) {
            Commit::Saved => {
                saved = true;
                break;
            }
            Commit::Retry => continue,
            Commit::Conflict => break,
        }
    }
    if !saved {
        effect_receipt::unsaved(steps, confirmed, results);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::autopilot::ask_queue::Ask;
    use std::cell::{Cell, RefCell};

    #[test]
    fn autopilot_commit_decision_table() {
        let cases = [
            (true, 0, Commit::Saved),
            (true, ATTEMPTS - 1, Commit::Saved),
            (false, 0, Commit::Retry),
            (false, ATTEMPTS - 2, Commit::Retry),
            (false, ATTEMPTS - 1, Commit::Conflict),
        ];
        for (saved, attempt, expected) in cases {
            assert_eq!(commit_decision(saved, attempt), expected, "saved={saved} attempt={attempt}");
        }
    }

    #[test]
    fn autopilot_must_save_table() {
        let stored = ChatRecord::new("maha", "chat-1");
        let moved = ChatRecord { version: stored.version + 1, ..stored.clone() };
        let read = ChatRecord { cursor: Some("m1".into()), ..moved.clone() };
        let step = [Step::Stop { run_key: "k1".into(), reason: "off".into() }];
        for (stored, next, steps, expected) in [
            (Some(&stored), &moved, &[][..], false),
            (Some(&stored), &read, &[][..], true),
            (Some(&stored), &moved, &step[..], true),
            (None, &moved, &[][..], true),
        ] {
            assert_eq!(must_save(stored, next, steps), expected, "{next:?} {steps:?}");
        }
    }

    /// In-memory store with the same CAS rule as the workflow edge: the expected revision
    /// must match the stored one, and the new record must be exactly one revision ahead.
    struct Memory {
        stored: RefCell<ChatRecord>,
        forced_conflicts: Cell<usize>,
        loads: Cell<usize>,
    }

    impl DiscoveryEdge for Memory {
        type Error = String;
        fn load(&self, profile: &str, chat: &str) -> Result<(ChatRecord, CasToken), String> {
            self.loads.set(self.loads.get() + 1);
            let record = self.stored.borrow().clone();
            assert_eq!((record.profile.as_str(), record.chat.as_str()), (profile, chat));
            // A chat that was never saved has no version yet.
            let token = CasToken { revision: record.version, existed: record.version > 0, lifetime: None };
            Ok((record, token))
        }
        fn compare_and_set(&self, record: &ChatRecord, expected: CasToken) -> Result<bool, String> {
            if self.forced_conflicts.get() > 0 {
                self.forced_conflicts.set(self.forced_conflicts.get() - 1);
                return Ok(false);
            }
            let mut stored = self.stored.borrow_mut();
            if expected.revision != stored.version || record.version != expected.revision + 1 {
                return Ok(false);
            }
            *stored = record.clone();
            Ok(true)
        }
        fn admit(&self, start: &crate::workflows::autopilot::Start) -> Result<String, String> {
            Ok(format!("job-{}", start.manual_key))
        }
    }

    #[derive(Default)]
    struct Calls(RefCell<Vec<String>>);

    impl Edges for Calls {
        async fn open(&self, _: &str, _: &str, _: Option<&str>) -> Result<(), String> {
            unreachable!("no new chat in this test")
        }

        async fn enqueue(&self, ask: &Ask) -> Result<(), String> {
            self.0.borrow_mut().push(format!("enqueue:{}", ask.key));
            Ok(())
        }
        async fn deliver(&self, key: &str, _: &str, _: Option<&str>) -> Result<Option<String>, String> {
            self.0.borrow_mut().push(format!("deliver:{key}"));
            Ok(Some(format!("msg-{key}")))
        }
        async fn notify(&self, key: &str, _: &str, _: Option<&str>) -> Result<Option<String>, String> {
            self.0.borrow_mut().push(format!("notify:{key}"));
            Ok(None)
        }
        async fn callback(&self, key: &str, _: &str, _: &str) -> Result<(), String> {
            self.0.borrow_mut().push(format!("callback:{key}"));
            Ok(())
        }
        async fn stop(&self, run_key: &str, _: &str) -> Result<(), String> {
            self.0.borrow_mut().push(format!("stop:{run_key}"));
            Ok(())
        }
    }

    fn block<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(future)
    }

    fn memory(forced_conflicts: usize) -> Memory {
        Memory {
            stored: RefCell::new(ChatRecord::new("maha", "chat-1")),
            forced_conflicts: Cell::new(forced_conflicts),
            loads: Cell::new(0),
        }
    }

    #[test]
    fn autopilot_run_once_is_inert_when_disabled() {
        let store = memory(0);
        let calls = Calls::default();
        let settled = block(run_once(false, &store, &calls, "maha", "chat-1", 0, |_| Observation::Missing));
        assert_eq!(settled, Ok(Settled::Disabled));
        assert_eq!(store.loads.get(), 0);
        assert!(calls.0.borrow().is_empty());
    }

    #[test]
    fn autopilot_run_once_saves_then_executes_with_no_steps_for_missing_observation() {
        let store = memory(0);
        let calls = Calls::default();
        let settled = block(run_once(true, &store, &calls, "maha", "chat-1", 0, |_| Observation::Missing));
        assert_eq!(settled, Ok(Settled::Ran(vec![])));
        assert_eq!(store.stored.borrow().version, 1);
        assert_eq!(store.loads.get(), 1);
    }

    #[test]
    fn autopilot_run_once_retries_lost_cas_then_succeeds_and_conflicts_after_limit() {
        let retried = memory(ATTEMPTS - 1);
        let calls = Calls::default();
        assert_eq!(block(run_once(true, &retried, &calls, "maha", "chat-1", 0, |_| Observation::Missing)), Ok(Settled::Ran(vec![])));
        assert_eq!(retried.loads.get(), ATTEMPTS);
        assert_eq!(retried.stored.borrow().version, 1);

        let blocked = memory(ATTEMPTS);
        assert_eq!(block(run_once(true, &blocked, &calls, "maha", "chat-1", 0, |_| Observation::Missing)), Ok(Settled::Conflict));
        assert_eq!(blocked.loads.get(), ATTEMPTS);
        assert_eq!(blocked.stored.borrow().version, 0);
        assert!(calls.0.borrow().is_empty());
    }

    #[test]
    fn autopilot_run_once_admits_a_claimed_start_and_stores_its_run_id() {
        let store = memory(0);
        let mut claimed = ChatRecord::new("maha", "chat-1");
        claimed.version = 0;
        claimed.active = Some(crate::workflows::autopilot::Active {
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
        *store.stored.borrow_mut() = claimed;
        let calls = Calls::default();
        let settled = block(run_once(true, &store, &calls, "maha", "chat-1", 0, |_| Observation::Missing));
        assert_eq!(settled, Ok(Settled::Ran(vec![Ok(())])));
        let stored = store.stored.borrow();
        assert_eq!(stored.active.as_ref().unwrap().run_id.as_deref(), Some("job-k1"));
        // One revision for the tick's save, one for the admission's CAS.
        assert_eq!(stored.version, 2);
    }

    fn claimed(key: &str, off_requested: bool, run_id: Option<&str>) -> ChatRecord {
        use crate::workflows::autopilot::{Active, Start, roles::Reservation};
        let mut record = ChatRecord::new("maha", "chat-1");
        record.version = 3;
        record.roles = Some(Reservation { worker: "w".into(), summarizer: "s".into(), leader: "l".into() });
        record.active = Some(Active {
            start: Start {
                command_id: format!("cmd-{key}"),
                manual_key: key.into(),
                hint: None,
                goal: None,
                preceding: vec![],
                previous_answer: None,
                blocked_reason: None,
                moves: 0,
            },
            off_requested,
            run_id: run_id.map(str::to_owned),
        });
        record
    }

    #[test]
    fn autopilot_run_once_admits_with_and_without_backoff_table() {
        use crate::workflows::autopilot::backoff::Backoff;
        for (until_ms, backoff_active) in [(0, false), (5_000, true)] {
            let store = memory(0);
            *store.stored.borrow_mut() = claimed("k1", false, None);
            store.stored.borrow_mut().runtime.backoff = Backoff { failures: 1, until_ms };
            let calls = Calls::default();
            let settled = block(run_once(true, &store, &calls, "maha", "chat-1", 0, |_| Observation::Missing));
            assert_eq!(settled, Ok(Settled::Ran(vec![Ok(())])), "backoff_active={backoff_active}");
            assert_eq!(store.stored.borrow().active.as_ref().unwrap().run_id.as_deref(), Some("job-k1"));
        }
    }

    #[test]
    fn autopilot_run_once_releases_roles_only_after_the_stop_effect_confirms() {
        let store = memory(0);
        *store.stored.borrow_mut() = claimed("k1", true, Some("job-k1"));
        let calls = Calls::default();
        let settled = block(run_once(true, &store, &calls, "maha", "chat-1", 0, |_| Observation::Missing));
        assert_eq!(settled, Ok(Settled::Ran(vec![Ok(())])));
        assert_eq!(*calls.0.borrow(), vec!["stop:k1".to_string()]);
        let stored = store.stored.borrow();
        assert!(stored.active.is_none() && stored.roles.is_none() && stored.runtime.pending.is_empty());
    }

    /// Stop effect that fails until switched on; every other step succeeds.
    #[derive(Default)]
    struct FlakyStop {
        fail: Cell<bool>,
        stops: RefCell<Vec<String>>,
    }

    impl Edges for FlakyStop {
        async fn open(&self, _: &str, _: &str, _: Option<&str>) -> Result<(), String> {
            unreachable!("no new chat in this test")
        }

        async fn enqueue(&self, _: &Ask) -> Result<(), String> { Ok(()) }
        async fn deliver(&self, _: &str, _: &str, _: Option<&str>) -> Result<Option<String>, String> { Ok(None) }
        async fn notify(&self, _: &str, _: &str, _: Option<&str>) -> Result<Option<String>, String> { Ok(None) }
        async fn callback(&self, _: &str, _: &str, _: &str) -> Result<(), String> { Ok(()) }
        async fn stop(&self, run_key: &str, _: &str) -> Result<(), String> {
            self.stops.borrow_mut().push(run_key.to_owned());
            if self.fail.get() { Err("cancel unavailable".into()) } else { Ok(()) }
        }
    }

    #[test]
    fn autopilot_run_once_keeps_roles_and_redrives_an_unconfirmed_stop() {
        let store = memory(0);
        *store.stored.borrow_mut() = claimed("k1", true, Some("job-k1"));
        let edges = FlakyStop { fail: Cell::new(true), ..FlakyStop::default() };
        let settled = block(run_once(true, &store, &edges, "maha", "chat-1", 0, |_| Observation::Missing));
        assert_eq!(settled, Ok(Settled::Ran(vec![Err("cancel unavailable".into())])));
        {
            let stored = store.stored.borrow();
            assert!(stored.roles.is_some(), "roles stay reserved while the stop is owed");
            assert_eq!(stored.runtime.pending.len(), 1);
        }
        edges.fail.set(false);
        let settled = block(run_once(true, &store, &edges, "maha", "chat-1", 1, |_| Observation::Missing));
        assert_eq!(settled, Ok(Settled::Ran(vec![Ok(())])));
        assert_eq!(*edges.stops.borrow(), vec!["k1".to_string(), "k1".to_string()]);
        let stored = store.stored.borrow();
        assert!(stored.roles.is_none() && stored.runtime.pending.is_empty());
    }
}
