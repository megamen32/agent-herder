use super::*;
use crate::application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError};
use std::sync::{Arc, atomic::{AtomicBool, AtomicUsize, Ordering}};

const REMOTE: &str = "c0010000-0000-4000-8000-000000000001";

#[derive(Default)]
struct Browser(AtomicUsize, std::sync::atomic::AtomicBool, AtomicUsize, AtomicUsize);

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
                let tabs: Vec<_> = (1..=8).filter(|id| *id != 7 || self.0.3.load(Ordering::SeqCst)==0)
                    .map(|id| json!({"tabId":id,"leased":id==7 && self.2.load(Ordering::SeqCst),"windowId":1,"url":format!("https://chatgpt.com/c/c0010000-0000-4000-8000-00000000000{id}")})).collect();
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
        let remote=format!("c0010000-0000-4000-8000-00000000000{id}");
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

fn config(home: &std::path::Path, browser: Arc<Browser>) -> Config {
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

/// A bound chat whose tab is gone: the profile lists no tab, a new tab shows the chat once it is
/// navigated there. Tab 1 is the anchor (a home page that says nothing about the chat).
struct NoTab {
    created: AtomicUsize,
    navigated: std::sync::Mutex<std::collections::HashSet<u64>>,
    clicks: AtomicUsize,
    anchor_key: String,
    /// How many readiness probes of a new tab say "still loading" (the home page has no composer yet).
    loading_probes: AtomicUsize,
    probes: AtomicUsize,
    /// The profile also has a tab showing the chat; its first prompt is this text.
    chat_tab_says: std::sync::Mutex<Option<String>>,
    /// The chat's page failed to load its own data: the baseline misses until the page is reloaded.
    needs_reload: std::sync::atomic::AtomicBool,
    keep_broken: std::sync::atomic::AtomicBool,
    reloads: AtomicUsize,
}

impl BrowserMcp for NoTab {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        let tab = args["tabId"].as_u64().unwrap_or(0);
        let on_chat = self.navigated.lock().unwrap().contains(&tab) || tab == 777;
        Ok(match tool {
            // The one tab the profile has: a blank home page (the anchor).
            "browser_tabs" if args["action"] == "list" => json!({"browserId":args["browserId"],"routeLabelsVersion":1,"leases":[],
                "tabs":std::iter::once(json!({"tabId":1,"windowId":7,"routeKey":self.anchor_key,"url":"https://chatgpt.com/"}))
                    .chain(self.chat_tab_says.lock().unwrap().as_ref().map(|_| json!({"tabId":777,"windowId":7,"url":format!("https://chatgpt.com/c/{REMOTE}")}))).collect::<Vec<_>>()}),
            "browser_tabs" if args["action"] == "create" => {
                let tab = self.created.fetch_add(1, Ordering::SeqCst) as u64 + 100;
                json!({"tab":{"tabId":tab},"lease":{"leaseId":format!("lease-{tab}")}})
            }
            "browser_tabs" => json!({"closed":true}),
            // The tab the chat was bound to was closed.
            "browser_tab_claim" if tab == 404 => return Err(ParentSinkError { code: "browser_chat_tool_error", message: "TAB_NOT_FOUND".into(), retry_at: None, retry_after_ms: None }),
            "browser_tab_claim" => json!({"lease":{"leaseId":"lease-claim"}}),
            "browser_cdp" if args["method"] == "Runtime.evaluate" => {
                let expr = args["params"]["expression"].as_str().unwrap();
                if expr.contains("__herderCdpInsertTextTicket") && !expr.starts_with("/* herder.chatgpt.") {
                    return Ok(json!({"result":{"value":true}}));
                }
                let path = if on_chat { format!("/c/{REMOTE}") } else { "/".to_owned() };
                let mut value = json!({"origin":"https://chatgpt.com","scope":"a".repeat(64),
                    "href":format!("https://chatgpt.com{path}"),"path":path});
                if expr.contains("location.reload") {
                    self.reloads.fetch_add(1, Ordering::SeqCst);
                    self.needs_reload.store(self.keep_broken.load(Ordering::SeqCst), Ordering::SeqCst);
                    return Ok(json!({"result":{"value":true}}));
                }
                if expr.contains("herder.chatgpt.baseline") && self.needs_reload.load(Ordering::SeqCst) {
                    return Ok(json!({"result":{"value":{"origin":"https://chatgpt.com","scope":"a".repeat(64),"error":"cache_miss"}}}));
                }
                if expr.contains("herder.first-prompt") {
                    let said = self.chat_tab_says.lock().unwrap().clone();
                    return Ok(json!({"result":{"value": said.map(|text| json!({"id":"msg-first","text":text}).to_string())}}));
                }
                if expr.contains("herder.open-ready") {
                    let seen = self.probes.fetch_add(1, Ordering::SeqCst);
                    let ready = seen >= self.loading_probes.load(Ordering::SeqCst);
                    return Ok(json!({"result":{"value":json!({"path": if ready { "/" } else { "/chat" }, "editor": ready}).to_string()}}));
                }
                value["value"] = if expr.contains("herder.chatgpt.opened") { json!(on_chat) }
                    else if expr.contains("herder.chatgpt.open") {
                        // The page refuses to leave a home that has no composer yet.
                        if self.probes.load(Ordering::SeqCst) < self.loading_probes.load(Ordering::SeqCst) + 1 && self.loading_probes.load(Ordering::SeqCst) > 0 {
                            return Ok(json!({"result":{"value":{"origin":"https://chatgpt.com","scope":"a".repeat(64),"error":"preflight"}}}));
                        }
                        self.navigated.lock().unwrap().insert(tab); json!(true)
                    }
                    else if expr.contains("herder.chatgpt.activity") {
                        json!({"id":REMOTE,"activity": if on_chat { "idle" } else { "unknown" }})
                    }
                    else if expr.contains("herder.chatgpt.baseline") { json!([]) }
                    else if expr.contains("herder.chatgpt.click") { self.clicks.fetch_add(1, Ordering::SeqCst); json!(true) }
                    else if expr.contains("herder.chatgpt.receipt") { json!({"id":REMOTE,"messageId":"receipt"}) }
                    else if expr == "location.href" { json!(format!("https://chatgpt.com{path}")) }
                    else { json!(true) };
                json!({"result":{"value":value}})
            }
            "browser_cdp" => json!({"result":{"value":true}}),
            _ => Value::Null,
        })
    }
}

