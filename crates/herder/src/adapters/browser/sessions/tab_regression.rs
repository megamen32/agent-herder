use super::*;
use crate::application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError};
use std::sync::{Arc, atomic::{AtomicBool, AtomicUsize, Ordering}};

const REMOTE: &str = "c0010000-0000-4000-8000-000000000001";

#[derive(Default)]
pub(super) struct Browser(pub(super) AtomicUsize, std::sync::atomic::AtomicBool, AtomicUsize, pub(super) AtomicUsize);

#[tokio::test]
async fn cold_send_uses_bound_conversation_without_home_or_new_tab() {
    struct Conversation(AtomicUsize, String);
    impl BrowserMcp for Conversation {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            let value = match tool {
                "browser_tabs" if args["action"] == "list" => json!({
                    "browserId":"fixture", "routeLabelsVersion":1, "leases":[],
                    "tabs":[{"tabId":404,"windowId":7,"routeKey":self.1,
                        "url":format!("https://chatgpt.com/c/{REMOTE}")}]
                }),
                "browser_tab_claim" => {
                    assert_eq!(args["tabId"], 404);
                    if let Some(expected) = args.get("expectedRoute") {
                        assert_eq!(expected, &json!({"windowId":7,"routeKey":self.1}));
                    }
                    json!({"lease":{"leaseId":"claim"}})
                }
                "browser_tab_release" => Value::Null,
                "browser_cdp" if args["method"] == "Runtime.evaluate" => {
                    let expr = args["params"]["expression"].as_str().unwrap();
                    if expr.contains("__herderCdpInsertTextTicket") && !expr.starts_with("/* herder.chatgpt.") {
                        return Ok(json!({"result":{"value":true}}));
                    }
                    let mut value = json!({"origin":"https://chatgpt.com","scope":"a".repeat(64),
                        "href":format!("https://chatgpt.com/c/{REMOTE}"),"path":format!("/c/{REMOTE}")});
                    value["value"] = if expr.contains("herder.chatgpt.baseline") { json!([]) }
                        else if expr.contains("herder.chatgpt.click") { self.0.fetch_add(1,Ordering::SeqCst); json!(true) }
                        else if expr.contains("herder.chatgpt.receipt") { json!({"id":REMOTE,"messageId":"receipt"}) }
                        else { json!(true) };
                    json!({"result":{"value":value}})
                }
                "browser_cdp" => json!({"result":{"value":true}}),
                _ => panic!("unexpected browser operation: {tool}"),
            };
            Ok(value)
        }
    }
    let home = tempfile::tempdir().unwrap();
    let mut config = config(home.path(), Arc::new(Browser::default()));
    let route = DraftStore::target_binding("chatgpt", &config.scope, "fixture", "node", "instance", &format!("conversation/{REMOTE}"));
    let browser = Arc::new(Conversation(AtomicUsize::new(0), format!("chatgpt:{route}")));
    config.bezbrowser = Some(browser.clone());
    let mut labelled = Sessions::for_request(&config, REMOTE, true).await.unwrap();
    assert_eq!(labelled.send(&config, REMOTE, "by-route", "hello", &[], None, None).await.unwrap(), "receipt");
    labelled.close().await;
    let store = Sessions::store(&config);
    let draft = store.create("fixture").unwrap();
    store.begin(&draft.id).unwrap();
    store.bind(&draft.id, REMOTE, "input", "bezbrowser-tab-404").unwrap();
    let id = config.provider.public_draft(&draft);
    let mut sessions = Sessions::for_request(&config, &id, true).await.unwrap();
    assert_eq!(sessions.send(&config, &id, "followup", "hello", &[], None, None).await.unwrap(), "receipt");
    sessions.close().await;
    assert!(Sessions::for_request(&config, "another", true).await.is_err());
    assert_eq!(browser.0.load(Ordering::SeqCst), 2);
}

