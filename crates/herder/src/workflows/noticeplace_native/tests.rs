use super::*;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    Mutex,
};

const JOB: &str = "dlv_fixture";
const REF: &str = "0123456789abcdef0123456789abcdef";
const INSTANCE: &str = "opencode-fixture";
const MODEL: &str = "minimax-coding-plan/model";
const DELIVERY: &str = "run:ask:g0";

fn session() -> Session {
    Session {
        harness: "opencode".into(),
        id: "opencode:ses_fixture".into(),
        base_url: "https://fixture.invalid".into(),
    }
}

fn route() -> Route {
    Route {
        instance: INSTANCE.into(),
        account: "minimax/fixture".into(),
        model: MODEL.into(),
    }
}

fn grant(job_id: &str, binding: &Binding, valid_for_ms: u64) -> Grant {
    Grant {
        verdict: "allowed".into(),
        job_id: job_id.into(),
        binding: binding.clone(),
        valid_for_ms,
    }
}

#[test]
fn only_reserved_named_steps_require_admission() {
    assert!(!required("0:agent.ask"));
    assert!(!required(
        "step:native-np-repair-dlv_fixture#1@-/0:agent.ask"
    ));
    for suffix in ["", ":1:2"] {
        let key = format!("{PREFIX}{JOB}-{REF}#1@-/0:agent.ask{suffix}");
        assert!(required(&key));
        assert_eq!(
            claim(&key),
            Some(Claim {
                job_id: JOB.into(),
                reference: REF.into()
            })
        );
    }
    let missing = format!("{PREFIX}{JOB}#1@-/0:agent.ask");
    assert!(required(&missing));
    assert!(claim(&missing).is_none());
}

#[test]
fn grant_equality_and_expiry_are_exact() {
    let binding = Binding {
        reference: REF.into(),
        session: session(),
        route: route(),
        invocation: "fixture".into(),
    };
    let grant = grant(JOB, &binding, 10);
    assert!(allowed(&grant, JOB, &binding, Duration::from_millis(9)));
    assert!(!allowed(&grant, JOB, &binding, Duration::from_millis(10)));
    assert!(!allowed(&grant, "dlv_other", &binding, Duration::ZERO));
    let mut other = binding.clone();
    other.route.account = "minimax/other".into();
    assert!(!allowed(&grant, JOB, &other, Duration::ZERO));
}

#[derive(Clone, Copy)]
enum Reply {
    Current,
    Unknown,
    Refused,
    Expired,
    WrongBinding,
    Unavailable,
}

struct Policy {
    reply: Reply,
    lost: AtomicBool,
    checks: AtomicUsize,
    consumed: Mutex<BTreeSet<String>>,
}

impl Policy {
    fn new(reply: Reply) -> Self {
        Self {
            reply,
            lost: false.into(),
            checks: 0.into(),
            consumed: Mutex::default(),
        }
    }
}

impl Authority for Policy {
    fn check<'a>(&'a self, job_id: &'a str, binding: &'a Binding) -> GrantFuture<'a> {
        Box::pin(async move {
            self.checks.fetch_add(1, SeqCst);
            let mut answer = grant(job_id, binding, MAX_GRANT_MS);
            match self.reply {
                Reply::Unavailable => return None,
                Reply::Unknown => answer.verdict = "unknown".into(),
                Reply::Refused => answer.verdict = "refused".into(),
                Reply::Expired => answer.valid_for_ms = 0,
                Reply::WrongBinding => answer.binding.route.account = "minimax/other".into(),
                Reply::Current
                    if self.lost.load(SeqCst)
                        || !self
                            .consumed
                            .lock()
                            .unwrap()
                            .insert(binding.invocation.clone()) =>
                {
                    answer.verdict = "refused".into()
                }
                Reply::Current => (),
            }
            Some(answer)
        })
    }
}

struct FakeNative {
    calls: AtomicUsize,
    policy: Arc<Policy>,
    lose_in_queue: bool,
    alternates: bool,
}

