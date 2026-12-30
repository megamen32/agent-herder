//! Live pro100, 29.12 19:49-19:57 MSK: 20 ChatGPT tabs, 11 of them stale home tabs nobody labelled (some held unsent text,
//! their claims failed), two of herder's own finished chats left at `/c/local-chatgpt:…`, the rest a person's chats.
//! A send to an existing chat with no tab of its own was refused (`browser_tab_capacity`, cause `tab_claim_failed`), so the
//! autopilot could not ask its summarizer. Boundary test: the real send path over a fake bezbrowser.
use super::no_tab::{NoTab, bound_draft, no_tab_config};
use super::*;
use std::sync::Mutex;

/// Stale home tabs without our label: the even ones hold typed text, the odd ones refuse a claim.
const FOREIGN: std::ops::Range<u64> = 200..211;
/// Herder's own finished chats, labelled, at a route no chat id parses from.
const OWN_FINISHED: [u64; 2] = [300, 301];
/// A person's chats: unlabelled, quiet, empty composers.
const PERSON: std::ops::Range<u64> = 400..406;

struct Crowded {
    inner: Arc<NoTab>,
    closed: Mutex<Vec<u64>>,
}

fn extra_tabs() -> impl Iterator<Item = (u64, Value)> {
    let home = FOREIGN.map(|id| (id, json!({"tabId":id,"windowId":7,"url":"https://chatgpt.com/"})));
    let own = OWN_FINISHED.into_iter().map(|id| (id, json!({"tabId":id,"windowId":7,"routeKey":format!("chatgpt:finished-{id}"),
        "url":format!("https://chatgpt.com/c/local-chatgpt:{id}")})));
    let person = PERSON.map(|id| (id, json!({"tabId":id,"windowId":7,"url":format!("https://chatgpt.com/c/c0020000-0000-4000-8000-{id:012}")})));
    home.chain(own).chain(person)
}

fn href(tab: u64) -> String {
    if FOREIGN.contains(&tab) { "https://chatgpt.com/".into() }
    else if OWN_FINISHED.contains(&tab) { format!("https://chatgpt.com/c/local-chatgpt:{tab}") }
    else { format!("https://chatgpt.com/c/c0020000-0000-4000-8000-{tab:012}") }
}

impl BrowserMcp for Crowded {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        let tab = args["tabId"].as_u64().unwrap_or(0);
        let extra = extra_tabs().any(|(id, _)| id == tab);
        match tool {
            "browser_tabs" if args["action"] == "list" => {
                let mut listing = self.inner.call(tool, args)?;
                let closed = self.closed.lock().unwrap().clone();
                let tabs = listing["tabs"].as_array_mut().unwrap();
                tabs.extend(extra_tabs().filter(|(id, _)| !closed.contains(id)).map(|(_, tab)| tab));
                return Ok(listing);
            }
            "browser_tabs" if args["action"] == "close" => {
                assert!(!FOREIGN.contains(&tab) && !PERSON.contains(&tab), "closed tab {tab}, which is not herder's");
                self.closed.lock().unwrap().push(tab);
                return Ok(json!({"closed":true}));
            }
            "browser_tab_claim" if FOREIGN.contains(&tab) && tab % 2 == 1 => {
                return Err(ParentSinkError { code: "browser_chat_tool_error", message: "TAB_LEASED".into(), retry_at: None, retry_after_ms: None });
            }
            "browser_cdp" if extra && args["params"]["expression"].as_str().is_some_and(|e| e.contains("data-chatgpt-selection-message-id")) => {
                let typed = if FOREIGN.contains(&tab) { 40 } else { 0 };
                return Ok(json!({"result":{"value":{"marker":null,"href":href(tab),"role":"assistant","id":"answer",
                    "editors":[typed],"files":0,"stop":[false],"user":false}}}));
            }
            _ => (),
        }
        self.inner.call(tool, args)
    }
}

#[tokio::test]
async fn a_send_to_an_existing_chat_goes_on_when_tabs_of_others_fill_the_profile() {
    let home = tempfile::tempdir().unwrap();
    let (mut config, inner) = no_tab_config(home.path(), "foreign-tabs-send");
    let browser = Arc::new(Crowded { inner: inner.clone(), closed: Mutex::default() });
    config.bezbrowser = Some(browser.clone());
    let listed = browser.call("browser_tabs", json!({"action":"list","browserId":"foreign-tabs-send"})).unwrap();
    assert_eq!(listed["tabs"].as_array().unwrap().len(), super::super::super::tab_open::HARD_CEILING, "the profile is at the ceiling");
    let id = bound_draft(&config);
    let mut sessions = Sessions::for_request(&config, &id, true).await.expect("a send to an existing chat is not refused for tabs of others");
    let receipt = sessions.send(&config, &id, "followup", "hello", &[], None, None).await;
    assert_eq!(receipt.unwrap(), "receipt");
    assert_eq!(inner.clicks.load(Ordering::SeqCst), 1);
    sessions.close().await;
    let closed = browser.closed.lock().unwrap().clone();
    assert!(closed.iter().all(|id| OWN_FINISHED.contains(id)), "only herder's own finished chats may close: {closed:?}");
    assert_eq!(closed.len(), 1, "one own finished chat makes room, the other tabs stay: {closed:?}");
}