impl BrowserMcp for Browser {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        Ok(match tool {
            "browser_tabs" if args["action"] == "list" => json!({"tabs":[],"leases":[]}),
            "browser_tabs" if args["action"] == "create" => {
                let tab = self.0.fetch_add(1, Ordering::SeqCst) + 1;
                json!({"tab":{"tabId":tab},"lease":{"leaseId":format!("lease-{tab}")}})
            }
            "browser_tabs" if args["action"] == "close" => { self.3.fetch_add(1, Ordering::SeqCst); json!({"closed":true}) }
            "browser_tab_claim" => json!({"lease":{"leaseId":"lease-claim"}}),
            "browser_cdp" if args["method"] == "Runtime.evaluate" => {
                let expr = args["params"]["expression"].as_str().unwrap();
                let value = if expr.contains("herder.reserved") {
                    json!(!self.1.load(Ordering::SeqCst))
                } else if expr.contains("herder.chatgpt.baseline") {
                    self.2.fetch_add(1, Ordering::SeqCst);
                    json!({"origin":"https://chatgpt.com","scope":"a".repeat(64),"value":[]})
                } else if expr.contains("herder.chatgpt.activity") {
                    json!({"origin":"https://chatgpt.com","scope":"a".repeat(64),"value":{"id":REMOTE,"activity":"unknown"}})
                } else if expr.contains("location.pathname") {
                    json!({"origin":"https://chatgpt.com","path":"/","href":"https://chatgpt.com/"})
                } else {
                    json!({"origin":"https://chatgpt.com","scope":"a".repeat(64)})
                };
                json!({"result":{"value":value}})
            }
            _ => Value::Null,
        })
    }
}

