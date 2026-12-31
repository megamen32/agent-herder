use super::*;
use crate::application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
const TEST_REMOTE: &str = "c0010000-0000-4000-8000-000000000001";

struct ActivityBrowser {
    calls: Mutex<Vec<(String, Value)>>,
    activities: Mutex<std::collections::VecDeque<&'static str>>,
    available: bool,
    matched: bool,
    parallel_calls: bool,
    hint_tab: u64,
    next_tab: std::sync::atomic::AtomicU64,
    anchor_activity_error: bool,
    release_gate: Option<Arc<ReleaseGate>>,
    observe_gate: Option<Arc<ReleaseGate>>,
}

fn hint_options(expression: &str, operation: &str) -> Value {
    let marker = format!(").{operation}(");
    serde_json::from_str(
        expression
            .rsplit_once(&marker)
            .unwrap()
            .1
            .strip_suffix(')')
            .unwrap(),
    )
    .unwrap()
}

impl BrowserMcp for ActivityBrowser {
    fn supports_parallel_calls(&self) -> bool {
        self.parallel_calls
    }

    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        crate::adapters::browser::schema_check::assert_valid(tool, &args);
        self.calls.lock().unwrap().push((tool.into(), args.clone()));
        match tool { "browser_tabs" if args["action"] == "list" => Ok(json!({"tabs":[],"leases":[]})),
            "browser_tabs" if args["action"] == "create" => {
                let tab=self.next_tab.fetch_add(1,Ordering::SeqCst);
                Ok(json!({"tab":{"tabId":tab},"lease":{"leaseId":format!("lease-{tab}")}}))
            }
            "browser_tab_release" => {
                if args["tabId"]==2 && let Some(gate)=&self.release_gate { gate.hold(); }
                Ok(Value::Null)
            }
            "browser_tabs" => Ok(Value::Null),
            "browser_tab_claim" => Ok(json!({"lease":{"leaseId":"lease-2"}})),
            "browser_cdp" if args["method"] == "Runtime.evaluate" => {
                let expression = args["params"]["expression"].as_str().unwrap();
                let value = if expression.contains("herder.answer_ready.probe") {
                    json!({"clockMs":1000,"documentId":"fixture-document",
                        "origin":"https://chatgpt.com","route":if self.available {Some(TEST_REMOTE)} else {None}})
                } else if expression.contains("herder.answer_ready.observe") {
                    assert_eq!(args["browserId"], "fixture");
                    assert_eq!(args["tabId"], self.hint_tab);
                    assert_eq!(args["leaseId"], format!("lease-{}",self.hint_tab));
                    if let Some(gate) = &self.observe_gate { gate.hold(); }
                    let options = hint_options(expression, "observe");
                    let events = if self.matched {
                        json!([{"seq":1,"script":"herder-chatgpt-answer-ready","name":"answer-ready",
                            "data":{"conversationId":TEST_REMOTE,"messageId":"assistant-1","ts":1}}])
                    } else {
                        json!([])
                    };
                    json!({"owner":options["owner"],"documentId":options["documentId"],
                        "deadlineMs":options["deadlineMs"],"available":true,"cleaned":true,
                        "next":1,"events":events,"state":null})
                } else if expression == "({origin:location.origin,path:location.pathname,href:location.href})" {
                    // Tab 2 owns the conversation in both the bound-draft and writer cleanup fixtures.
                    let path = if args["tabId"] == 2 { format!("/c/{TEST_REMOTE}") } else { "/".into() };
                    json!({"origin":"https://chatgpt.com","href":format!("https://chatgpt.com{path}"),"path":path})
                } else if expression.contains("herder.chatgpt.activity") {
                    if self.anchor_activity_error && args["tabId"]==1 {
                        return Err(ParentSinkError::unknown("fixture_anchor_activity_failed"));
                    }
                    let activity = self.activities.lock().unwrap().pop_front().unwrap();
                    if activity == "fixture_error" {
                        return Err(ParentSinkError::unknown("fixture_native_recheck_failed"));
                    }
                    json!({"origin":"https://chatgpt.com", "scope":"a".repeat(64), "value":{"id":TEST_REMOTE,"activity":activity}})
                } else {
                    json!({"origin":"https://chatgpt.com", "scope":"a".repeat(64)})
                };
                Ok(json!({"result":{"value":value}}))
            }
            "browser_cdp" => Ok(json!({})),
            // The network script of a created tab; it is not armed in these fixtures.
            "browser_script_save" | "browser_script_delete" => Ok(json!({"armed": false})),
            "browser_script_list" => Ok(json!({"value": []})),
            "browser_script_events" => Ok(json!({"events": [], "next": 0})),
            _ => panic!("unexpected operation: {tool}"),
        }
    }
}

