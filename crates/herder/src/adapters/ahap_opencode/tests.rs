use super::*;
use crate::adapters::ahap::{AhapClient, AhapConfig};
use crate::domain::address::NodeRef;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[test]
fn accepts_actual_codex_to_session_terminal_projection_without_synthetic_true_flag() {
    // CodexAppServerAdapter.toSession projects nativeLastTurn into meta;
    // it does not set nativeStateObserved=true on the successful path.
    let session = serde_json::json!({
        "id":"child-session",
        "harness":"codex",
        "status":"idle",
        "meta":{"nativeSessionId":"child-session","nativeLastTurn":{"turnId":"turn-7","status":"completed"}}
    });
    assert!(exact_completed_turn(
        &session,
        "child-session",
        "codex",
        "turn-7"
    ));
    assert!(!exact_completed_turn(
        &session,
        "child-session",
        "codex",
        "turn-6"
    ));
    assert!(!exact_completed_turn(
        &session,
        "child-session",
        "opencode",
        "turn-7"
    ));
}

#[test]
fn refuses_unavailable_or_failed_native_turn_projection() {
    let unavailable = serde_json::json!({
        "id":"child-session","harness":"codex",
        "meta":{"nativeLastTurn":{"turnId":"turn-7","status":"completed"},"nativeTurnStateUnavailable":true}
    });
    let failed_observation = serde_json::json!({
        "id":"child-session","harness":"codex",
        "meta":{"nativeLastTurn":{"turnId":"turn-7","status":"completed"},"nativeStateObserved":false}
    });
    assert!(!exact_completed_turn(
        &unavailable,
        "child-session",
        "codex",
        "turn-7"
    ));
    assert!(!exact_completed_turn(
        &failed_observation,
        "child-session",
        "codex",
        "turn-7"
    ));
    let idle_only =
        serde_json::json!({"id":"child-session","harness":"codex","status":"idle","meta":{}});
    assert!(!exact_completed_turn(
        &idle_only,
        "child-session",
        "codex",
        "turn-7"
    ));
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn browser_recovery_composes_but_does_not_infer_failure_or_absence() {
    for harness in ["chatgpt", "zai"] {
        let (_fixture, adapter) =
            setup_with_policy("normal", harness, SendMode::Queue, "browser-session").unwrap();
        let target = SessionAddress {
            instance: adapter.instance.clone(),
            native_session_id: "browser-session".into(),
        };
        assert_eq!(adapter.read_boundary(&target).unwrap(), None);
        assert!(!adapter.supports_alternate(
            &target,
            &RecoveryBoundary {
                turn_id: "turn".into(),
                input_item_id: "input".into(),
                cwd: "/tmp".into(),
                provider: harness.into(),
                model: None,
                started_at_ms: 1,
                last_work_at_ms: Some(1),
                failure: crate::domain::recovery::RecoveryFailure::Retryable,
                ancestors: vec![],
            },
            &RecoveryRoute {
                provider: "other".into(),
                model: None
            },
        ));
        assert!(adapter.list_recent(None, 32).unwrap().sessions.is_empty());
        assert!(!adapter.confirms_absence("missing-session"));
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn chatgpt_typed_failure_boundary_is_pinned_to_exact_latest_input() {
    let (_fixture, adapter) =
        setup_with_policy("recovery", "chatgpt", SendMode::Queue, "browser-session").unwrap();
    let target = SessionAddress {
        instance: adapter.instance.clone(),
        native_session_id: "browser-session".into(),
    };
    let boundary = adapter.read_boundary(&target).unwrap().unwrap();
    assert_eq!(boundary.turn_id, "failed-turn");
    assert_eq!(boundary.input_item_id, "latest-user");
    assert_eq!(boundary.provider, "chatgpt");
    assert_eq!(boundary.model, None);
    assert!(
        adapter
            .submit(
                &target,
                &boundary,
                &RecoveryRoute {
                    provider: "chatgpt".into(),
                    model: None
                },
                RecoveryPermit {
                    reserve: 0,
                    quota_proof: None,
                    still_allowed: &|| true
                },
                "resume",
                &RequestKey("a".repeat(64)),
            )
            .is_err()
    );
}
#[cfg(any(target_os = "linux", target_os = "macos"))]
include!("test_support.rs");
include!("chatgpt_callback_test.rs");
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn setup_with_policy(
    mode: &str,
    harness: &str,
    initial_delivery_mode: SendMode,
    session_id: &str,
) -> Result<(Temp, AhapOpenCode), RegistryUnavailable> {
    // Tests run in parallel: two of them can read the same clock value.
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "herder-ahap-map-{}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    fs::create_dir(&dir).unwrap();
    let script = dir.join("adapter");
    fs::write(&script,r##"#!/usr/bin/python3
import hashlib,json,os,sys,time
harness=os.environ['AHAP_HARNESS'];session=os.environ['SESSION_ID'];native_id=os.environ['NATIVE_ID']
automatic=os.environ['MODE']=='automatic'
cold=os.environ['MODE'].startswith('cold')
if automatic:native_id='msg_herderauto'+hashlib.sha256(json.dumps(['herder-opencode-synthetic-queue-v1',session,'key'],separators=(',',':')).encode()).hexdigest()
for line in sys.stdin:
 r=json.loads(line);m=r['method'];p=r.get('params',{})
 with open(os.environ['TRACE'],'a') as f:f.write(m+'\n')
 if m=='initialize':v={'harness':harness,'capabilities':{'methods':['init','sendMessage','getSession','getSessionMessages','getRecoveryBoundary']+([] if os.environ['MODE']=='no_create' else ['createSession']),'deliveryModes':['start'] if harness=='opencode' else ['queue']}}
 elif m=='init':v=None
 elif m=='createSessionWithOptions':
  with open(os.environ['TRACE']+'.create','w') as f:json.dump(p['options'],f)
  v={'id':session,'harness':harness}
 elif m=='createSession' and os.environ['MODE']=='create_not_submitted':
  print(json.dumps({'jsonrpc':'2.0','id':r['id'],'error':{'code':-32000,'message':'cwd is not a registered project','data':{'outcome':'not_submitted','admitted':False,'notSubmitted':True,'retryable':False,'reason':'cwd /x не зарегистрирован как проект'}}}),flush=True);continue
 elif m=='createSession' and os.environ['MODE']=='create_error_without_proof':
  print(json.dumps({'jsonrpc':'2.0','id':r['id'],'error':{'code':-32602,'message':'invalid create settings'}}),flush=True);continue
 elif m=='createSession':
  with open(os.environ['TRACE']+'.create','w') as f:json.dump(p['options'],f)
  v={'id':session,'harness':harness}
 elif m=='getSession' and os.environ['MODE']=='status_fails':
  print(json.dumps({'jsonrpc':'2.0','id':r['id'],'error':{'code':-32000,'message':'remote'}}),flush=True);continue
 elif m=='getSession':v={'id':session,'harness':harness,'status':{'chat_running':'running','chat_unknown':'unknown'}.get(os.environ['MODE'],'idle')}
 elif m=='getRecoveryBoundary':v=({'id':session,'status':'failed','turnId':'failed-turn','inputItemId':'latest-user','startedAtMs':int(time.time()*1000)} if harness=='chatgpt' and os.environ['MODE']=='recovery' else None)
 elif m=='getQueuedContinuationState':
  mode=os.environ['MODE'];stamp=int(time.time()*1000)
  if mode=='cold_catalog_stale':stamp-=60000
  if mode=='cold_catalog_future':stamp+=60000
  v={'id':session,'harness':harness,'status':'stopped' if mode.startswith('cold_catalog_') else 'error','meta':{'nativeLoaded':mode=='cold_catalog_loaded','nativeStateObserved':mode=='cold_catalog_observed','humanStop':mode in ('cold_stopped','cold_catalog_human_stop'),'nativeColdContinuation':{'contract':'cold-queue-subscription-v1','state':'cold_preparable','sessionId':session if mode not in ('cold_invalid','cold_catalog_invalid') else 'wrong','fingerprint':'a'*64,'observedAtMs':stamp}}}
  if mode=='cold_unloaded_idle':v={'id':session,'harness':harness,'status':'idle','meta':{'nativeLoaded':False}}
  if mode=='cold_catalog_user_cancelled':v['meta']['nativeLastTurn']={'cancelledByUser':True}
  if mode=='cold_catalog_automation_stop':v['meta']['automationStop']=True
  if mode=='cold_catalog_automation_hold':v['meta']['automationStop']={'reason':'user'}
  if mode=='cold_catalog_top_human_stop':v['humanStop']=True
 elif m=='sendMessage':
  assert p['id']==session and p['options']['activeTurnOnly'] is False and p['options']['inputId']=='key'
  with open(os.environ['TRACE']+'.wire','a') as f:f.write(json.dumps(p)+'\n')
  if harness=='opencode' and not automatic:assert p['options']['start'] and p['options']['queue'] is False
  else:assert p['options']['queue'] is True and 'start' not in p['options']
  if os.environ['MODE']=='zcode_eof':sys.exit(0)
  if os.environ['MODE'] in ('turn_failed','turn_failed_no_receipt','ordinary_error','turn_failed_conflict','turn_failed_wrong_session'):
   mode=os.environ['MODE'];data={'admitted':True,'nonRetryable':True,'reason':'synthetic turn failed exactly'}
   if mode=='turn_failed':data.update({'nativeInputMessageId':native_id,'inputId':'key','sessionId':session,'harness':harness})
   if mode=='ordinary_error':data={'reason':'ordinary'}
   if mode=='turn_failed_conflict':data.update({'notSubmitted':True})
   if mode=='turn_failed_wrong_session':data.update({'sessionId':'wrong','nativeInputMessageId':native_id})
   print(json.dumps({'jsonrpc':'2.0','id':r['id'],'error':{'code':-32000,'message':'remote','data':data}}),flush=True);continue
  if os.environ['MODE']=='cold_unknown':v={'ok':False,'admissionUnknown':True,'inputId':'key'}
  elif os.environ['MODE']=='runner_receipt':v={'ok':True,'admitted':True,'pending':True,'inputId':'agent-herder:auto:key'}
  elif os.environ['MODE']=='missing':v={'ok':True,'admitted':True}
  else:v={'ok':True,'admitted':True,'nativeInputMessageId':native_id}
 elif m=='getSessionMessages':
  v=[{'id':native_id,'role':'user','text':'hi','inputId':'key'}]
  if os.environ['MODE']=='recovery' or os.environ['MODE']=='zcode_eof' and os.path.exists(os.environ['TRACE']+'.wire'):v=[{'id':native_id,'nativeMessageId':native_id,'role':'user','sourceCommandId':'queue_agent-herder:auto:key','sessionId':session}]
  if os.environ['MODE']=='duplicate':v.append({'id':native_id,'role':'assistant','text':'ambiguous'})
  if os.environ['MODE']=='callback' and p.get('includeIndexObservation') and p['id']==session:v=json.load(open('history'))
  if automatic:v=[{'id':native_id,'nativeMessageId':native_id,'role':'system','nativeInputType':'synthetic','inputId':'key','sessionId':session}]
 else:raise Exception(m)
 if m=='initialize' and os.environ['MODE']=='owner-options':v['capabilities']['methods'].append('createSessionWithOptions')
 if m=='initialize' and (automatic or os.environ['MODE']=='owner-v2'):v['capabilities'].update({'nativeProtocol':'v2','deliveryModes':['queue','start'],'nativeAutomaticContinuation':'synthetic-queue-v1'})
 if m=='initialize' and harness in ('chatgpt','zai'):v['capabilities']['nativeProtocol']='direct-cdp'
 if m=='initialize' and os.environ['MODE']=='upload-marker':v['capabilities'].update({'nativeProtocol':'direct-cdp','browserFeatures':{'attachments':True}})
 if m=='initialize' and os.environ['MODE']=='model-warning':v['capabilities']['foreignDraftWarnings']=True
 if m=='sendMessage' and os.environ['MODE']=='model-warning':v.update({'harness':harness,'inputId':'key','sessionId':session,'warning':{'code':'chatgpt_foreign_draft_restore_failed','text':'draft'}})
 if m=='initialize' and cold:v['capabilities']['methods'].append('getQueuedContinuationState');v['capabilities']['nativeAutomaticContinuation']='cold-queue-subscription-v1'
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':v}),flush=True)
"##).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let instance = InstanceRef {
        node: NodeRef("node".into()),
        instance_id: "profile".into(),
    };
    let client = AhapClient::open(AhapConfig {
        instance_id: "profile".into(),
        harness: harness.into(),
        executable: fs::canonicalize("/usr/bin/python3").unwrap(),
        args: vec![script.to_string_lossy().into_owned()],
        cwd: dir.clone(),
        env: vec![
            (
                "TRACE".into(),
                dir.join("trace").to_string_lossy().into_owned(),
            ),
            ("MODE".into(), mode.into()),
            ("SESSION_ID".into(), session_id.into()),
            (
                "NATIVE_ID".into(),
                if harness == "opencode" {
                    "msg_ABC"
                } else {
                    "native/message:β"
                }
                .into(),
            ),
        ],
        timeout: Duration::from_secs(3),
    })
    .unwrap();
    let b = AhapOpenCode::new_with_policy(
        Arc::new(client),
        instance,
        dir.clone(),
        "fixture".into(),
        AhapPortPolicy {
            harness: harness.into(),
            initial_delivery_mode,
        },
    );
    b.map(|port| (Temp(dir), port))
}
#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn zcode_cold_queue_uses_typed_read_and_one_bounded_handoff() {
    for mode in [
        "cold",
        "cold_catalog_stopped",
        "cold_invalid",
        "cold_stopped",
        "cold_unknown",
        "cold_catalog_invalid",
        "cold_catalog_stale",
        "cold_catalog_future",
        "cold_catalog_observed",
        "cold_catalog_loaded",
        "cold_catalog_user_cancelled",
        "cold_catalog_human_stop",
        "cold_catalog_automation_stop",
        "cold_catalog_automation_hold",
        "cold_catalog_top_human_stop",
    ] {
        let (fixture, adapter) =
            setup_with_policy(mode, "zcode", SendMode::Queue, "cold-exact").unwrap();
        assert!(adapter.automatic_continuation_supported());
        let address = SessionAddress {
            instance: adapter.instance.clone(),
            native_session_id: "cold-exact".into(),
        };
        let snapshot = adapter.snapshot(&address).await.unwrap();
        let invalid = matches!(
            mode,
            "cold_invalid"
                | "cold_catalog_invalid"
                | "cold_catalog_stale"
                | "cold_catalog_future"
                | "cold_catalog_observed"
                | "cold_catalog_loaded"
        );
        let stopped = mode == "cold_stopped"
            || (mode.starts_with("cold_catalog_") && mode != "cold_catalog_stopped");
        assert_eq!(snapshot.human_stop, stopped, "{mode}");
        if invalid {
            assert_eq!(snapshot.activity, SessionActivity::Unknown);
        } else {
            assert_eq!(snapshot.activity, SessionActivity::ColdPreparable);
        }
        let plan = crate::domain::adapter::decide_send(
            &snapshot,
            &crate::domain::adapter::SendCommand {
                mode: SendMode::Queue,
            },
        );
        if invalid || stopped {
            assert!(plan.is_err());
        } else {
            let outcome =
                adapter.submit_bounded(plan.unwrap(), "hi", &RequestKey("key".into()));
            if mode == "cold_unknown" {
                assert!(matches!(outcome, Err(SubmitError::OutcomeUnknown { .. })));
            } else {
                assert!(outcome.is_ok());
            }
        }
        let trace = fs::read_to_string(fixture.0.join("trace")).unwrap();
        assert!(
            trace
                .lines()
                .any(|line| line == "getQueuedContinuationState")
        );
        assert!(!trace.lines().any(|line| line == "getSession"));
        assert_eq!(
            trace.lines().filter(|line| *line == "sendMessage").count(),
            usize::from(!invalid && !stopped)
        );
    }
}
#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn automatic_composition_sets_typed_origin_and_confirms_exact_synthetic_receipt() {
    for automatic in [false, true] {
        let (fixture, adapter) =
            setup_with_policy("automatic", "opencode", SendMode::Queue, "ses_ABC").unwrap();
        assert!(adapter.automatic_continuation_supported());
        let control = if automatic {
            adapter.for_automatic_continuation()
        } else {
            adapter.clone()
        };
        let address = SessionAddress {
            instance: adapter.instance.clone(),
            native_session_id: "ses_ABC".into(),
        };
        let snapshot = adapter.snapshot(&address).await.unwrap();
        let plan = crate::domain::adapter::decide_send(
            &snapshot,
            &crate::domain::adapter::SendCommand {
                mode: SendMode::Queue,
            },
        )
        .unwrap();
        let admission = control
            .submit_bounded(plan, "hi", &RequestKey("key".into()))
            .unwrap();
        assert!(matches!(
            adapter.reconcile(&admission.receipt).await.unwrap(),
            Observation::Confirmed { .. }
        ));
        let wire = fs::read_to_string(fixture.0.join("trace.wire")).unwrap();
        let rows: Vec<Value> = wire
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].pointer("/options/origin").and_then(Value::as_str),
            automatic.then_some("automation")
        );
        assert_eq!(rows[0].pointer("/options/queue"), Some(&json!(true)));
    }
}

