//! A synthetic browser retains a read tab and its label independently of runner memory.
use super::*;
use std::sync::Mutex;

#[derive(Default)]
struct ReadBrowser {
    created: AtomicBool,
    label: Mutex<Option<String>>,
    leased: AtomicBool,
    typed: AtomicBool,
    closed: Mutex<Vec<u64>>,
}
impl BrowserMcp for ReadBrowser {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        let href = format!("https://chatgpt.com/c/{REMOTE}");
        Ok(match tool {
            "browser_tabs" if args["action"] == "list" => {
                let mut tabs = vec![json!({"tabId":92,"windowId":7,"url":href})];
                if self.created.load(Ordering::SeqCst) {
                    tabs.push(json!({"tabId":91,"windowId":7,"url":href,"routeKey":self.label.lock().unwrap().clone(),
                        "leased":self.leased.load(Ordering::SeqCst)}));
                }
                json!({"routeLabelsVersion":1,"leases":[],"tabs":tabs})
            }
            "browser_tabs" if args["action"] == "close" => {
                self.closed.lock().unwrap().push(args["tabId"].as_u64().unwrap());
                self.created.store(false, Ordering::SeqCst);
                json!({"closed":true})
            }
            "browser_tabs" if args["action"] == "create" => {
                self.created.store(true, Ordering::SeqCst);
                json!({"tab":{"tabId":91},"lease":{"leaseId":"read-lease"},"sessionId":"session"})
            }
            "browser_tab_claim" => json!({"lease":{"leaseId":"read-claimed"},"sessionId":"session"}),
            "browser_tab_label_set" => {
                assert_eq!(args["tabId"],91);
                *self.label.lock().unwrap() = args["routeKey"].as_str().map(str::to_owned);
                json!({"bound":true})
            }
            "browser_cdp" if args["params"]["expression"].as_str().is_some_and(|s| s.contains("data-chatgpt-selection-message-id")) =>
                json!({"result":{"value":{"href":href,"marker":null,"editors":[if self.typed.load(Ordering::SeqCst) { 5 } else { 0 }],
                    "files":0,"stop":[],"role":"assistant","id":"answer","user":false}}}),
            "browser_cdp" if args["method"] == "Runtime.evaluate" => json!({"result":{"value":{
                "origin":"https://chatgpt.com","scope":"a".repeat(64),"path":format!("/c/{REMOTE}"),"href":href
            }}}),
            "browser_cdp" => json!({}),
            "browser_script_list" => json!({"value":[]}),
            "browser_script_events" => json!({"events":[],"next":0}),
            "browser_script_save" | "browser_script_delete" => json!({"armed":false}),
            "browser_tab_release" => Value::Null,
            _ => panic!("unexpected browser operation {tool}: {args}"),
        })
    }
}

#[tokio::test]
async fn a_read_tab_has_durable_identity_even_without_runner_memory() {
    let home = tempfile::tempdir().unwrap();
    let browser = Arc::new(ReadBrowser::default());
    let mut config = config(home.path(), Arc::new(Browser::default()));
    config.browser_id = Some("read-label-fixture".into());
    config.bezbrowser = Some(browser.clone());
    let page = super::super::completed::open_chat_tab(&config, REMOTE).await.unwrap();
    assert!(browser.created.load(Ordering::SeqCst));
    let label = browser.label.lock().unwrap().clone();
    // The browser survives a killed runner, so its own label must exist before memory can be recovered.
    assert!(label.as_ref().is_some_and(|key| key.starts_with("chatgpt:")), "read tab lacks durable route label: {label:?}");
    // A read label is not a conversation claim, even with the same chat URL.
    use crate::adapters::browser::{tab_open, tab_choice::Intent, tab_capacity, idle_tabs, tab_pins};
    assert!(tab_open::open(&config, Intent::Conversation(REMOTE)).await.is_err());
    page.release().await;

    // Restart: no remembered ids, only the browser listing survives. Apply the existing
    // idle-sweep decisions at the end of their grace period, then the actual page probe.
    let restart = tempfile::tempdir().unwrap();
    config.home = restart.path().into();
    config.identity.instance_id = "instance-quick".into();
    let memory = tab_open::memory(&config).unwrap();
    let slots = |listing: &Value| tab_capacity::slots(listing, &memory.snapshot().unwrap(), &[], "read-label-fixture", 0);
    let pick = |slots: &[tab_capacity::Slot]| idle_tabs::pick(slots, &|_| idle_tabs::IDLE, idle_tabs::IDLE, 2);
    let listing = tab_open::list_tabs(&config).await.unwrap();
    let candidates = slots(&listing);
    assert_eq!(pick(&candidates), vec![91], "never select the unlabeled tab");
    assert!(pick(&tab_pins::pin(candidates.clone(), &std::collections::HashSet::from([REMOTE.to_owned()]))).is_empty());
    browser.leased.store(true, Ordering::SeqCst);
    assert!(pick(&slots(&tab_open::list_tabs(&config).await.unwrap())).is_empty());
    browser.leased.store(false, Ordering::SeqCst);
    let slot = candidates.iter().find(|s| s.id == 91).unwrap();
    browser.typed.store(true, Ordering::SeqCst);
    assert!(!super::super::completed::evict::one(&config, &memory, slot).await.unwrap());
    assert!(browser.closed.lock().unwrap().is_empty());
    browser.typed.store(false, Ordering::SeqCst);
    assert!(super::super::completed::evict::one(&config, &memory, slot).await.unwrap());
    assert_eq!(*browser.closed.lock().unwrap(), vec![91]);
    // The quick lane creates the same read principal, not another route.
    let page = super::super::completed::open_chat_tab(&config, REMOTE).await.unwrap();
    assert_eq!(*browser.label.lock().unwrap(), label);
    page.release().await;
}