#[tokio::test]
async fn full_profile_fails_open_by_evicting_the_oldest_read_tab_or_asking() {
    struct Full(Arc<Browser>,String,AtomicBool,&'static str);
    impl BrowserMcp for Full {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            if tool == "browser_tab_release" && args["tabId"] == 7 { self.2.store(false,Ordering::SeqCst); }
            if let Some(expr) = args["params"]["expression"].as_str() {
                if expr.contains("location.pathname") && args["tabId"] == 6 {
                    return Ok(json!({"result":{"value":{"origin":"https://chatgpt.com","path":"/c/c0010000-0000-4000-8000-000000000006","href":"https://chatgpt.com/c/c0010000-0000-4000-8000-000000000006"}}}));
                }
                if expr.contains("data-chatgpt-selection-message-id") {
                    return Ok(json!({"result":{"value":{"marker":self.1,"href":"https://chatgpt.com/c/c0010000-0000-4000-8000-000000000007","role":"assistant","id":self.3,"editors":[0],"files":0,"stop":[self.0.1.load(Ordering::SeqCst)],"user":false}}}));
                }
                if expr.starts_with("/* herder.chatgpt.read */") {
                    let id = format!("c0010000-0000-4000-8000-{:012}", args["tabId"].as_u64().unwrap_or_default());
                    return Ok(json!({"result":{"value":{"origin":"https://chatgpt.com","scope":"a".repeat(64),"value":{"id":id,"messages":[{"id":self.3,"role":"assistant","text":"done","create_time":null,"model":null,"completionStatus":"finished_successfully","endTurn":true}]}}}}));
                }
            }
            if tool == "browser_tabs" && args["action"] == "list" {
                let tabs: Vec<_> = (1..=super::super::tab_open::HARD_CEILING as u64).filter(|id| *id != 7 || self.0.3.load(Ordering::SeqCst)==0)
                    .map(|id| json!({"tabId":id,"leased":id==7 && self.2.load(Ordering::SeqCst),"windowId":1,"routeKey":(id<=super::super::tab_capacity::LIMIT as u64+1).then_some("codex:fixture"),"url":format!("https://chatgpt.com/c/c0010000-0000-4000-8000-{id:012}")})).collect();
                return Ok(json!({"tabs":tabs,"leases":[]}));
            }
            if tool == "browser_tabs" && args["action"] == "close" {assert_eq!(args["tabId"],7);}
            if tool == "browser_tabs" && args["action"] == "create" {assert_eq!(self.0.3.load(Ordering::SeqCst),1);}
            self.0.call(tool,args)
        }
    }
    let home=tempfile::tempdir().unwrap();
    let browser=Arc::new(Browser::default());
    let mut config=config(home.path(),browser.clone());
    let store=Sessions::store(&config);
    let memory=super::super::tab_open::memory(&config).unwrap();
    let mut drafts=Vec::new();
    for (id,read_at) in [(6,30),(7,10)] {
        let draft=store.create("fixture").unwrap();
        store.begin(&draft.id).unwrap();
        let remote=format!("c0010000-0000-4000-8000-{id:012}");
        store.bind(&draft.id,&remote,"input",&format!("bezbrowser-tab-{id}")).unwrap();
        memory.remember_tab(&draft.id,id).unwrap();
        memory.remember_tab(&format!("idle:{remote}:answer"),read_at).unwrap();
        drafts.push(draft);
    }
    let install=|config: &mut Config, marker: &str, leased: bool, answer: &'static str| {
        config.bezbrowser=Some(Arc::new(Full(browser.clone(),marker.to_owned(),AtomicBool::new(leased),answer)));
    };
    // A generating page, a conversation that continued after herder's read and a leased tab are all left alone: herder asks instead of refusing.
    browser.1.store(true,Ordering::SeqCst);
    install(&mut config,"",false,"answer");
    assert!(matches!(super::super::tab_open::open_now(&config,super::super::tab_choice::Intent::Fresh,&[]).await,Err(RpcError::TabAsk)));
    browser.1.store(false,Ordering::SeqCst);
    install(&mut config,&drafts[1].id,false,"newer");
    assert!(matches!(super::super::tab_open::open_now(&config,super::super::tab_choice::Intent::Fresh,&[]).await,Err(RpcError::TabAsk)));
    install(&mut config,&drafts[1].id,true,"answer");
    assert!(matches!(super::super::tab_open::open_now(&config,super::super::tab_choice::Intent::Fresh,&[]).await,Err(RpcError::TabAsk)));
    assert_eq!((browser.0.load(Ordering::SeqCst),browser.3.load(Ordering::SeqCst)),(0,0),"nothing was created or closed");
    // Quiet and released, the oldest read tab closes; herder's own reader moves off it first.
    memory.remember_tab("anchor",6).unwrap();
    let reader=Page::attach(&config,"bezbrowser-tab-7").await.unwrap();
    let mut sessions=Sessions::with_anchor(&config,reader).unwrap();
    sessions.create(&config,"fresh").await.unwrap();
    assert_eq!(sessions.anchor.target(),"bezbrowser-tab-6");
    assert_eq!(memory.remembered_tab("evicted:c0010000-0000-4000-8000-000000000007").unwrap(),Some(7));
    assert_eq!((browser.0.load(Ordering::SeqCst),browser.3.load(Ordering::SeqCst)),(1,1));
    sessions.anchor.release().await;
}