impl NativePort for FakeNative {
    fn prepare(&self, _: catalog::Request) -> ApplicationFuture<'_> {
        Box::pin(async {
            Some(CallToolResult::structured(serde_json::json!({
                "session_ref":"opencode:ses_fixture", "native_session_id":"ses_fixture"
            })))
        })
    }

    fn deliver<'a>(
        &'a self,
        _: catalog::Request,
        gate: &'a mut Boundary<'_>,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            if self.lose_in_queue {
                // Anything a pre-queue policy would have allowed is gone
                // by the time the native scheduler reaches the invocation.
                tokio::task::yield_now().await;
                self.policy.lost.store(true, SeqCst);
            }
            let start = || {
                self.calls.fetch_add(1, SeqCst);
            };
            let first = gate.invoke(0, session(), route(), start).await;
            if self.alternates {
                let _ = gate.invoke(0, session(), route(), start).await; // replay/retry
                let mut different = route();
                different.model.push_str("-fallback");
                let _ = gate.invoke(1, session(), different, start).await;
            }
            first.ok().map(|()| {
                CallToolResult::structured(
                    serde_json::json!({"outcome":"confirmed", "native_receipt_id":"fixture"}),
                )
            })
        })
    }
}

fn ports(policy: Arc<Policy>, lose_in_queue: bool, alternates: bool) -> (Ports, Arc<FakeNative>) {
    let native = Arc::new(FakeNative {
        calls: 0.into(),
        policy: policy.clone(),
        lose_in_queue,
        alternates,
    });
    (
        Ports {
            authority: policy,
            native: native.clone(),
            session_base_url: session().base_url,
            recipe_digests: Default::default(),
        },
        native,
    )
}

async fn turn(ports: &Ports, current: bool) -> Delivery {
    let key = format!("{PREFIX}{JOB}-{REF}#1@-/0:agent.ask");
    let request = catalog::Request::Deliver(catalog::Deliver::Session {
        settings: None,
        session_ref: "opencode:ses_fixture".into(),
        message: "fixture".into(),
        attachments: None,
        mode: catalog::DeliveryMode::Start,
        request_key: DELIVERY.into(),
        sender: None,
        expected_turn: None,
    });
    ports
        .deliver(
            Target {
                claim: claim(&key).unwrap(),
                session_id: &session().id,
                instance: INSTANCE,
                model: MODEL,
                request_key: DELIVERY,
            },
            &|| current,
            request,
        )
        .await
}

#[tokio::test]
async fn non_grants_retry_fallback_and_queued_grant_loss_never_start_models() {
    for (reply, queued) in [
        (Reply::Unknown, false),
        (Reply::Refused, false),
        (Reply::Expired, false),
        (Reply::WrongBinding, false),
        (Reply::Unavailable, false),
        (Reply::Current, true),
    ] {
        let policy = Arc::new(Policy::new(reply));
        let (ports, native) = ports(policy.clone(), queued, true);
        assert!(matches!(turn(&ports, true).await, Delivery::Denied));
        assert_eq!(
            policy.checks.load(SeqCst),
            1,
            "no additional query to evade a denial"
        );
        assert_eq!(native.calls.load(SeqCst), 0);
    }
}

#[tokio::test]
async fn exact_grant_starts_once_and_a_reopened_port_cannot_replay_or_reuse_it() {
    let policy = Arc::new(Policy::new(Reply::Current));
    let (first, native) = ports(policy.clone(), false, true);
    assert!(matches!(
        turn(&first, true).await,
        Delivery::Started(Some(_))
    ));
    assert_eq!(native.calls.load(SeqCst), 1);
    let (reopened, restarted) = ports(policy, false, true);
    assert!(matches!(turn(&reopened, true).await, Delivery::Denied));
    assert!(matches!(turn(&reopened, false).await, Delivery::Denied));
    assert_eq!(restarted.calls.load(SeqCst), 0);
}

struct Legacy {
    starts: AtomicUsize,
}

impl crate::workflows::ApplicationPort for Legacy {
    fn call<'a>(
        &'a self,
        _: &'a crate::workflows::ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            use serde_json::json;
            let value = match request {
                catalog::Request::Create(_) => json!({
                    "session_ref":"opencode:ses_fixture", "native_session_id":"ses_fixture"
                }),
                catalog::Request::Deliver(catalog::Deliver::Session { .. }) => {
                    self.starts.fetch_add(1, SeqCst);
                    json!({"outcome":"confirmed", "native_receipt_id":"fixture"})
                }
                catalog::Request::Session(catalog::Session::Messages { .. }) => {
                    json!({"page":{"messages":[]}})
                }
                _ => return None,
            };
            Some(CallToolResult::structured(value))
        })
    }
}