fn activity_config(home:&std::path::Path,browser:Arc<ActivityBrowser>)->Config {
    Config {
        provider: Provider::ChatGpt,
        identity: crate::adapters::cdp::CdpTargetIdentity {
            node_id: "node".into(),
            instance_id: "instance".into(),
            browser_context_id: "fixture".into(),
            target_id: "bezbrowser-anchor".into(),
        },
        endpoint: "https://chatgpt.com".into(),
        scope: "a".repeat(64),
        origin_port: None,
        extension: None,
        browser_id: Some("fixture".into()),
        bezbrowser_namespace: Some("fixture".into()),
        bezbrowser_legacy_namespace: None,
        bezbrowser: Some(browser.clone()),
        home: home.into(),
        cwd: home.into(),
    }
}

async fn activity_fixture(
    available: bool,
    matched: bool,
    activities: &[&'static str],
) -> (Vec<BrowserActivity>, Vec<(String, Value)>) {
    activity_fixture_with_parallel_calls(available, matched, activities, true).await
}

async fn activity_fixture_with_parallel_calls(
    available: bool,
    matched: bool,
    activities: &[&'static str],
    parallel_calls: bool,
) -> (Vec<BrowserActivity>, Vec<(String, Value)>) {
    let home = tempfile::tempdir().unwrap();
    let browser = Arc::new(ActivityBrowser {
        calls: Mutex::new(vec![]),
        activities: Mutex::new(activities.iter().copied().collect()),
        available,
        matched,
        parallel_calls,
        hint_tab:1, next_tab:std::sync::atomic::AtomicU64::new(1),
        anchor_activity_error:false, release_gate:None, observe_gate:None,
    });
    let config = activity_config(home.path(),browser.clone());
    let mut sessions = Sessions::open(&config).await.unwrap();
    let mut result = Vec::new();
    while !browser.activities.lock().unwrap().is_empty() {
        result.push(sessions.activity(&config, TEST_REMOTE, None).await.unwrap());
        // The test waits for its fake receipt; the public get/cancel path
        // must never wait for an unfinished hint (covered in protocol.rs).
        if let Some(hint) = &mut sessions.answer_ready
            && let Some(active) = &mut hint.active
        {
            active.refresh(true).await;
        }
    }
    if activities == ["busy", "busy", "fixture_error"] { assert_eq!(observed::get(&config, TEST_REMOTE).unwrap().activity, BrowserActivity::Busy); }
    sessions.prepare_close().await.unwrap();
    sessions.close().await;
    let calls = browser.calls.lock().unwrap().clone();
    (result, calls)
}

#[tokio::test]
async fn get_session_prefers_the_saved_chat_tab_to_a_failing_anchor() {
    let home = tempfile::tempdir().unwrap();
    let browser = Arc::new(ActivityBrowser {
        calls: Mutex::new(vec![]), activities: Mutex::new(["busy", "busy"].into()),
        available: false, matched: false, parallel_calls: false,
        hint_tab: 2, next_tab: std::sync::atomic::AtomicU64::new(1),
        anchor_activity_error: true, release_gate: None, observe_gate: None,
    });
    let config = activity_config(home.path(), browser.clone());
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    sessions.drafts.bind(&draft.id, TEST_REMOTE, "input", "bezbrowser-tab-2").unwrap();
    // The persistent runner already has an unrelated home anchor. Both forms
    // of the request must prefer the actual conversation, not that home page.
    for id in [config.provider.public_route(TEST_REMOTE), config.provider.public_draft(&draft)] {
        assert_eq!(sessions.get(&config, &id).await.unwrap()["status"], "running");
    }
    sessions.close().await;
    let calls = browser.calls.lock().unwrap();
    let activity_tabs: Vec<_> = calls.iter().filter_map(|(_, args)| {
        args["params"]["expression"].as_str()?.contains("herder.chatgpt.activity")
            .then(|| args["tabId"].as_u64().unwrap())
    }).collect();
    assert_eq!(activity_tabs, [2, 2]);
}

#[tokio::test]
async fn serialized_transport_uses_native_activity_without_optional_hint() {
    let (values, calls) = activity_fixture_with_parallel_calls(
        true, false, &["busy", "busy"], false,
    ).await;
    assert_eq!(values, [BrowserActivity::Busy, BrowserActivity::Busy]);
    assert!(!calls.iter().any(|(_, args)| args["params"]["expression"].as_str()
        .is_some_and(|expression| expression.contains("herder.answer_ready."))));
}

#[test]
fn optional_recheck_keeps_a_confirmed_native_observation_on_error() {
    use BrowserActivity::{Busy, Idle, Unknown};
    for (initial, rechecked, expected) in [
        (Busy, None, Busy), (Busy, Some(Idle), Idle),
        (Busy, Some(Busy), Busy), (Busy, Some(Unknown), Unknown),
        (Idle, None, Idle), (Unknown, None, Unknown),
    ] {
        assert_eq!(native_hint_recheck_status(initial, rechecked), expected);
    }
}

#[tokio::test]
async fn failed_hint_recheck_preserves_the_first_native_busy() {
    let (values, _) = activity_fixture(true, true, &["busy", "busy", "fixture_error"]).await;
    assert_eq!(values, [BrowserActivity::Busy, BrowserActivity::Busy]);
    let (values, _) = activity_fixture(true, true, &["busy", "busy", "idle"]).await;
    assert_eq!(values, [BrowserActivity::Busy, BrowserActivity::Idle]);
}

#[tokio::test]
async fn owned_answer_hint_rechecks_native_state_and_unavailable_is_cached() {
    let (values, calls) = activity_fixture(true, true, &["busy", "busy", "idle"]).await;
    assert_eq!(values, [BrowserActivity::Busy, BrowserActivity::Idle]);
    assert!(
        !calls
            .iter()
            .any(|(tool, args)| tool == "browser_script_save" && args["scope"]["leaseId"].is_null() && args["scope"]["tabId"].is_null())
    );
    let probes = |calls: &[(String, Value)]| {
        calls
            .iter()
            .filter(|(_, args)| {
                args["params"]["expression"]
                    .as_str()
                    .is_some_and(|s| s.contains("herder.answer_ready.probe"))
            })
            .count()
    };
    assert_eq!(probes(&calls), 1);

    let (values, calls) = activity_fixture(false, false, &["busy", "busy", "busy"]).await;
    assert_eq!(
        values,
        [
            BrowserActivity::Busy,
            BrowserActivity::Busy,
            BrowserActivity::Busy
        ]
    );
    assert_eq!(probes(&calls), 1, "cache the unavailable bound target");
    assert!(!calls.iter().any(|(_, args)| {
        args["params"]["expression"]
            .as_str()
            .is_some_and(|s| s.contains("herder.answer_ready.observe"))
    }));

    let (values, _) = activity_fixture(true, false, &["busy", "busy"]).await;
    assert_eq!(
        values,
        [BrowserActivity::Busy, BrowserActivity::Busy],
        "an empty hint cannot manufacture Idle or an extra native read"
    );
}

#[derive(Default)]
struct StopBrowser {
    calls: Mutex<Vec<(String, Value)>>,
    uncertain: AtomicBool,
}

impl BrowserMcp for StopBrowser {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        self.calls.lock().unwrap().push((tool.into(), args.clone()));
        let result = match tool { "browser_tabs" if args["action"] == "list" => json!({"tabs":[],"leases":[]}),
            "browser_tabs" if args["action"] == "create" => json!({
                "tab": {"tabId": 1}, "lease": {"leaseId": "lease-1"}
            }),
            "browser_tab_claim" => json!({"lease": {"leaseId": "lease-2"}}),
            "browser_tab_release" => Value::Null,
            "browser_cdp" if args["method"] == "Runtime.evaluate" => {
                let expression = args["params"]["expression"].as_str().unwrap();
                let tab = args["tabId"].as_u64().unwrap();
                let value = if expression.contains("herder.chatgpt.cancel") {
                    if self.uncertain.load(Ordering::SeqCst) {
                        json!({"origin":"https://chatgpt.com", "scope":"a".repeat(64), "error":"unconfirmed"})
                    } else {
                        json!({"origin":"https://chatgpt.com", "scope":"a".repeat(64),
                            "value":{"id":TEST_REMOTE, "inputMessageId":"input", "stopped":tab == 1}})
                    }
                } else if expression.contains("location.pathname") {
                    json!({"origin":"https://chatgpt.com", "path":format!("/c/{TEST_REMOTE}"), "href":format!("https://chatgpt.com/c/{TEST_REMOTE}")})
                } else {
                    json!({"origin":"https://chatgpt.com", "scope":"a".repeat(64)})
                };
                json!({"result":{"value":value}})
            }
            "browser_cdp" => json!({}),
            _ => panic!("unexpected fake browser operation: {tool}"),
        };
        Ok(result)
    }
}

#[tokio::test]
async fn stop_uses_sending_anchor_once_with_two_targets() {
    let home = tempfile::tempdir().unwrap();
    let browser = Arc::new(StopBrowser::default());
    let config = Config {
        provider: Provider::ChatGpt,
        identity: crate::adapters::cdp::CdpTargetIdentity {
            node_id: "node".into(),
            instance_id: "instance".into(),
            browser_context_id: "fixture".into(),
            target_id: "bezbrowser-anchor".into(),
        },
        endpoint: "https://chatgpt.com".into(),
        scope: "a".repeat(64),
        origin_port: None,
        extension: None,
        browser_id: Some("fixture".into()),
        bezbrowser_namespace: Some("fixture".into()),
        bezbrowser_legacy_namespace: None,
        bezbrowser: Some(browser.clone()),
        home: home.path().into(),
        cwd: home.path().into(),
    };
    let mut sessions = Sessions::open(&config).await.unwrap();
    let id = sessions.drafts.create("fixture").unwrap().id;
    sessions.drafts.begin(&id).unwrap();
    sessions
        .drafts
        .bind(&id, TEST_REMOTE, "input", "bezbrowser-tab-2")
        .unwrap();
    assert!(sessions.cancel(&config, &id, "input").await.unwrap());
    browser.uncertain.store(true, Ordering::SeqCst);
    assert!(sessions.cancel(&config, &id, "input").await.is_err());
    let calls = browser.calls.lock().unwrap();
    let stops: Vec<_> = calls
        .iter()
        .filter(|(tool, args)| {
            tool == "browser_cdp"
                && args["params"]["expression"]
                    .as_str()
                    .is_some_and(|s| s.contains("herder.chatgpt.cancel"))
        })
        .map(|(_, args)| args["tabId"].as_u64().unwrap())
        .collect();
    assert_eq!(
        stops,
        [1, 1],
        "each stop must target the sending tab exactly once"
    );
    assert!(
        !calls
            .iter()
            .any(|(tool, args)| tool == "browser_tab_claim" && args["tabId"] == 2)
    );
}


#[cfg(test)]
mod recovery;

#[cfg(test)]
mod legacy_draft_read;

#[derive(Default)]
struct ReleaseGate {
    entered: tokio::sync::Notify,
    armed: AtomicBool,
    released: Mutex<bool>,
    release: std::sync::Condvar,
}

impl ReleaseGate {
    fn hold(&self) {
        if !self.armed.load(Ordering::SeqCst) { return; }
        self.entered.notify_one();
        let mut released=self.released.lock().unwrap();
        while !*released { released=self.release.wait(released).unwrap(); }
    }

    fn open(&self) {
        *self.released.lock().unwrap()=true;
        self.release.notify_all();
    }
}


#[test]
fn exact_browser_session_rows_declare_attachment_delivery_without_opening_a_page() {
    let home = tempfile::tempdir().unwrap();
    let browser = Arc::new(ActivityBrowser {
        calls: Mutex::new(vec![]), activities: Mutex::new(Default::default()),
        available: false, matched: false, parallel_calls: false,
        hint_tab: 1, next_tab: std::sync::atomic::AtomicU64::new(1),
        anchor_activity_error: false, release_gate: None, observe_gate: None,
    });
    let config = activity_config(home.path(), browser.clone());
    let dot = format!("dot_{}_{}", "0".repeat(64), "a".repeat(32));
    let task = format!("dottask_{}", "b".repeat(32));
    let placed = format!("{dot}#{}~TaskTopic_{}", "c".repeat(32), "b".repeat(32));
    assert!(crate::adapters::chatgpt::dots::is_session(&dot));
    assert!(crate::adapters::chatgpt::dot_tasks::is_session(&task));
    assert!(crate::adapters::chatgpt::dot_tasks::placed(&placed).is_some());
    let declaration = |remote: &str| {
        let id = config.provider.public_route(remote);
        // Exercise the actual native route classifier, not a harness-global capability.
        let SessionId::Remote(parsed) = config.provider.parse_id(&id).unwrap() else { panic!("expected existing remote") };
        session(&config, &id, "fixture", BrowserActivity::Unknown, Some(parsed))["meta"]["attachmentDelivery"].clone()
    };
    let caps = |allowed| json!({"imageInput":allowed,"fileInput":allowed,"maxFiles":16,"maxTotalBytes":2*1024*1024});
    assert_eq!(declaration(TEST_REMOTE), caps(true));
    assert_eq!(declaration(&dot), caps(true));
    assert_eq!(attachment_delivery(Provider::ChatGpt,&config.provider.public_route(&dot),None,false),Some(caps(false)));
    assert_eq!(declaration(&task), caps(false));
    // A placed topic is not a normal native route. Its row uses the exact registered task id.
    assert_eq!(session(&config, &config.provider.public_route(&task), "fixture", BrowserActivity::Unknown, Some(&placed))["meta"]["attachmentDelivery"], caps(false));
    assert!(browser.calls.lock().unwrap().is_empty(), "metadata must not open a page");
}


#[test]
fn attachment_declaration_accepts_only_an_admitted_draft_bound_to_an_ordinary_route() {
    let mut draft = Draft { id:"draft:fixture".into(), title:"fixture".into(), state:DraftState::Admitted,
        remote_id:Some(TEST_REMOTE.into()), target_id:None, first_message:None, zai_attempt:None, chatgpt_attempt:None };
    let id = "chatgpt::draft%3Afixture";
    let enabled = |draft: &Draft| attachment_delivery(Provider::ChatGpt, id, Some(draft), true).unwrap()["imageInput"].as_bool().unwrap();
    assert!(enabled(&draft));
    for state in [DraftState::Pending, DraftState::Sending, DraftState::Uncertain] {
        draft.state = state;
        assert!(!enabled(&draft));
    }
    draft.state = DraftState::Admitted;
    for remote in [None, Some("dot_0000000000000000000000000000000000000000000000000000000000000000_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"), Some("dottask_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"), Some("dot_0000000000000000000000000000000000000000000000000000000000000000_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa#cccccccccccccccccccccccccccccccc~TaskTopic_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")] {
        draft.remote_id = remote.map(str::to_owned);
        assert!(!enabled(&draft));
    }
    assert_eq!(attachment_delivery(Provider::ChatGpt, id, None, true).unwrap()["imageInput"], false);
    draft.remote_id = Some(TEST_REMOTE.into());
    assert_eq!(attachment_delivery(Provider::ChatGpt, "chatgpt::draft%3Aother", Some(&draft), true).unwrap()["imageInput"], false);
}