fn no_tab_config(home: &std::path::Path, name: &str) -> (Config, Arc<NoTab>) {
    let mut config = config(home, Arc::new(Browser::default()));
    config.browser_id = Some(name.into());
    let route = DraftStore::target_binding("chatgpt", &config.scope, "fixture", "node", "instance", "anchor");
    let browser = Arc::new(NoTab { created: AtomicUsize::new(0), navigated: Default::default(), clicks: AtomicUsize::new(0), anchor_key: format!("chatgpt:{route}"), loading_probes: AtomicUsize::new(0), probes: AtomicUsize::new(0), chat_tab_says: Default::default(), needs_reload: Default::default(), keep_broken: Default::default(), reloads: AtomicUsize::new(0) });
    config.bezbrowser = Some(browser.clone());
    (config, browser)
}

fn bound_draft(config: &Config) -> String {
    let store = Sessions::store(config);
    let draft = store.create("fixture").unwrap();
    store.begin(&draft.id).unwrap();
    store.bind(&draft.id, REMOTE, "input", "bezbrowser-tab-404").unwrap();
    config.provider.public_draft(&draft)
}

#[tokio::test]
async fn a_bound_chat_without_a_tab_is_reported_unknown_but_openable_and_a_read_opens_nothing() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-activity");
    let id = bound_draft(&config);
    let mut sessions = Sessions::for_request(&config, &id, false).await.unwrap();
    let row = sessions.get(&config, &id).await.unwrap();
    assert_eq!(row["status"], "unknown", "{row}");
    assert_eq!(row["meta"]["noOpenTab"], true, "the delivery side must be told the chat is only closed: {row}");
    assert_eq!(browser.created.load(Ordering::SeqCst), 0, "a status read never opens a tab");
    sessions.close().await;
}