#[tokio::test]
async fn finished_conversation_keeps_no_cached_writer_lease() {
    struct Finishing(Arc<dyn BrowserMcp + Send + Sync>,Arc<std::sync::Mutex<Vec<u64>>>);
    impl BrowserMcp for Finishing {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            if tool == "browser_tab_release" { self.1.lock().unwrap().push(args["tabId"].as_u64().unwrap_or(0)); }
            if args["method"] == "Runtime.evaluate" && args["tabId"] == 8
                && args["params"]["expression"].as_str().is_some_and(|s| s.contains("location.pathname") && !s.starts_with("/* herder.chatgpt.")) {
                return Ok(json!({"result":{"value":{"origin":"https://chatgpt.com","path":format!("/c/{REMOTE}"),"href":format!("https://chatgpt.com/c/{REMOTE}")}}}));
            }
            self.0.call(tool, args)
        }
    }
    let home=tempfile::tempdir().unwrap();
    let released=Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut config=config(home.path(),Arc::new(Browser::default()));
    config.bezbrowser=Some(Arc::new(Finishing(config.bezbrowser.clone().unwrap(),released.clone())));
    let memory=super::super::tab_open::memory(&config).unwrap();
    let reader=Page::attach(&config,"bezbrowser-tab-7").await.unwrap();
    let mut sessions=Sessions::with_anchor(&config,reader).unwrap();
    sessions.writer=Some((REMOTE.to_owned(),Page::attach(&config,"bezbrowser-tab-8").await.unwrap()));
    // An unfinished conversation keeps its cached writer: its lease is renewed, never dropped.
    assert_eq!(sessions.read_activity(&config,REMOTE,Some("bezbrowser-tab-8")).await.unwrap(),BrowserActivity::Unknown);
    assert_eq!(sessions.writer.as_ref().map(|(_,page)|page.target()),Some("bezbrowser-tab-8"));
    assert!(released.lock().unwrap().is_empty());
    // Once the final answer is read, the same conversation is served through a short lease.
    memory.remember_tab(&format!("idle:{REMOTE}:answer"),5).unwrap();
    assert_eq!(sessions.read_activity(&config,REMOTE,Some("bezbrowser-tab-8")).await.unwrap(),BrowserActivity::Unknown);
    assert!(sessions.writer.is_none(),"a finished conversation must not stay cached as the writer");
    assert_eq!(*released.lock().unwrap(),vec![8,8]);
    sessions.close().await;
}

#[tokio::test]
async fn repeated_drafts_evict_reserved_tabs_before_opening_more() {
    struct Limited(Arc<Browser>);
    impl BrowserMcp for Limited {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            if tool == "browser_tabs" && args["action"] == "list" {
                let active = 4 + self.0.0.load(Ordering::SeqCst) - self.0.3.load(Ordering::SeqCst);
                let tabs: Vec<_> = (0..active).map(|i| json!({"tabId": 1000 + i, "url":"https://chatgpt.com/"})).collect();
                return Ok(json!({"tabs":tabs,"leases":[]}));
            }
            self.0.call(tool, args)
        }
    }
    let home = tempfile::tempdir().unwrap();
    let browser = Arc::new(Browser::default());
    let mut config = config(home.path(), browser.clone());
    let mut sessions = Sessions::open(&config).await.unwrap();
    config.bezbrowser = Some(Arc::new(Limited(browser.clone())));
    for _ in 0..5 { sessions.create(&config, "fixture").await.unwrap(); }
    assert_eq!(browser.3.load(Ordering::SeqCst), 3);
    assert_eq!(sessions.reserved.len(), 1);
}

/// Live 24.12: an account whose store held 100 chats could not create a chat any more, and the caller saw only an
/// unknown outcome. The number of earlier chats never stops a create, and the earlier chats stay readable.
#[tokio::test]
async fn an_account_with_a_hundred_earlier_chats_still_creates_one() {
    let home = tempfile::tempdir().unwrap();
    let config = config(home.path(), Arc::new(Browser::default()));
    let mut sessions = Sessions::open(&config).await.unwrap();
    let first = sessions.drafts.create("first").unwrap();
    for n in 1..100 { sessions.drafts.create(&n.to_string()).unwrap(); }
    sessions.create(&config, "the next one").await.unwrap();
    let listed = sessions.drafts.list().unwrap();
    assert_eq!((listed.len(), listed[0].title.as_str()), (101, "the next one"));
    assert_eq!(sessions.drafts.get(&first.id).unwrap(), first);
}