struct ReadCompletion;

impl crate::workflows::WorkflowCompletionReader for ReadCompletion {
    fn harness(&self) -> &'static str {
        "opencode"
    }

    fn completion(
        &self,
        _: &str,
        _: Option<&str>,
    ) -> Result<Option<crate::workflows::WorkflowCompletion>, String> {
        Ok(Some(crate::workflows::WorkflowCompletion {
            message_id: "final".into(),
            text: "completed".into(),
        }))
    }
}

#[tokio::test]
async fn workflow_dispatch_never_delivers_a_guarded_ask_over_the_legacy_port() {
    use crate::auth::identity::{Caller, PrincipalId, VerifiedPrincipal};
    use crate::workflows::{ConnectionIdentity, JobState, RelayLink, RelayOffReason, WorkflowHost};
    use serde_json::Value;

    for (name, installed, reply, expected_native, expected_legacy, expected_state) in [
        (
            "guarded-absent",
            false,
            Reply::Current,
            0,
            0,
            JobState::Failed,
        ),
        (
            "guarded-refused",
            true,
            Reply::Refused,
            0,
            0,
            JobState::Failed,
        ),
        (
            "guarded-exact",
            true,
            Reply::Current,
            1,
            0,
            JobState::Completed,
        ),
        (
            "untrusted-revision",
            true,
            Reply::Current,
            0,
            0,
            JobState::Failed,
        ),
        ("ordinary", false, Reply::Current, 0, 1, JobState::Completed),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let legacy = Arc::new(Legacy { starts: 0.into() });
        let (mut ports, native) = ports(Arc::new(Policy::new(reply)), false, false);
        let mut application = WorkflowApplication::open(&temp.path().join("workflow.db"))
            .unwrap()
            .with_host(WorkflowHost {
                identity: ConnectionIdentity::new(
                    Caller::Principal(VerifiedPrincipal {
                        id: PrincipalId("owner".into()),
                    }),
                    None,
                ),
                create: legacy.clone(),
                create_resolver: None,
                deliver: legacy.clone(),
                mcp: RelayLink::off(RelayOffReason::NoPin),
                callback: None,
                reader: Arc::new(ReadCompletion),
                instance_ref: INSTANCE.into(),
                cwd: temp.path().display().to_string(),
                reads: Default::default(),
            });
        assert!(application.attach_reads(legacy.clone()));
        let step = if name == "ordinary" {
            "ordinary".into()
        } else {
            format!("native-np-repair-guarded-{JOB}-{REF}")
        };
        let source = format!(
            r#"async function main() {{
            return await step("{step}", s => s.ask("fixture", {{ route: [
                {{ instance: "{INSTANCE}", harness: "opencode", model: "{MODEL}", retries: 2 }},
                {{ instance: "{INSTANCE}", harness: "opencode", model: "{MODEL}-fallback" }}
            ] }}));
        }}"#
        );
        if installed {
            let compiled = crate::workflows::compile_workflow(&source).unwrap();
            let digest = if name == "untrusted-revision" {
                recipe_digest("different source")
            } else {
                recipe_digest(&compiled)
            };
            ports.recipe_digests.insert("hand-out".into(), digest);
            application = application.with_noticeplace_native(Arc::new(ports));
        }
        let run = application
            .start_run("hand-out".into(), source, Value::Null)
            .unwrap();
        let done = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                application.tick();
                let job = application.jobs.get(&run.id).unwrap().unwrap();
                if job.state.terminal() {
                    break job;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(native.calls.load(SeqCst), expected_native, "{name}");
        assert_eq!(legacy.starts.load(SeqCst), expected_legacy, "{name}");
        assert_eq!(done.state, expected_state, "{name}: {:?}", done.error);
        if done.state == JobState::Failed {
            assert!(
                done.error
                    .as_deref()
                    .is_some_and(|error| error.contains(DENIED)),
                "{:?}",
                done.error
            );
        }
    }
}
