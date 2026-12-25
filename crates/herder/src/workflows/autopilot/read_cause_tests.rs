//! A failed read of a chat names its cause. Live 25.12.2026: reads of a working chat failed at 16:56, 18:48 and 18:57
//! with the bare word "Transport", the run stopped after 30 minutes without progress, and nothing said why.
use super::{discovery::{Discovery, discover}, pace::Pace};
use crate::adapters::cdp::CdpTargetIdentity;
use crate::application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError};
use serde_json::{Value, json};
use std::sync::Arc;

/// A browser with one ChatGPT tab. `claim` is its answer to the claim of the tab, `page` to every call into the page.
struct OneTab {
    claim: Result<Value, &'static str>,
    page: Value,
}

impl BrowserMcp for OneTab {
    fn call(&self, tool: &str, _args: Value) -> Result<Value, ParentSinkError> {
        match tool {
            "browser_tabs" => Ok(json!({"tabs": [{"tabId": 1, "url": "https://chatgpt.com/c/abc"}]})),
            "browser_tab_claim" => self.claim.clone().map_err(|message| ParentSinkError { message: message.into(), ..ParentSinkError::unknown("browser_chat_tool_error") }),
            "browser_cdp" => Ok(self.page.clone()),
            _ => Ok(json!({})),
        }
    }
}

async fn swept(browser: OneTab) -> Discovery {
    let identity = CdpTargetIdentity { node_id: "n".into(), instance_id: "i".into(), browser_context_id: "bt-1".into(), target_id: "bezbrowser".into() };
    discover(Arc::new(browser), identity, "acct", &Pace::default(), &|| 0, &[]).await.unwrap()
}

#[tokio::test]
async fn a_read_the_browser_refused_names_the_call_and_the_refusal() {
    let found = swept(OneTab { claim: Err("TAB_NOT_FOUND"), page: Value::Null }).await;
    assert_eq!(found.details.get("abc").map(String::as_str), Some("browser_tab_claim: browser_chat_tool_error: TAB_NOT_FOUND"), "{:?}", found.chats);
}

#[tokio::test]
async fn a_read_whose_page_answered_wrong_names_what_was_wrong() {
    let claim = Ok(json!({"tabId": 1, "leaseId": "lease", "sessionId": "session"}));
    // The address and the account are right, the conversation is another one.
    let page = json!({"result": {"value": {"origin": "https://chatgpt.com", "path": "/c/abc", "href": "https://chatgpt.com/c/abc", "scope": "acct", "id": "other"}}});
    let found = swept(OneTab { claim, page }).await;
    assert_eq!(found.details.get("abc").map(String::as_str), Some("InvalidResponse"), "{:?}", found.chats);
}

#[tokio::test]
async fn a_read_whose_page_threw_names_the_first_line_of_the_error() {
    let claim = Ok(json!({"tabId": 1, "leaseId": "lease", "sessionId": "session"}));
    let page = json!({"exceptionDetails": {"text": "Uncaught", "exception": {"description": "Error: page data is not ready\n    at read (<anonymous>:12:7)"}}});
    let found = swept(OneTab { claim, page }).await;
    assert_eq!(found.details.get("abc").map(String::as_str), Some("browser_cdp: the page threw: Error: page data is not ready"), "{:?}", found.chats);
}
