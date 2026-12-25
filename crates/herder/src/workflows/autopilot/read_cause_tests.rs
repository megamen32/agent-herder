//! A failed read of a chat names its cause. Live 25.12.2026: reads of a working chat failed at 16:56, 18:48 and 18:57
//! with the bare word "Transport", the run stopped after 30 minutes without progress, and nothing said why.
use super::{discovery::{CallFailure, Discovery, discover, kept_failure, read_cause, without_quoted}, pace::Pace};
use crate::adapters::cdp::CdpTargetIdentity;
use crate::application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError};
use serde_json::{Value, json};
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

/// A browser with one ChatGPT tab. `claim` is its answer to the claim of the tab, `page` to every call into the page;
/// with `loses_lease` the first evaluation is refused for a lost lease, and every call of a tool in `refused` is refused.
struct OneTab {
    claim: Result<Value, &'static str>,
    page: Value,
    loses_lease: AtomicBool,
    refused: &'static [&'static str],
}

fn refusal(message: &str) -> ParentSinkError {
    ParentSinkError { message: message.into(), ..ParentSinkError::unknown("browser_chat_tool_error") }
}

impl BrowserMcp for OneTab {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        match tool {
            _ if self.refused.contains(&tool) => Err(refusal("BUSY")),
            "browser_tabs" => Ok(json!({"tabs": [{"tabId": 1, "url": "https://chatgpt.com/c/abc"}]})),
            "browser_tab_claim" => self.claim.clone().map_err(refusal),
            "browser_cdp" if args["method"] == "Runtime.evaluate" && self.loses_lease.swap(false, Ordering::SeqCst) => Err(refusal("LEASE_LOST")),
            "browser_cdp" => Ok(self.page.clone()),
            _ => Ok(json!({})),
        }
    }
}

async fn swept(browser: OneTab) -> Discovery {
    swept_in("bt-1", browser).await
}

async fn swept_in(context: &str, browser: OneTab) -> Discovery {
    let identity = CdpTargetIdentity { node_id: "n".into(), instance_id: "i".into(), browser_context_id: context.into(), target_id: "bezbrowser".into() };
    discover(Arc::new(browser), identity, "acct", &Pace::default(), &|| 0, &[]).await.unwrap()
}

#[tokio::test]
async fn a_read_the_browser_refused_names_the_call_and_the_refusal() {
    let found = swept(OneTab { claim: Err("TAB_NOT_FOUND"), page: Value::Null, loses_lease: false.into(), refused: &[] }).await;
    assert_eq!(found.details.get("abc").map(String::as_str), Some("browser_tab_claim: browser_chat_tool_error: TAB_NOT_FOUND"), "{:?}", found.chats);
}

#[tokio::test]
async fn a_read_whose_page_answered_wrong_names_what_was_wrong() {
    let claim = Ok(json!({"tabId": 1, "leaseId": "lease", "sessionId": "session"}));
    // The address and the account are right, the conversation is another one.
    let page = json!({"result": {"value": {"origin": "https://chatgpt.com", "path": "/c/abc", "href": "https://chatgpt.com/c/abc", "scope": "acct", "id": "other"}}});
    let found = swept(OneTab { claim, page, loses_lease: false.into(), refused: &[] }).await;
    assert_eq!(found.details.get("abc").map(String::as_str), Some("InvalidResponse"), "{:?}", found.chats);
}

#[tokio::test]
async fn a_refusal_the_read_recovered_from_is_not_its_cause() {
    let claim = Ok(json!({"tabId": 1, "leaseId": "lease", "sessionId": "session"}));
    let page = json!({"result": {"value": {"origin": "https://chatgpt.com", "path": "/c/abc", "href": "https://chatgpt.com/c/abc", "scope": "acct", "id": "other"}}});
    let found = swept(OneTab { claim, page, loses_lease: true.into(), refused: &[] }).await;
    assert_eq!(found.details.get("abc").map(String::as_str), Some("InvalidResponse"), "{:?}", found.chats);
}