pub(super) fn config(home: &std::path::Path, browser: Arc<Browser>) -> Config {
    Config {
        provider: Provider::ChatGpt,
        identity: crate::adapters::cdp::CdpTargetIdentity {
            node_id: "node".into(), instance_id: "instance".into(),
            browser_context_id: "fixture".into(), target_id: "bezbrowser-anchor".into(),
        },
        endpoint: "https://chatgpt.com".into(), scope: "a".repeat(64), origin_port: None,
        extension: None, browser_id: Some("fixture".into()), bezbrowser_namespace: Some("fixture".into()),
        bezbrowser_legacy_namespace: None, bezbrowser: Some(browser.clone()),
        home: home.into(), cwd: home.into(),
    }
}

#[test]
fn cleanup_retries_only_within_the_same_attempt() {
    for (attempt, cleared, expected) in [(0,false,true),(0,true,false),(1,false,false)] {
        assert_eq!(super::retry_cleanup(attempt, cleared), expected);
    }
}

#[tokio::test]
async fn initializing_for_a_read_never_creates_tabs() {
    let home = tempfile::tempdir().unwrap();
    let browser = Arc::new(Browser::default());
    let config = config(home.path(), browser.clone());
    let _ = Sessions::open_read_only(&config).await;
    assert_eq!(browser.0.load(Ordering::SeqCst), 0, "initialization created a tab");
}

