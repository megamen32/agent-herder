use super::*;
use crate::application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError};
use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

const REMOTE: &str = "c0010000-0000-4000-8000-000000000001";

#[derive(Default)]
struct Browser(AtomicUsize);

impl BrowserMcp for Browser {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        Ok(match tool {
            "browser_tabs" if args["action"] == "create" => {
                let tab = self.0.fetch_add(1, Ordering::SeqCst) + 1;
                json!({"tab":{"tabId":tab},"lease":{"leaseId":format!("lease-{tab}")}})
            }
            "browser_tab_claim" => json!({"lease":{"leaseId":"lease-claim"}}),
            "browser_cdp" if args["method"] == "Runtime.evaluate" => {
                let expr = args["params"]["expression"].as_str().unwrap();
                let value = if expr.contains("herder.chatgpt.activity") {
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

fn config(home: &std::path::Path, browser: Arc<Browser>) -> Config {
    Config {
        provider: Provider::ChatGpt,
        identity: crate::adapters::cdp::CdpTargetIdentity {
            node_id: "node".into(), instance_id: "instance".into(),
            browser_context_id: "fixture".into(), target_id: "bezbrowser-anchor".into(),
        },
        endpoint: "https://chatgpt.com".into(), scope: "a".repeat(64), origin_port: None,
        extension: None, browser_id: Some("fixture".into()), bezbrowser_namespace: None,
        bezbrowser_legacy_namespace: None, bezbrowser: Some(browser.clone()),
        home: home.into(), cwd: home.into(),
    }
}

#[tokio::test]
async fn initializing_for_a_read_never_creates_tabs() {
    let home = tempfile::tempdir().unwrap();
    let browser = Arc::new(Browser::default());
    let config = config(home.path(), browser.clone());
    let _ = Sessions::open(&config).await;
    assert_eq!(browser.0.load(Ordering::SeqCst), 0, "initialization created a tab");
}

#[tokio::test]
async fn repeated_unknown_get_never_creates_tabs() {
    let home = tempfile::tempdir().unwrap();
    let browser = Arc::new(Browser::default());
    let config = config(home.path(), browser.clone());
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    sessions.drafts.bind(&draft.id, REMOTE, "input", sessions.anchor.target()).unwrap();
    let id = config.provider.public_draft(&draft);
    let before = browser.0.load(Ordering::SeqCst);
    for _ in 0..100 { sessions.get(&config, &id).await.unwrap(); }
    assert_eq!(browser.0.load(Ordering::SeqCst), before, "reads created tabs");
}

#[tokio::test]
async fn send_can_create_but_stops_at_process_limit() {
    let home = tempfile::tempdir().unwrap();
    let browser = Arc::new(Browser::default());
    let config = config(home.path(), browser.clone());
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    let id = config.provider.public_draft(&draft);
    let _ = sessions.send(&config, &id, "input", "hello", &[], None).await;
    assert_eq!(browser.0.load(Ordering::SeqCst), 2, "send must create a tab");
    sessions.created_tabs = super::super::tab_budget::MAX_CREATED_TABS;
    let draft = sessions.drafts.create("another").unwrap();
    let id = config.provider.public_draft(&draft);
    assert_eq!(sessions.send(&config, &id, "input2", "hello", &[], None).await,
        Err(BrowserSubmitError::TabLimit));
    assert_eq!(browser.0.load(Ordering::SeqCst), 2, "limit must prevent creation");
}
