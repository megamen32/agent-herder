//! A failed read of a chat names its cause. Live 25.12.2026: reads of a working chat failed at 16:56, 18:48 and 18:57
//! with the bare word "Transport", the run stopped after 30 minutes without progress, and nothing said why.
use super::{discovery::{CallFailure, Discovery, discover, kept_failure, read_cause}, pace::Pace};
use crate::adapters::cdp::CdpTargetIdentity;
use crate::application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError};
use serde_json::{Value, json};
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

/// A browser with one ChatGPT tab. `claim` is its answer to the claim of the tab, `page` to every call into the page;
/// with `loses_lease` the first evaluation is refused for a lost lease.
struct OneTab {
    claim: Result<Value, &'static str>,
    page: Value,
    loses_lease: AtomicBool,
}

fn refusal(message: &str) -> ParentSinkError {
    ParentSinkError { message: message.into(), ..ParentSinkError::unknown("browser_chat_tool_error") }
}

impl BrowserMcp for OneTab {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        match tool {
            "browser_tabs" => Ok(json!({"tabs": [{"tabId": 1, "url": "https://chatgpt.com/c/abc"}]})),
            "browser_tab_claim" => self.claim.clone().map_err(refusal),
            "browser_cdp" if args["method"] == "Runtime.evaluate" && self.loses_lease.swap(false, Ordering::SeqCst) => Err(refusal("LEASE_LOST")),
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
    let found = swept(OneTab { claim: Err("TAB_NOT_FOUND"), page: Value::Null, loses_lease: false.into() }).await;
    assert_eq!(found.details.get("abc").map(String::as_str), Some("browser_tab_claim: browser_chat_tool_error: TAB_NOT_FOUND"), "{:?}", found.chats);
}

#[tokio::test]
async fn a_read_whose_page_answered_wrong_names_what_was_wrong() {
    let claim = Ok(json!({"tabId": 1, "leaseId": "lease", "sessionId": "session"}));
    // The address and the account are right, the conversation is another one.
    let page = json!({"result": {"value": {"origin": "https://chatgpt.com", "path": "/c/abc", "href": "https://chatgpt.com/c/abc", "scope": "acct", "id": "other"}}});
    let found = swept(OneTab { claim, page, loses_lease: false.into() }).await;
    assert_eq!(found.details.get("abc").map(String::as_str), Some("InvalidResponse"), "{:?}", found.chats);
}

#[tokio::test]
async fn a_refusal_the_read_recovered_from_is_not_its_cause() {
    let claim = Ok(json!({"tabId": 1, "leaseId": "lease", "sessionId": "session"}));
    let page = json!({"result": {"value": {"origin": "https://chatgpt.com", "path": "/c/abc", "href": "https://chatgpt.com/c/abc", "scope": "acct", "id": "other"}}});
    let found = swept(OneTab { claim, page, loses_lease: true.into() }).await;
    assert_eq!(found.details.get("abc").map(String::as_str), Some("InvalidResponse"), "{:?}", found.chats);
}

#[tokio::test]
async fn a_read_whose_page_threw_names_the_first_line_of_the_error() {
    let claim = Ok(json!({"tabId": 1, "leaseId": "lease", "sessionId": "session"}));
    let page = json!({"exceptionDetails": {"text": "Uncaught", "exception": {"description": "Error: page data is not ready\n    at read (<anonymous>:12:7)"}}});
    let found = swept(OneTab { claim, page, loses_lease: false.into() }).await;
    assert_eq!(found.details.get("abc").map(String::as_str), Some("browser_cdp: the page threw: Error: page data is not ready"), "{:?}", found.chats);
}

fn failed(tool: &str, what: &str) -> Option<CallFailure> {
    Some(CallFailure { tool: tool.into(), what: what.into() })
}

#[test]
fn a_failure_is_kept_until_the_same_tool_answers() {
    let lost = || failed("browser_cdp", "LEASE_LOST");
    let cases = [
        ("nothing went wrong", None, "browser_cdp", None, None),
        ("the first failure", None, "browser_cdp", Some("LEASE_LOST"), lost()),
        ("another tool answered", lost(), "browser_tab_claim", None, lost()),
        ("the same tool answered", lost(), "browser_cdp", None, None),
        ("a later failure", lost(), "browser_tab_claim", Some("BUSY"), failed("browser_tab_claim", "BUSY")),
    ];
    for (name, kept, tool, what, expected) in cases {
        assert_eq!(kept_failure(kept, tool, what.map(Into::into)), expected, "{name}");
    }
}

#[test]
fn the_browser_call_is_the_cause_before_the_word_of_the_reader() {
    let cases = [
        (None, None, None),
        (None, Some("InvalidResponse"), Some("InvalidResponse")),
        (failed("browser_cdp", "BUSY"), None, Some("browser_cdp: BUSY")),
        (failed("browser_cdp", "BUSY"), Some("Cdp(Protocol)"), Some("browser_cdp: BUSY")),
    ];
    for (kept, reader, expected) in cases {
        assert_eq!(read_cause(kept, reader.map(Into::into)).as_deref(), expected);
    }
}