#[tokio::test]
async fn a_message_to_a_bound_chat_without_a_tab_opens_the_chat_in_a_new_tab_and_sends() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-send");
    let id = bound_draft(&config);
    let mut sessions = Sessions::for_request(&config, &id, true).await.unwrap();
    let receipt = sessions.send(&config, &id, "followup", "hello", &[], None, None).await;
    assert_eq!(receipt.unwrap(), "receipt");
    assert_eq!(browser.clicks.load(Ordering::SeqCst), 1);
    sessions.close().await;
}

/// The runner keeps one `Sessions` for its whole life: a send to a chat nobody has open arrives at it
/// after an earlier request has already set it up (the other tests build one for the request).
#[tokio::test]
async fn a_running_runner_sends_to_a_bound_chat_without_a_tab_too() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-running");
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    sessions.drafts.bind(&draft.id, REMOTE, "input", "bezbrowser-tab-404").unwrap();
    let id = config.provider.public_draft(&draft);
    let receipt = sessions.send(&config, &id, "followup", "hello", &[], None, None).await;
    assert_eq!(receipt.unwrap(), "receipt");
    assert_eq!(browser.clicks.load(Ordering::SeqCst), 1);
    assert_eq!(browser.created.load(Ordering::SeqCst), 1, "one tab for the chat");
    sessions.close().await;
}

#[tokio::test]
async fn a_new_tab_that_has_not_loaded_its_composer_yet_is_waited_for_before_the_chat_is_opened() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-loading");
    browser.loading_probes.store(3, Ordering::SeqCst);
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    sessions.drafts.bind(&draft.id, REMOTE, "input", "bezbrowser-tab-404").unwrap();
    let id = config.provider.public_draft(&draft);
    let receipt = sessions.send(&config, &id, "followup", "hello", &[], None, None).await;
    assert_eq!(receipt.unwrap(), "receipt");
    assert_eq!(browser.clicks.load(Ordering::SeqCst), 1);
    assert!(browser.probes.load(Ordering::SeqCst) >= 4, "the tab was probed until its composer was there");
    sessions.close().await;
}

#[tokio::test]
async fn an_uncertain_first_send_is_bound_to_the_open_tab_whose_first_prompt_is_its_text() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-bind");
    *browser.chat_tab_says.lock().unwrap() = Some("hello  there".into());
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    sessions.drafts.arm_chatgpt(&draft.id, "input", "hello there", "ticket", "bezbrowser-tab-1", vec![]).unwrap();
    sessions.drafts.uncertain(&draft.id).unwrap();
    assert!(sessions.retry_binding(&config, &draft.id).await, "bound by what the open tab says");
    let bound = sessions.drafts.get(&draft.id).unwrap();
    assert_eq!(bound.remote_id.as_deref(), Some(REMOTE));
    sessions.close().await;
}

#[tokio::test]
async fn a_tab_that_opens_with_other_text_binds_nothing() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-bind-other");
    *browser.chat_tab_says.lock().unwrap() = Some("something else".into());
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    sessions.drafts.arm_chatgpt(&draft.id, "input", "hello there", "ticket", "bezbrowser-tab-1", vec![]).unwrap();
    sessions.drafts.uncertain(&draft.id).unwrap();
    assert!(!sessions.retry_binding(&config, &draft.id).await);
    assert!(sessions.drafts.get(&draft.id).unwrap().remote_id.is_none());
    sessions.close().await;
}

#[tokio::test]
async fn a_draft_is_described_from_the_store_alone_while_the_runner_is_busy_with_a_write() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-local");
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    sessions.drafts.arm_chatgpt(&draft.id, "input", "hello", "ticket", "bezbrowser-tab-1", vec![]).unwrap();
    sessions.drafts.uncertain(&draft.id).unwrap();
    let id = config.provider.public_draft(&draft);
    let created = browser.created.load(Ordering::SeqCst);
    let row = Sessions::local_row(&config, &id).unwrap();
    assert_eq!(row["status"], "unknown", "{row}");
    assert_eq!(row["id"], id.as_str());
    assert_eq!(browser.created.load(Ordering::SeqCst), created, "no tab is touched");
    assert!(matches!(Sessions::local_row(&config, REMOTE), Err(RpcError::Unavailable)), "a remote chat needs its tab");
    sessions.close().await;
}

