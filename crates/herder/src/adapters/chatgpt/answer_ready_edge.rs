use super::answer_ready::{self, HintPhase, SCRIPT_SOURCE};
use crate::{
    adapters::browser::page::cdp_value,
    application::browser_chat_parent::{BrowserMcp, Lease},
};
use serde_json::{Value, json};
use std::{
    collections::hash_map::RandomState,
    hash::BuildHasher,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::task::JoinHandle;

const BUDGET_MS: u64 = 15_000;
const RECONCILE_PAUSE: Duration = Duration::from_secs(1);

#[derive(Clone)]
pub(crate) struct HintReceipt {
    pub available: bool,
    pub matched: bool,
    pub cursor: u64,
    pub state: Value,
}

enum Outcome {
    Known(HintReceipt),
    Unresolved,
}

struct Probe {
    document: String,
    deadline_ms: u64,
    not_before: Instant,
}

struct Context {
    mcp: Arc<dyn BrowserMcp + Send + Sync>,
    lease: Lease,
    conversation: String,
    owner: String,
    cursor: u64,
    state: Value,
    cancelled: AtomicBool,
    cleanup_attempted: AtomicBool,
    probe: OnceLock<Probe>,
}

impl Context {
    fn settled_empty(&self, available: bool) -> Outcome {
        Outcome::Known(HintReceipt {
            available,
            matched: false,
            cursor: self.cursor,
            state: self.state.clone(),
        })
    }

    fn unavailable(&self) -> Outcome {
        self.settled_empty(false)
    }

    fn options(&self, probe: &Probe) -> Value {
        json!({
            "owner": self.owner, "conversationId": self.conversation,
            "documentId": probe.document, "deadlineMs": probe.deadline_ms,
            "state": self.state,
        })
    }

    fn evaluate(&self, operation: &str, options: Value) -> Option<Value> {
        let expression = format!(
            "/*herder.answer_ready.{operation}*/\n({}).{operation}({options})", &*SCRIPT_SOURCE
        );
        let mut args = json!({
            "browserId": self.lease.browser_id, "tabId": self.lease.tab_id,
            "leaseId": self.lease.lease_id, "method": "Runtime.evaluate",
            "params": {"expression": expression, "awaitPromise": true, "returnByValue": true},
            "timeoutMs": if operation == "observe" {20_000} else {10_000},
        });
        // Only effectful admissions need a stable request identity. Read-only
        // inspection must not reuse a cached earlier negative observation.
        if matches!(operation, "observe" | "stop") {
            args["requestId"] = json!(format!("{}-{operation}", self.owner));
        }
        let value = self.mcp.call("browser_cdp", args).ok()?;
        cdp_value(value).ok()
    }

    fn bound(&self, value: &Value, probe: &Probe) -> bool {
        value["owner"].as_str() == Some(self.owner.as_str())
            && value["documentId"].as_str() == Some(probe.document.as_str())
            && value["deadlineMs"].as_u64() == Some(probe.deadline_ms)
    }

    fn cleanup_outcome(&self, observed: Option<Value>, probe: &Probe) -> Outcome {
        if observed.as_ref().is_some_and(|value|self.bound(value,probe) && value["settled"]==true) {
            return self.unavailable();
        }
        if observed.is_none() {
            let inventory=self.mcp.call("browser_tabs",json!({"action":"list","browserId":self.lease.browser_id})).ok();
            if answer_ready::confirmed_target_absence(inventory.as_ref(),&self.lease.browser_id,self.lease.tab_id) {
                return self.unavailable();
            }
        }
        Outcome::Unresolved
    }

    fn reconcile(&self) -> Outcome {
        let Some(probe) = self.probe.get() else {
            // No effectful observer call is admitted before this is recorded.
            return self.unavailable();
        };
        // A timeout may leave a delayed request in flight. Its fixed browser
        // deadline must elapse before "absent" can prove it cannot install later.
        std::thread::sleep(probe.not_before.saturating_duration_since(Instant::now()));
        let operation = if self.cleanup_attempted.swap(true, Ordering::SeqCst) {
            "inspect"
        } else {
            "stop"
        };
        self.cleanup_outcome(self.evaluate(operation, self.options(probe)), probe)
    }

    fn inspect(&self) -> Outcome {
        let Some(probe) = self.probe.get() else {
            return self.unavailable();
        };
        // A retry is only a fresh read of this exact owned token. It cannot
        // install another observer or replay an uncertain stop.
        std::thread::sleep(probe.not_before.saturating_duration_since(Instant::now()));
        self.cleanup_outcome(self.evaluate("inspect", self.options(probe)), probe)
    }

    fn run(&self) -> Outcome {
        let Some(value) = self.evaluate("probe", Value::Null) else {
            return self.unavailable();
        };
        let Some(admission) = answer_ready::probe_admission(&value, &self.conversation, BUDGET_MS) else {
            return self.unavailable();
        };
        // Capture the ownership proof before the first effectful call, including
        // its panic/unknown path. No later retry extends this deadline.
        let _ = self.probe.set(Probe {
            document: admission.document,
            deadline_ms: admission.deadline_ms,
            not_before: Instant::now() + Duration::from_millis(BUDGET_MS),
        });
        let Some(probe) = self.probe.get() else {
            return self.unavailable();
        };
        if self.cancelled.load(Ordering::SeqCst) {
            return self.settled_empty(true);
        }
        if let Some(value) = self.evaluate("observe", self.options(probe))
            && self.bound(&value, probe)
            && value["cleaned"] == true
            && let Some(available) = value["available"].as_bool()
        {
            let (events, next) = answer_ready::parse_events(&value);
            return Outcome::Known(HintReceipt {
                available,
                matched: answer_ready::completion_for(&events, &self.conversation, self.cursor)
                    .is_some(),
                cursor: answer_ready::advance_cursor(self.cursor, next, &events),
                state: value.get("state").cloned().unwrap_or(Value::Null),
            });
        }
        self.reconcile()
    }
}

/// One owned optional operation. An error is not proof of browser cleanup.
/// Keep this record and its Page/lease until a bound, settled receipt exists.
pub(crate) struct OwnedHint {
    context: Arc<Context>,
    worker: Option<JoinHandle<Outcome>>,
    result: Option<Outcome>,
    retry_not_before: Option<Instant>,
}

impl OwnedHint {
    pub(crate) fn start(
        mcp: Arc<dyn BrowserMcp + Send + Sync>,
        lease: Lease,
        conversation: String,
        cursor: u64,
        state: Value,
    ) -> Self {
        let random = RandomState::new();
        let owner = format!(
            "herder-answer-{:016x}{:016x}",
            random.hash_one((std::process::id(), 0_u8)),
            random.hash_one((std::process::id(), 1_u8)),
        );
        let context = Arc::new(Context {
            mcp,
            lease,
            conversation,
            owner,
            cursor,
            state,
            cancelled: AtomicBool::new(false),
            cleanup_attempted: AtomicBool::new(false),
            probe: OnceLock::new(),
        });
        let task_context = context.clone();
        let worker = tokio::task::spawn_blocking(move || task_context.run());
        Self {
            context,
            worker: Some(worker),
            result: None,
            retry_not_before: None,
        }
    }

    pub(crate) fn stop(&self) {
        // Never abort a blocking call or pretend a queued cancellation settled
        // the observer. Its absolute timer remains the execution bound.
        self.context.cancelled.store(true, Ordering::SeqCst);
    }

    pub(crate) fn phase(&self) -> HintPhase {
        match &self.result {
            None => HintPhase::Pending,
            Some(Outcome::Unresolved) => HintPhase::Unresolved,
            Some(Outcome::Known(receipt)) => HintPhase::Finished {
                available: receipt.available,
                matched: receipt.matched,
            },
        }
    }

    pub(crate) fn receipt(&self) -> Option<&HintReceipt> {
        match &self.result {
            Some(Outcome::Known(receipt)) => Some(receipt),
            _ => None,
        }
    }

    pub(crate) async fn refresh(&mut self, wait: bool) {
        let completed = self.collect_worker(wait).await;
        self.after_refresh(Instant::now(), completed, !wait);
    }

    fn after_refresh(&mut self, now: Instant, completed: bool, background: bool) {
        use answer_ready::HintRetryAction;
        match answer_ready::hint_retry_action(
            self.phase(), self.worker.is_some(), completed, background, now, self.retry_not_before,
        ) {
            HintRetryAction::Retain => {}
            HintRetryAction::Pause => self.retry_not_before = Some(now + RECONCILE_PAUSE),
            HintRetryAction::Inspect => {
                let context = self.context.clone();
                self.worker = Some(tokio::task::spawn_blocking(move || context.inspect()));
                // Keep Unresolved visible while inspecting. The token and all
                // retired pages remain owned until the bound receipt settles.
            }
        }
    }

    async fn collect_worker(&mut self, wait: bool) -> bool {
        let Some(worker) = self.worker.as_mut() else {
            return false;
        };
        if !wait && !worker.is_finished() {
            return false;
        }
        // Keep the handle in self across await, so cancelled shutdown/read
        // futures cannot detach an unfinished owned operation.
        self.result = Some(match worker.await {
            Ok(outcome) => outcome,
            Err(_) if self.context.probe.get().is_none() => self.context.unavailable(),
            Err(_) => Outcome::Unresolved,
        });
        self.worker = None;
        true
    }

    pub(crate) async fn settle(&mut self) {
        self.stop();
        self.refresh(true).await;
        if matches!(self.result, Some(Outcome::Unresolved)) {
            let context = self.context.clone();
            self.worker = Some(tokio::task::spawn_blocking(move || context.reconcile()));
            self.result = None;
            self.refresh(true).await;
        }
    }
}

#[cfg(test)]
mod owned_tests {
    use super::*;
    use crate::application::{browser_chat_parent::Lease, completion::ParentSinkError};
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex, OnceLock, atomic::AtomicBool},
        time::{Duration, Instant},
    };

    struct Fake {
        calls: Mutex<Vec<Value>>,
        replies: Mutex<VecDeque<Value>>,
    }
    impl BrowserMcp for Fake {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            assert_eq!(tool, "browser_cdp");
            self.calls.lock().unwrap().push(args);
            Ok(json!({"result":{"value":self.replies.lock().unwrap().pop_front().unwrap()}}))
        }
    }

    fn context(mcp: Arc<dyn BrowserMcp + Send + Sync>) -> Context {
        Context {
            mcp,
            lease: Lease {
                browser_id: "b".into(),
                tab_id: 7,
                lease_id: "owned-lease".into(),
            },
            conversation: "c1".into(),
            owner: "fixture-owner".into(),
            cursor: 3,
            state: Value::Null,
            cancelled: AtomicBool::new(false),
            cleanup_attempted: AtomicBool::new(false),
            probe: OnceLock::new(),
        }
    }

    fn proof() -> Value {
        json!({"owner":"fixture-owner","documentId":"doc","deadlineMs":15100})
    }

    use std::sync::{Condvar, atomic::Ordering};
    use tokio::{sync::Notify, time::timeout};

    #[derive(Default)]
    struct Inspection {
        calls: Mutex<Vec<Value>>,
        entered: Notify,
        released: Mutex<bool>,
        release: Condvar,
        settled: AtomicBool,
    }
    impl BrowserMcp for Inspection {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            assert_eq!(tool, "browser_cdp");
            assert!(args["params"]["expression"].as_str().unwrap().contains("herder.answer_ready.inspect"));
            assert!(args.get("requestId").is_none());
            assert_eq!(args["browserId"], "b");
            assert_eq!(args["tabId"], 7);
            assert_eq!(args["leaseId"], "owned-lease");
            self.calls.lock().unwrap().push(args);
            self.entered.notify_one();
            let mut released = self.released.lock().unwrap();
            while !*released { released = self.release.wait(released).unwrap(); }
            let mut value = proof();
            value["settled"] = json!(self.settled.load(Ordering::SeqCst));
            Ok(json!({"result":{"value":value}}))
        }
    }

    #[tokio::test]
    async fn unresolved_hint_recovers_with_one_read_only_background_inspection() {
        let browser = Arc::new(Inspection::default());
        let context = context(browser.clone());
        context.cleanup_attempted.store(true, Ordering::SeqCst);
        assert!(context.probe.set(Probe {
            document: "doc".into(), deadline_ms: 15100,
            not_before: Instant::now() - Duration::from_secs(1),
        }).is_ok());
        let mut hint = OwnedHint {
            context: Arc::new(context), worker: None, result: Some(Outcome::Unresolved),
            retry_not_before: None,
        };
        hint.refresh(false).await;
        let entered = timeout(Duration::from_secs(5), browser.entered.notified()).await;
        let foreground = timeout(Duration::from_secs(5), hint.refresh(false)).await;
        let phase_while_held = hint.phase();
        let held_calls = browser.calls.lock().unwrap().len();
        // Always release the private fake before checking a RED assertion.
        *browser.released.lock().unwrap() = true;
        browser.release.notify_all();
        assert!(entered.is_ok(), "normal refresh must retry an unresolved inspection");
        assert!(foreground.is_ok(), "normal refresh must not await the optional inspection");
        assert_eq!(phase_while_held, HintPhase::Unresolved);
        assert_eq!(held_calls, 1, "only one inspection may be in flight");
        hint.refresh(true).await;
        assert!(hint.receipt().is_none(), "UNKNOWN must retain ownership");

        let now = Instant::now();
        hint.after_refresh(now, true, true);
        hint.after_refresh(now + Duration::from_millis(999), false, true);
        assert!(hint.worker.is_none(), "pause before another attempt");
        browser.settled.store(true, Ordering::SeqCst);
        hint.after_refresh(now + Duration::from_secs(1), false, true);
        hint.refresh(true).await;
        assert!(hint.receipt().is_some(), "recovered MCP must settle the retained ownership");
        let calls = browser.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 2);
        for args in calls {
            let expression = args["params"]["expression"].as_str().unwrap();
            let options: Value = serde_json::from_str(expression.rsplit_once(").inspect(").unwrap().1.strip_suffix(')').unwrap()).unwrap();
            assert_eq!(options["owner"], "fixture-owner");
            assert_eq!(options["documentId"], "doc");
            assert_eq!(options["deadlineMs"], 15100);
        }
    }

    #[tokio::test]
    async fn cancelled_settle_wait_rejoins_the_same_reconciliation() {
        let browser = Arc::new(Inspection::default());
        let context = context(browser.clone());
        context.cleanup_attempted.store(true, Ordering::SeqCst);
        assert!(context.probe.set(Probe {
            document: "doc".into(), deadline_ms: 15100,
            not_before: Instant::now() - Duration::from_secs(1),
        }).is_ok());
        let mut hint = OwnedHint {
            context: Arc::new(context), worker: None, result: Some(Outcome::Unresolved),
            retry_not_before: None,
        };
        let first = tokio::time::timeout_at(tokio::time::Instant::now(), hint.settle()).await;
        let entered = timeout(Duration::from_secs(5), browser.entered.notified()).await;
        let second = tokio::time::timeout_at(tokio::time::Instant::now(), hint.settle()).await;
        let retained = hint.worker.is_some();
        let calls_while_held = browser.calls.lock().unwrap().len();
        browser.settled.store(true, Ordering::SeqCst);
        *browser.released.lock().unwrap() = true;
        browser.release.notify_all();
        hint.settle().await;
        assert!(entered.is_ok());
        assert!(first.is_err() && second.is_err());
        assert!(retained);
        assert_eq!(calls_while_held, 1);
        assert!(hint.receipt().is_some());
        assert_eq!(browser.calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn owned_cdp_receipt_uses_exact_lease_and_bound_deadline() {
        let mut receipt = proof();
        receipt["available"] = json!(true);
        receipt["cleaned"] = json!(true);
        receipt["next"] = json!(8);
        receipt["events"] = json!([{"seq":8,"name":"answer-ready","script":"herder-chatgpt-answer-ready",
            "data":{"conversationId":"c1","messageId":"m","ts":1}}]);
        let mcp = Arc::new(Fake {
            calls: Mutex::new(Vec::new()),
            replies: Mutex::new(vec![
                json!({"clockMs":100,"documentId":"doc","origin":"https://chatgpt.com","route":"c1"}),
                receipt,
            ].into()),
        });
        let context = context(mcp.clone());
        let Outcome::Known(result) = context.run() else {
            panic!("owned receipt")
        };
        assert!(result.available && result.matched);
        assert_eq!(result.cursor, 8);
        let calls = mcp.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        for args in calls.iter() {
            assert_eq!(args["browserId"], "b");
            assert_eq!(args["tabId"], 7);
            assert_eq!(args["leaseId"], "owned-lease");
            assert_eq!(args["method"], "Runtime.evaluate");
            assert_eq!(args["params"]["awaitPromise"], true);
        }
        assert_eq!(calls[1]["requestId"], "fixture-owner-observe");
        assert_eq!(context.probe.get().unwrap().deadline_ms, 15100);
    }

    #[test]
    fn cleanup_proof_is_bound_to_owner_document_and_absolute_deadline() {
        let mcp = Arc::new(Fake {
            calls: Mutex::new(Vec::new()),
            replies: Mutex::new(VecDeque::new()),
        });
        let context = context(mcp);
        let probe = Probe {
            document: "doc".into(),
            deadline_ms: 15100,
            not_before: Instant::now(),
        };
        for (field, replacement) in [
            ("owner", json!("foreign")),
            ("documentId", json!("other")),
            ("deadlineMs", json!(15101)),
        ] {
            let mut value = proof();
            assert!(context.bound(&value, &probe));
            value[field] = replacement;
            assert!(!context.bound(&value, &probe), "{field}");
        }
        assert!(!context.bound(&Value::Null, &probe));
    }

    #[test]
    fn an_unknown_cleanup_is_inspected_without_replaying_the_stop() {
        let mut unknown = proof();
        unknown["settled"] = json!(false);
        let mut settled = proof();
        settled["settled"] = json!(true);
        let mcp = Arc::new(Fake {
            calls: Mutex::new(Vec::new()),
            replies: Mutex::new(vec![unknown, settled].into()),
        });
        let context = context(mcp.clone());
        // The clock is an edge observation; make the deadline already elapsed.
        assert!(
            context
                .probe
                .set(Probe {
                    document: "doc".into(),
                    deadline_ms: 15100,
                    not_before: Instant::now() - Duration::from_secs(1),
                })
                .is_ok()
        );
        assert!(matches!(context.reconcile(), Outcome::Unresolved));
        assert!(matches!(context.reconcile(), Outcome::Known(_)));
        let calls = mcp.calls.lock().unwrap();
        assert!(
            calls[0]["params"]["expression"]
                .as_str()
                .unwrap()
                .contains("herder.answer_ready.stop")
        );
        assert!(
            calls[1]["params"]["expression"]
                .as_str()
                .unwrap()
                .contains("herder.answer_ready.inspect")
        );
        assert!(
            calls[1].get("requestId").is_none(),
            "read-only proof must be fresh"
        );
    }
    #[test]
    fn lost_target_is_settled_only_by_an_exact_browser_inventory() {
        struct MissingTarget {
            listing: Option<Value>,
            calls: Mutex<Vec<(String,Value)>>,
        }
        impl BrowserMcp for MissingTarget {
            fn call(&self, tool:&str, args:Value)->Result<Value,ParentSinkError> {
                self.calls.lock().unwrap().push((tool.into(),args));
                match tool {
                    "browser_cdp"=>Err(ParentSinkError::unknown("fixture_target_unavailable")),
                    "browser_tabs"=>self.listing.clone().ok_or_else(||ParentSinkError::unknown("fixture_inventory_unavailable")),
                    _=>panic!("unexpected fixture tool"),
                }
            }
        }
        for (listing, settled) in [
            (Some(json!({"browserId":"b","tabs":[]})),true),
            (None,false),
            (Some(json!({"browserId":"other","tabs":[]})),false),
            (Some(json!({"browserId":"b","tabs":[{"tabId":7}]})),false),
        ] {
            let browser=Arc::new(MissingTarget {listing,calls:Mutex::new(Vec::new())});
            let context=context(browser.clone());
            assert!(context.probe.set(Probe {document:"doc".into(),deadline_ms:15100,
                not_before:Instant::now()-Duration::from_secs(1)}).is_ok());
            assert_eq!(matches!(context.reconcile(),Outcome::Known(_)),settled);
            assert_eq!(matches!(context.inspect(),Outcome::Known(_)),settled);
            let calls=browser.calls.lock().unwrap();
            let inventories=calls.iter().filter(|(tool,_)|tool=="browser_tabs").collect::<Vec<_>>();
            assert_eq!(inventories.len(),2);
            for (_,args) in inventories {
                assert_eq!(*args,json!({"action":"list","browserId":"b"}));
            }
            let evaluations=calls.iter().filter(|(tool,_)|tool=="browser_cdp").collect::<Vec<_>>();
            assert_eq!(evaluations.len(),2);
            assert!(evaluations[0].1["params"]["expression"].as_str().unwrap().contains("herder.answer_ready.stop"));
            assert!(evaluations[1].1["params"]["expression"].as_str().unwrap().contains("herder.answer_ready.inspect"));
            assert!(evaluations[1].1.get("requestId").is_none());
        }
    }
}