#[tokio::test]
async fn a_read_whose_page_threw_names_the_first_line_of_the_error() {
    let claim = Ok(json!({"tabId": 1, "leaseId": "lease", "sessionId": "session"}));
    let page = json!({"exceptionDetails": {"text": "Uncaught", "exception": {"description": "Error: page data is not ready\n    at read (<anonymous>:12:7)"}}});
    let found = swept(OneTab { claim, page, loses_lease: false.into(), refused: &[] }).await;
    assert_eq!(found.details.get("abc").map(String::as_str), Some("browser_cdp: the page threw: Error: page data is not ready"), "{:?}", found.chats);
}

#[tokio::test]
async fn a_refusal_while_the_tab_was_prepared_is_not_the_cause_of_the_read() {
    let claim = Ok(json!({"tabId": 1, "leaseId": "lease", "sessionId": "session"}));
    let page = json!({"result": {"value": {"origin": "https://chatgpt.com", "path": "/c/abc", "href": "https://chatgpt.com/c/abc", "scope": "acct", "id": "other"}}});
    // The scripts of a browser are listed once a quarter of an hour: this test has a browser of its own.
    let found = swept_in("bt-scripts", OneTab { claim, page, loses_lease: false.into(), refused: &["browser_script_list"] }).await;
    assert_eq!(found.details.get("abc").map(String::as_str), Some("InvalidResponse"), "{:?}", found.chats);
}

#[tokio::test]
async fn a_refused_release_of_the_tab_does_not_hide_the_cause() {
    let claim = Ok(json!({"tabId": 1, "leaseId": "lease", "sessionId": "session"}));
    let page = json!({"exceptionDetails": {"text": "Uncaught", "exception": {"description": "Error: page data is not ready"}}});
    let found = swept(OneTab { claim, page, loses_lease: false.into(), refused: &["browser_tab_release"] }).await;
    assert_eq!(found.details.get("abc").map(String::as_str), Some("browser_cdp: the page threw: Error: page data is not ready"), "{:?}", found.chats);
}

/// A failed `JSON.parse` quotes the data of the page, which may be the text of a chat.
#[tokio::test]
async fn an_error_of_the_page_is_named_without_the_data_it_quotes() {
    let claim = Ok(json!({"tabId": 1, "leaseId": "lease", "sessionId": "session"}));
    let page = json!({"exceptionDetails": {"text": "Uncaught", "exception": {"description": "SyntaxError: Unexpected token 'M', \"My secret \"... is not valid JSON"}}});
    let found = swept(OneTab { claim, page, loses_lease: false.into(), refused: &[] }).await;
    assert_eq!(found.details.get("abc").map(String::as_str), Some("browser_cdp: the page threw: SyntaxError: Unexpected token 'M', \"…\"... is not valid JSON"), "{:?}", found.chats);
}