#[tokio::test]
async fn the_activity_of_a_chat_is_read_from_an_open_tab_that_shows_it() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-shown");
    *browser.chat_tab_says.lock().unwrap() = Some("hello".into());
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    sessions.drafts.bind(&draft.id, REMOTE, "input", "bezbrowser-tab-404").unwrap();
    let id = config.provider.public_draft(&draft);
    let created = browser.created.load(Ordering::SeqCst);
    let row = sessions.get(&config, &id).await.unwrap();
    assert_eq!(row["status"], "idle", "a tab shows the chat, so its page is asked: {row}");
    assert_ne!(row["meta"]["noOpenTab"], true);
    assert_eq!(browser.created.load(Ordering::SeqCst), created, "a status read opens nothing");
    sessions.close().await;
}

/// The long receipt read of an uncertain first send (the caller repeats it for as long as the draft is
/// unbound) must not keep the chat from being bound by what an open tab shows.
#[tokio::test]
async fn the_receipt_read_of_an_uncertain_send_binds_it_by_the_open_tab_instead_of_waiting() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-receipt");
    *browser.chat_tab_says.lock().unwrap() = Some("hello there".into());
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    sessions.drafts.arm_chatgpt(&draft.id, "input", "hello there", "ticket", "bezbrowser-tab-1", vec![]).unwrap();
    sessions.drafts.uncertain(&draft.id).unwrap();
    let id = config.provider.public_draft(&draft);
    let started = std::time::Instant::now();
    let rows = sessions.chatgpt_receipt_messages(&config, &id, "input").await.unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(5), "it did not wait out the confirmation");
    assert_eq!(rows[0]["inputId"], "input", "{rows}");
    assert_eq!(sessions.drafts.get(&draft.id).unwrap().remote_id.as_deref(), Some(REMOTE));
    sessions.close().await;
}

/// The page of an open chat tab failed to load its own data (its query is in error), so a send finds no
/// state to compare with. Our own request is not an option; the page loads the chat itself when reloaded.
#[tokio::test]
async fn a_send_into_a_tab_whose_page_has_no_data_reloads_the_page_once_and_goes_on() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-reload");
    *browser.chat_tab_says.lock().unwrap() = Some("hello".into());
    browser.needs_reload.store(true, Ordering::SeqCst);
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    sessions.drafts.bind(&draft.id, REMOTE, "input", "bezbrowser-tab-777").unwrap();
    let id = config.provider.public_draft(&draft);
    let receipt = sessions.send(&config, &id, "followup", "hello again", &[], None, None).await;
    assert_eq!(receipt.unwrap(), "receipt");
    assert_eq!(browser.reloads.load(Ordering::SeqCst), 1, "reloaded once");
    assert_eq!(browser.clicks.load(Ordering::SeqCst), 1);
    sessions.close().await;
}

#[tokio::test]
async fn a_page_that_stays_without_data_refuses_the_send_after_one_reload_and_sends_nothing() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-reload-stuck");
    *browser.chat_tab_says.lock().unwrap() = Some("hello".into());
    browser.needs_reload.store(true, Ordering::SeqCst);
    // The reload does not cure it in this fixture: the flag is set again by every baseline.
    browser.keep_broken.store(true, Ordering::SeqCst);
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    sessions.drafts.bind(&draft.id, REMOTE, "input", "bezbrowser-tab-777").unwrap();
    let id = config.provider.public_draft(&draft);
    let receipt = sessions.send(&config, &id, "followup", "hello again", &[], None, None).await;
    assert!(receipt.is_err(), "a page without data is refused, not guessed");
    assert_eq!(browser.clicks.load(Ordering::SeqCst), 0);
    sessions.close().await;
}