#[tokio::test]
async fn unknown_recovery_binds_only_the_receipted_input_even_with_identical_prompts() {
    struct Recovery(Arc<Browser>, AtomicUsize);
    impl BrowserMcp for Recovery {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            let expr = args["params"]["expression"].as_str().unwrap_or("");
            let mut envelope = json!({"origin":"https://chatgpt.com","scope":"a".repeat(64),
                "path":format!("/c/{REMOTE}"),"href":format!("https://chatgpt.com/c/{REMOTE}")});
            envelope["value"] = if expr.starts_with("/* herder.chatgpt.rendered") {
                json!({"snapshot":"{}","now":10})
            } else if expr.starts_with("/* herder.chatgpt.receipt") {
                assert!(expr.contains("\"ticket\":\"mine\""));
                self.1.fetch_add(1, Ordering::SeqCst);
                json!({"id":REMOTE,"messageId":"mine-input"})
            } else if expr.starts_with("/* herder.chatgpt.read") {
                json!({"id":REMOTE,"messages":[{"id":"mine-input","role":"user","text":"same"},
                    {"id":"other-input","role":"user","text":"same"}]})
            } else if expr.contains("location.pathname") { Value::Null }
            else { return self.0.call(tool, args); };
            Ok(json!({"result":{"value":envelope}}))
        }
    }
    let home = tempfile::tempdir().unwrap();
    let browser = Arc::new(Recovery(Arc::new(Browser::default()), AtomicUsize::new(0)));
    let mut config = config(home.path(), browser.0.clone());
    config.bezbrowser = Some(browser.clone());
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    sessions.drafts.arm_chatgpt(&draft.id, "input", "same", "mine", sessions.anchor.target(), vec![]).unwrap();
    sessions.drafts.uncertain_chatgpt(&draft.id, REMOTE).unwrap();
    let id = config.provider.public_draft(&draft);
    let rows = sessions.chatgpt_receipt_messages(&config, &id, "input").await.unwrap();
    assert_eq!(rows[0]["id"], "mine-input");
    assert_eq!(sessions.drafts.get(&draft.id).unwrap().first_message.as_deref(), Some("mine-input"));
    assert_eq!(browser.1.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn repeated_unknown_get_never_creates_tabs() {
    let home = tempfile::tempdir().unwrap();
    let browser = Arc::new(Browser::default());
    let config = config(home.path(), browser.clone());
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    sessions.drafts.bind(&draft.id, REMOTE, "input", "bezbrowser-tab-404").unwrap();
    let id = config.provider.public_draft(&draft);
    let before = browser.0.load(Ordering::SeqCst);
    for _ in 0..100 { sessions.get(&config, &id).await.unwrap(); }
    assert_eq!(browser.0.load(Ordering::SeqCst), before, "reads created tabs");
}

#[tokio::test]
async fn cold_create_and_first_send_use_one_tab_and_list_preserves_local_drafts() {
    let home = tempfile::tempdir().unwrap();
    let browser = Arc::new(Browser::default());
    let config = config(home.path(), browser.clone());
    let mut sessions = Sessions::open(&config).await.unwrap();
    sessions.create(&config, "fixture").await.unwrap();
    let draft = sessions.drafts.list().unwrap().pop().unwrap();
    assert!(sessions.anchor_slot.matches(&draft.id));
    assert_eq!(browser.0.load(Ordering::SeqCst), 1);
    assert_eq!(sessions.list(&config, 10).await.unwrap().as_array().unwrap().len(), 1);
    let _ = sessions.send(&config, &config.provider.public_draft(&draft), "input", "hello", &[], None, None).await;
    assert_eq!(browser.0.load(Ordering::SeqCst), 1);
    sessions.create(&config, "second").await.unwrap();
    assert_eq!(browser.0.load(Ordering::SeqCst), 2);
    assert_eq!(sessions.reserved.len(), 1);
}

#[tokio::test]
async fn confirmed_anchor_send_keeps_the_same_target_without_cleanup_tabs() {
    let home = tempfile::tempdir().unwrap();
    let browser = Arc::new(Browser::default());
    let config = config(home.path(), browser.clone());
    let mut sessions = Sessions::open(&config).await.unwrap();
    sessions.create(&config, "fixture").await.unwrap();
    let draft = sessions.drafts.list().unwrap().pop().unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    sessions.finish_anchor(&config, &draft.id, poll_deadline(), "hello", true,
        Ok((REMOTE.into(), "message".into()))).await.unwrap();
    assert_eq!(observed::get(&config, REMOTE).unwrap().activity, BrowserActivity::Busy);
    assert_eq!(sessions.drafts.get(&draft.id).unwrap().target_id.as_deref(), Some("bezbrowser-tab-1"));
    assert_eq!(sessions.saved_target(&config, REMOTE).unwrap().as_deref(), Some("bezbrowser-tab-1"));
    assert!(!sessions.anchor_slot.matches(&draft.id));
    assert_eq!(browser.0.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn restart_recovers_only_the_reserved_blank_without_creating() {
    let home = tempfile::tempdir().unwrap();
    let browser = Arc::new(Browser::default());
    let config = config(home.path(), browser.clone());
    let mut sessions = Sessions::open(&config).await.unwrap();
    sessions.create(&config, "fixture").await.unwrap();
    let draft = sessions.drafts.list().unwrap().pop().unwrap();
    sessions.close().await;
    browser.1.store(true, Ordering::SeqCst);
    assert!(matches!(Sessions::for_request(&config, &draft.id, true).await, Err(RpcError::Identity)));
    browser.1.store(false, Ordering::SeqCst);
    let mut resumed = Sessions::for_request(&config, &draft.id, true).await.unwrap();
    assert!(resumed.anchor_slot.matches(&draft.id));
    assert_eq!(resumed.anchor.target(), "bezbrowser-tab-1");
    let _ = resumed.send(&config, &draft.id, "input", "fixture", &[], None, None).await;
    assert_eq!(browser.2.load(Ordering::SeqCst), 1);
    resumed.close().await;
    assert!(Sessions::for_request(&config, &draft.id, true).await.is_err(), "dirty form must not be reclaimed even if its marker survived");
    assert_eq!(browser.0.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn send_without_a_reserved_tab_never_creates() {
    let home = tempfile::tempdir().unwrap();
    let browser = Arc::new(Browser::default());
    let config = config(home.path(), browser.clone());
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    let id = config.provider.public_draft(&draft);
    let _ = sessions.send(&config, &id, "input", "hello", &[], None, None).await;
    assert_eq!(browser.0.load(Ordering::SeqCst), 1, "only the explicit anchor setup creates");
}

mod no_tab;
mod receipt_hold;
mod recent_tabs;

mod read_labels;
mod foreign_tabs;
mod blank_tabs;
mod router_read;