/// The browser runner's own pause between reads (or a stalled status read) must not forbid a queued send:
/// the page decides, and the runner's preflight still refuses a chat whose turn is running.
#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn a_chatgpt_status_read_that_fails_leaves_the_queued_send_open() {
    for (harness, opens) in [("chatgpt", true), ("opencode", false)] {
        let (_fixture, adapter) = setup_with_policy("status_fails", harness, SendMode::Queue, "chat-1").unwrap();
        let address = SessionAddress { instance: adapter.instance.clone(), native_session_id: "chat-1".into() };
        let snapshot = adapter.snapshot(&address).await;
        if !opens {
            assert!(snapshot.is_err(), "{harness}: only a browser chat is opened without its status");
            continue;
        }
        let snapshot = snapshot.unwrap();
        assert_eq!(snapshot.activity, SessionActivity::ColdPreparable);
        assert!(!snapshot.human_stop);
        let queue = crate::domain::adapter::SendCommand { mode: SendMode::Queue };
        assert!(crate::domain::adapter::decide_send(&snapshot, &queue).is_ok());
        let start = crate::domain::adapter::SendCommand { mode: SendMode::Start };
        assert!(crate::domain::adapter::decide_send(&snapshot, &start).is_err(), "no guess that the chat is idle");
    }
}

