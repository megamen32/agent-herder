//! A full profile where every tab was looked at a moment ago: boundary test with a fake browser.
//! Record of chatgpt-pro100-srv, 27.12 19:02:33: 20 of 20 tabs, each taken and released less than two minutes earlier by
//! herder's own reads. The nightly create was refused in 143 ms (`TabAsk`) and no tab was even looked at.
use super::*;
use std::{collections::BTreeSet, sync::Mutex, time::Duration};

/// Tabs whose composer still holds typed text: they stay, whatever their age.
const TYPED: [u64; 3] = [18, 19, 20];
/// The tab that is writing an answer.
const ANSWERING: u64 = 17;

struct Busy {
    open: Mutex<BTreeSet<u64>>,
    closed: Mutex<Vec<u64>>,
    /// Every tab but the typed ones is writing an answer.
    all_answering: bool,
}

fn chat(id: u64) -> String {
    format!("c0010000-0000-4000-8000-{id:012}")
}

impl BrowserMcp for Busy {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        let tab = args["tabId"].as_u64().unwrap_or(0);
        let expr = args["params"]["expression"].as_str().unwrap_or("");
        let href = format!("https://chatgpt.com/c/{}", chat(tab));
        Ok(match tool {
            "browser_tabs" if args["action"] == "list" => {
                let tabs: Vec<_> = self.open.lock().unwrap().iter()
                    .map(|id| json!({"tabId":id,"windowId":1,"url":format!("https://chatgpt.com/c/{}", chat(*id))})).collect();
                json!({"tabs":tabs,"leases":[]})
            }
            "browser_tabs" if args["action"] == "close" => {
                self.open.lock().unwrap().remove(&tab);
                self.closed.lock().unwrap().push(tab);
                json!({"closed":true})
            }
            "browser_tabs" => json!({"tab":{"tabId":100},"lease":{"leaseId":"lease-100"}}),
            "browser_tab_claim" => json!({"lease":{"leaseId":"lease-claim"}}),
            "browser_cdp" if expr.contains("data-chatgpt-selection-message-id") => {
                let typed = if TYPED.contains(&tab) { 120 } else { 0 };
                let answering = tab == ANSWERING || self.all_answering;
                json!({"result":{"value":{"marker":null,"href":href,"role":"assistant","id":"answer",
                    "editors":[typed],"files":0,"stop":[answering],"user":false}}})
            }
            "browser_cdp" => json!({"result":{"value":{"origin":"https://chatgpt.com","scope":"a".repeat(64),
                "path":format!("/c/{}", chat(tab)),"href":href}}}),
            _ => Value::Null,
        })
    }
}

/// The profile of the record under its own browser id (the memory of recent uses belongs to the process).
fn full(home: &std::path::Path, browser_id: &str, all_answering: bool) -> (Config, Arc<Busy>) {
    let ceiling = super::super::super::tab_open::HARD_CEILING as u64;
    let browser = Arc::new(Busy { open: Mutex::new((1..=ceiling).collect()), closed: Mutex::default(), all_answering });
    let mut config = config(home, Arc::new(Browser::default()));
    config.bezbrowser = Some(browser.clone());
    config.browser_id = Some(browser_id.to_owned());
    let memory = super::super::super::tab_open::memory(&config).unwrap();
    for id in 1..=ceiling {
        memory.remember_tab(&format!("readtab:{id}"), id).unwrap();
        // Tab 17 was used longest ago, then 5, then the rest; all of them less than two minutes ago.
        let ago = match id { ANSWERING => 118, 5 => 110, _ => 30 + id };
        super::super::super::idle_tabs::used_before(browser_id, id, Duration::from_secs(ago));
    }
    (config, browser)
}

#[tokio::test]
async fn a_full_profile_of_tabs_read_a_moment_ago_still_makes_room() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = full(home.path(), "recent-tabs", false);
    let opened = super::super::super::tab_open::open_now(&config, super::super::super::tab_choice::Intent::Fresh, &[]).await;
    assert!(opened.is_ok(), "{:?}", opened.err());
    assert_eq!(*browser.closed.lock().unwrap(), vec![5], "one tab goes: the longest unused that is not answering");
}

#[tokio::test]
async fn tabs_that_answer_or_hold_typed_text_never_make_room() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = full(home.path(), "recent-tabs-answering", true);
    let opened = super::super::super::tab_open::open_now(&config, super::super::super::tab_choice::Intent::Fresh, &[]).await;
    assert_eq!(opened.err(), Some(RpcError::TabAsk));
    assert!(browser.closed.lock().unwrap().is_empty());
}