#[test]
fn quoted_text_is_left_out() {
    let cases = [
        ("", ""),
        ("no quotes", "no quotes"),
        ("a \"b\" c \"d\" e", "a \"…\" c \"…\" e"),
        ("the quote \"never ends", "the quote \"…"),
    ];
    for (text, expected) in cases {
        assert_eq!(without_quoted(text), expected, "{text}");
    }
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
        ("a refused release", lost(), "browser_tab_release", Some("BUSY"), lost()),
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

#[derive(Default)]
struct OnePace(std::sync::Mutex<Pace>);

impl super::cron_state::PaceStore for OnePace {
    fn load(&self, _: &str) -> std::io::Result<Pace> {
        Ok(self.0.lock().unwrap().clone())
    }
    fn save(&self, _: &str, pace: &Pace) -> std::io::Result<()> {
        *self.0.lock().unwrap() = pace.clone();
        Ok(())
    }
}

/// Live 25.12.2026 23:27: the tabs of two old chats, just opened by another reader, had not loaded their conversations
/// yet. The browser answered every call, and still the account was paused for two minutes, the chat of the open run with it.
#[tokio::test]
async fn a_page_without_its_conversation_does_not_pause_the_account() {
    let claim = || Ok(json!({"tabId": 1, "leaseId": "lease", "sessionId": "session"}));
    let page = json!({"result": {"value": {"origin": "https://chatgpt.com", "path": "/c/abc", "href": "https://chatgpt.com/c/abc", "scope": "acct", "error": "cache_miss"}}});
    for (name, claim, page, paused) in [
        ("the page has no conversation yet", claim(), page, false),
        ("the browser refused the tab", Err("TAB_NOT_FOUND"), Value::Null, true),
    ] {
        let identity = CdpTargetIdentity { node_id: "n".into(), instance_id: "i".into(), browser_context_id: "bt-1".into(), target_id: "bezbrowser".into() };
        let browser = Arc::new(OneTab { claim, page, loses_lease: false.into(), refused: &[] });
        let store = OnePace::default();
        let outcome = super::cron::tick(true, &store, || 0, &tokio::sync::Mutex::new(()), browser, identity, "pro100", "acct", &["abc".into()]).await.unwrap();
        let super::cron::Outcome::Swept(sweep) = outcome else { panic!("{name}: the sweep runs") };
        assert_eq!(super::cron::paused_after_sweep(&sweep), paused, "{name}: {:?}", sweep.found);
        assert!(store.0.lock().unwrap().last_failed_ms.contains_key("abc"), "{name}: the chat itself waits its interval");
    }
}

#[test]
fn a_page_without_its_conversation_does_not_keep_an_old_pause_alive() {
    use super::{backoff::Backoff, cron::error_reading, pace::{Reading, after_sweep}};
    use crate::adapters::chatgpt::passive::PassiveError;
    let state = Pace { backoff: Backoff { failures: 5, until_ms: 1 }, ..Pace::default() };
    let no_data = error_reading(&PassiveError::NoData);
    assert_eq!(after_sweep(&state, 10, &[Reading::Read, no_data]), Backoff::default(), "another chat was read: the account is well");
    assert_eq!(after_sweep(&state, 10, &[no_data]), state.backoff, "alone it neither lengthens nor clears the schedule");
}

/// `OneTab`, and how often its page was asked to try to open the chat again.
struct AskedAgain(OneTab, std::sync::atomic::AtomicUsize);

impl BrowserMcp for AskedAgain {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        let script = args["params"]["expression"].as_str().unwrap_or_default();
        if script.contains("herder.open-again look") {
            return Ok(json!({"result": {"value": {"path": "/c/abc", "pending": true, "messages": false, "buttons": [1]}}}));
        }
        if script.contains("herder.open-again press") {
            self.1.fetch_add(1, Ordering::SeqCst);
            return Ok(json!({"result": {"value": true}}));
        }
        self.0.call(tool, args)
    }
}

/// Live 25.12.2026: the tab of a working chat showed "We couldn't open this chat" for 23 minutes; every sweep failed to read
/// it and nothing asked the page to try again, so a run stops after 30 minutes "without progress".
#[tokio::test]
async fn a_page_that_could_not_open_its_chat_is_asked_to_try_again_once_not_at_every_sweep() {
    let claim = Ok(json!({"tabId": 1, "leaseId": "lease", "sessionId": "session"}));
    let page = json!({"result": {"value": {"origin": "https://chatgpt.com", "path": "/c/abc", "href": "https://chatgpt.com/c/abc", "scope": "acct-again", "error": "cache_miss"}}});
    let browser = Arc::new(AskedAgain(OneTab { claim, page, loses_lease: false.into(), refused: &[] }, Default::default()));
    for _ in 0..2 {
        let identity = CdpTargetIdentity { node_id: "n".into(), instance_id: "i".into(), browser_context_id: "bt-again".into(), target_id: "bezbrowser".into() };
        let found = discover(browser.clone(), identity, "acct-again", &Pace::default(), &|| 0, &[]).await.unwrap();
        assert!(found.details.contains_key("abc"), "{:?}", found.chats);
    }
    assert_eq!(browser.1.load(Ordering::SeqCst), 1);
}