/// The runner proves non-admission in error.data: the create is definitely not sent,
/// and the caller gets the runner's reason instead of an unknown outcome.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_create_refused_with_not_submitted_proof_is_definitely_not_sent_with_reason() {
    let (_fixture, adapter) = setup("create_not_submitted");
    assert_eq!(
        adapter.create_root_bounded("key", ""),
        Err(SubmitError::DefinitelyNotSent {
            reason: "cwd /x не зарегистрирован как проект".into(),
        })
    );
}

/// Without the complete not-submitted proof the same refusal stays an unknown outcome.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_create_error_without_not_submitted_proof_stays_unknown() {
    let (_fixture, adapter) = setup("create_error_without_proof");
    assert!(matches!(
        adapter.create_root_bounded("key", ""),
        Err(SubmitError::OutcomeUnknown { receipt: None, .. })
    ));
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn admitted_failed_turn_retains_receipt_and_reason_without_repeating() {
    for harness in ["zcode", "opencode"] {
        let mode = if harness == "opencode" { SendMode::Start } else { SendMode::Queue };
        for fixture in ["turn_failed", "turn_failed_no_receipt", "ordinary_error", "turn_failed_conflict", "turn_failed_wrong_session", "zcode_eof"] {
            let (f, adapter) = setup_with_policy(fixture, harness, mode, "fixture-session").unwrap();
            let target = SessionAddress {instance: adapter.instance.clone(), native_session_id: "fixture-session".into()};
            let result = adapter.submit_bounded(DispatchPlan {target:target.clone(), mode, expected_turn:None}, "hi", &RequestKey("key".into())).unwrap_err();
            if matches!(fixture,"turn_failed"|"turn_failed_no_receipt") {
                let expected = (fixture=="turn_failed").then(|| NativeReceipt {target,native_id:
                    ReceiptReference::Message(if harness=="opencode" {"msg_ABC"} else {"native/message:β"}.into()).encode()});
                assert_eq!(result,SubmitError::TurnFailed {receipt:expected,reason:"synthetic turn failed exactly".into()});
            } else { assert!(matches!(result, SubmitError::OutcomeUnknown{receipt:None,..}), "{result:?}"); }
            drop(adapter);
            let trace=fs::read_to_string(f.0.join("trace")).unwrap();
            assert_eq!(trace.lines().filter(|m| *m=="sendMessage").count(), 1);
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn requested_model_without_switch_is_reported_after_successful_send() {
    use crate::domain::turn_settings::TurnSettings;
    let (fixture, adapter) =
        setup_with_policy("success", "zai", SendMode::Queue, "sesABC").unwrap();
    let settings = TurnSettings {
        model: Some("requested-model".into()),
        ..TurnSettings::default()
    };
    let plan = DispatchPlan {
        target: SessionAddress {
            instance: adapter.instance.clone(),
            native_session_id: "sesABC".into(),
        },
        mode: SendMode::Queue,
        expected_turn: None,
    };
    let payload = SendPayload::from("hi").with_settings(Some(&settings));
    let admission = adapter.submit_bounded_payload(plan, payload, &RequestKey("key".into())).unwrap();
    let wire = fs::read_to_string(fixture.0.join("trace.wire")).unwrap();
    assert_eq!(wire.lines().count(), 1);
    let sent: serde_json::Value = serde_json::from_str(wire.trim()).unwrap();
    assert!(sent["options"].get("model").is_none());
    assert_eq!(admission.warning.expect("requested model was silently dropped")["code"], "model_not_applied");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn requested_model_warning_preserves_adapter_warning() {
    use crate::domain::turn_settings::TurnSettings;
    let (_fixture, adapter) =
        setup_with_policy("model-warning", "chatgpt", SendMode::Queue, "sesABC").unwrap();
    let settings = TurnSettings { model: Some("requested-model".into()), ..TurnSettings::default() };
    let plan = DispatchPlan {
        target: SessionAddress { instance: adapter.instance.clone(), native_session_id: "sesABC".into() },
        mode: SendMode::Queue,
        expected_turn: None,
    };
    let admission = adapter.submit_bounded_payload(plan, SendPayload::from("hi").with_settings(Some(&settings)), &RequestKey("key".into())).unwrap();
    let warning = admission.warning.unwrap();
    assert_eq!(warning["code"], "model_not_applied");
    assert_eq!(warning["previous_warning"]["code"], "chatgpt_foreign_draft_restore_failed");
    assert_eq!(warning["previous_warning"]["text"], "draft");
}
