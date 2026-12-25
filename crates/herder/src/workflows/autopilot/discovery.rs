//! Read-only discovery for explicitly supplied browser profiles.
use crate::adapters::cdp::CdpTargetIdentity;
use crate::adapters::chatgpt::passive::{self, ConversationSnapshot, PassiveError};
use crate::application::browser_chat_parent::BrowserMcp;
use crate::application::completion::ParentSinkError;
use super::pace::{self, Pace};
use super::working_reads::{self, After};
use super::read_deadline::{LISTING_DEADLINE, READ_DEADLINE, timed_out_text};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

#[derive(Debug, PartialEq, Eq)]
pub enum Candidate { Read(String), Duplicate(String) }

pub fn candidates(urls: &[String]) -> Vec<Candidate> {
    let mut counts: BTreeMap<String, (std::collections::HashSet<&str>, bool)> = BTreeMap::new();
    for raw in urls {
        let Ok(url) = reqwest::Url::parse(raw) else { continue };
        if url.origin().ascii_serialization() != "https://chatgpt.com" { continue; }
        let Some(id) = url.path().strip_prefix("/c/") else { continue };
        if id.is_empty() || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') { continue; }
        let entry = counts.entry(id.to_owned()).or_default();
        if !entry.0.insert(raw) { entry.1 = true; }
    }
    counts.into_iter().map(|(id, (_, duplicate))| if duplicate { Candidate::Duplicate(id) } else { Candidate::Read(id) }).collect()
}

/// Pure: the bezbrowser request that lists the tabs of one browser.
pub fn listing_request(browser: &str) -> Value {
    json!({"action": "list", "browserId": browser})
}

/// Pure: the tab URLs of a listing answer. The answer is a bare array, or an object with `tabs` or
/// `items`; None when it is none of these.
pub fn tab_urls(listing: &Value) -> Option<Vec<String>> {
    let tabs = listing
        .as_array()
        .or_else(|| listing["tabs"].as_array())
        .or_else(|| listing["items"].as_array())?;
    Some(tabs.iter().filter_map(|tab| tab["url"].as_str().map(str::to_owned)).collect())
}

/// Pure: the detail of a bridge error: its static code, and the message when it adds to the code.
pub fn listing_detail(code: &str, message: &str) -> String {
    if message.is_empty() || message == code { code.to_owned() } else { format!("{code}: {message}") }
}

/// A failed account listing: the passive error kind, and the bridge detail that explains it.
#[derive(Debug)]
pub struct ListingFailure {
    pub error: PassiveError,
    pub detail: String,
}

impl ListingFailure {
    fn transport(detail: &str) -> Self {
        Self { error: PassiveError::Transport, detail: detail.into() }
    }

    /// Pure: a failed listing as the bridge reported it; a cooldown keeps its retry.
    fn from_bridge(error: &ParentSinkError) -> Self {
        Self { error: passive::bridge_error(error), detail: listing_detail(error.code, &error.message) }
    }
}

/// What one account's listing settled: each read or duplicate chat with its result, the chats the
/// listing named, and the chats that were really read (an absent tab is probed, not read; throttled
/// chats are neither).
#[derive(Debug)]
pub struct Discovery {
    pub chats: Vec<(String, Result<Option<ConversationSnapshot>, PassiveError>)>,
    pub listed: Vec<String>,
    pub read: Vec<String>,
    /// The detail of each failed chat read, by chat id: what failed, or that its wait ran out.
    pub details: BTreeMap<String, String>,
    /// Chats the listing named that wait for a later tick: a sweep reads one idle chat, and an absent
    /// tab probed in this sweep is not waiting (its result is in `chats`).
    pub waiting: Vec<String>,
    /// The clock when the first read of this sweep starts; None when no chat was read.
    pub read_started_ms: Option<u64>,
}


/// A browser call that went wrong, and what went wrong in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CallFailure {
    pub(super) tool: String,
    pub(super) what: String,
}

/// Pure: the failure to keep after one more call of `tool`. A new failure replaces the old one; a good answer of the
/// same tool means the read recovered from it (a lost lease is claimed again and its command repeated).
pub(super) fn kept_failure(kept: Option<CallFailure>, tool: &str, what: Option<String>) -> Option<CallFailure> {
    match what {
        // The release of the tab may be refused too; that is not why the read failed.
        Some(_) if tool == "browser_tab_release" => kept,
        Some(what) => Some(CallFailure { tool: tool.into(), what }),
        None => kept.filter(|failure| failure.tool != tool),
    }
}

/// Pure: why a read failed: the browser call it did not recover from, else what the reader found wrong.
pub(super) fn read_cause(kept: Option<CallFailure>, reader: Option<String>) -> Option<String> {
    kept.map(|failure| format!("{}: {}", failure.tool, failure.what)).or(reader)
}

/// Pure: the text with every part in double quotes replaced by an ellipsis; a quote that never ends hides the rest.
pub(super) fn without_quoted(text: &str) -> String {
    let parts: Vec<_> = text.split('"').enumerate().map(|(index, part)| if index % 2 == 1 { "…" } else { part }).collect();
    parts.join("\"")
}

/// Pure: what went wrong in one browser call: a refusal of the bridge, or the first line of an error the page
/// threw, without the data it quotes.
fn call_failure(answer: &Result<Value, ParentSinkError>) -> Option<String> {
    let thrown = |value: &Value| {
        let details = [value, &value["result"]].into_iter().map(|part| &part["exceptionDetails"]).find(|part| !part.is_null())?;
        let text = details["exception"]["description"].as_str().or_else(|| details["text"].as_str()).unwrap_or_default();
        Some(format!("the page threw: {}", without_quoted(text.lines().next().unwrap_or_default())))
    };
    match answer {
        Ok(value) => thrown(value),
        Err(error) => Some(listing_detail(error.code, &error.message)),
    }
}

/// The browser with a note of the last call this read did not recover from, for the reason of a failed one.
struct Noting {
    inner: Arc<dyn BrowserMcp + Send + Sync>,
    failure: Mutex<Option<CallFailure>>,
}

impl Noting {
    fn take(&self) -> Option<CallFailure> {
        self.failure.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

impl BrowserMcp for Noting {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        let answer = self.inner.call(tool, args);
        let mut kept = self.failure.lock().unwrap_or_else(PoisonError::into_inner);
        *kept = kept_failure(kept.take(), tool, call_failure(&answer));
        drop(kept);
        answer
    }
}

/// Edge: one chat read, and for a failed one what failed. The chat's tab is observed, read and closed; a read that is
/// dropped at its deadline leaves the tab to its lease.
async fn read_chat(
    mcp: Arc<dyn BrowserMcp + Send + Sync>, identity: CdpTargetIdentity, browser: &str, id: &str, account: &str,
) -> (Result<Option<ConversationSnapshot>, PassiveError>, Option<String>) {
    let noting = Arc::new(Noting { inner: mcp, failure: Mutex::new(None) });
    let mut reader = match passive::observe(noting.clone(), identity, browser, id, account).await {
        Ok(Some(reader)) => reader,
        Ok(None) => return (Ok(None), None),
        Err(error) => return (Err(error), read_cause(noting.take(), None)),
    };
    // The tab is ready: what was refused on the way to it is not why the read fails.
    drop(noting.take());
    let read = reader.read_conversation_or_cause().await;
    // Read before the close: what is refused while the tab is let go is not why the read failed.
    let failure = noting.take();
    reader.close().await;
    match read {
        Ok(snapshot) => (Ok(Some(snapshot)), None),
        Err((error, cause)) => (Err(error), read_cause(failure, Some(cause))),
    }
}

/// Edge: `future` within `deadline`. A wait that runs out is the detail of a read timeout, which
/// names the stage and the deadline.
pub(super) async fn within<T>(stage: &str, deadline: std::time::Duration, future: impl std::future::Future<Output = T>) -> Result<T, String> {
    tokio::time::timeout(deadline, future).await.map_err(|_| timed_out_text(stage, deadline))
}

/// Edge: lists the tabs of the browser that the account's bezbrowser binding names, then reads each
/// open conversation, but only the one chat `pace::pick_read` allows per tick and those `working_reads` adds. The browser
/// id is the binding's, the same id the ChatGPT adapter lists with; the profile name is not a browser id.
pub async fn discover<C: Fn() -> u64 + Sync>(
    mcp: Arc<dyn BrowserMcp + Send + Sync>, identity: CdpTargetIdentity, account: &str, pace: &Pace, clock: &C,
    active: &[String],
) -> Result<Discovery, ListingFailure> {
    let browser = identity.browser_context_id.clone();
    let transport = mcp.clone();
    let request = listing_request(&browser);
    let joined = within("listing", LISTING_DEADLINE, tokio::task::spawn_blocking(move || transport.call("browser_tabs", request)))
        .await
        .map_err(|detail| ListingFailure::transport(&detail))?;
    let listed = joined.map_err(|_| ListingFailure::transport("listing task did not finish"))?;
    let listing = listed.map_err(|error| ListingFailure::from_bridge(&error))?;
    let urls = tab_urls(&listing).ok_or_else(|| ListingFailure::transport("browser_tabs answer has no tab list"))?;
    let mut discovery = Discovery {
        chats: Vec::new(),
        listed: Vec::new(),
        read: Vec::new(),
        details: BTreeMap::new(),
        waiting: Vec::new(),
        read_started_ms: None,
    };
    let mut reads = Vec::new();
    for candidate in candidates(&urls) {
        match candidate {
            Candidate::Duplicate(id) => {
                discovery.listed.push(id.clone());
                discovery.chats.push((id, Err(PassiveError::Duplicate)));
            }
            Candidate::Read(id) => {
                discovery.listed.push(id.clone());
                reads.push(id);
            }
        }
    }
    // The stalest allowed chat, and after it the chats of open runs and the other stale ones (`working_reads`). An absent tab (no open tab holds the chat) reached
    // no page, so it is probed, not read: it is not stamped and the next allowed chat is tried in the
    // same sweep. A failed read (transport) of one chat is a penalty for that chat only: the next allowed
    // chat is tried in the same sweep too. A rate-limited read ends the sweep; every other chat waits for
    // a later tick. Each decision uses the clock right before its read starts, so a read is stamped with its start.
    let mut probed: Vec<String> = Vec::new();
    loop {
        let read_started_ms = clock();
        let first = discovery.read_started_ms;
        let picked = match first {
            None => pace::pick_read_skipping(&reads, pace, read_started_ms, active, &probed),
            Some(started) => working_reads::next(&reads, pace, read_started_ms, active, &probed, discovery.read.len(), started),
        };
        let Some(id) = picked else { break };
        let result = match within("read", READ_DEADLINE, read_chat(mcp.clone(), identity.clone(), &browser, &id, account)).await {
            Ok((result, cause)) => {
                if let Some(cause) = cause.filter(|_| is_failed_read(&result)) {
                    discovery.details.insert(id.clone(), cause);
                }
                result
            }
            Err(detail) => {
                discovery.details.insert(id.clone(), detail);
                Err(PassiveError::Transport)
            }
        };
        let after = working_reads::after(&result);
        probed.push(id.clone());
        discovery.chats.push((id.clone(), result));
        if after != After::NotRead {
            discovery.read.push(id);
            discovery.read_started_ms = first.or(Some(read_started_ms));
        }
        if after == After::Stop {
            break;
        }
    }
    discovery.waiting = pace::waiting_chats(&reads, &probed);
    Ok(discovery)
}

/// Pure: whether a chat read found no open tab holding the chat. Such a read reached no page and is
/// not a read of the chat: it leaves the chat and the account read times as they were.
pub fn is_absent(result: &Result<Option<ConversationSnapshot>, PassiveError>) -> bool {
    matches!(result, Ok(None))
}

/// Pure: whether a chat read failed on the bridge or the browser (transport), or on a page without the conversation. Such a chat is not read:
/// it takes a penalty stamp, and the sweep goes on with the next allowed chat.
pub fn is_failed_read(result: &Result<Option<ConversationSnapshot>, PassiveError>) -> bool {
    matches!(result, Err(PassiveError::Transport | PassiveError::NoData))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::completion::ParentSinkError;
    #[test]
    fn autopilot_discovery_listing_failure_keeps_a_bridge_cooldown_and_its_retry() {
        let cooling = ParentSinkError { code: "browser_chat_tool_error", retry_at: None, retry_after_ms: Some(240_000), message: "owner_read_cooling_down".into() };
        let failure = ListingFailure::from_bridge(&cooling);
        assert_eq!(failure.error, PassiveError::RateLimited(Some(240_000)));
        assert_eq!(failure.detail, "browser_chat_tool_error: owner_read_cooling_down");
        let plain = ListingFailure::from_bridge(&ParentSinkError::unknown("browser_chat_unreachable"));
        assert_eq!(plain.error, PassiveError::Transport);
        assert_eq!(plain.detail, "browser_chat_unreachable");
    }

    #[test]
    fn autopilot_discovery_only_exact_open_conversations_and_stops_duplicates() {
        let urls = ["https://chatgpt.com/c/a", "https://chatgpt.com/c/a", "https://chatgpt.com/c/b", "https://evil.com/c/c", "https://chatgpt.com/c/x/extra", "https://chatgpt.com/c/b?x=1"].map(str::to_owned);
        assert_eq!(candidates(&urls), vec![Candidate::Duplicate("a".into()), Candidate::Read("b".into())]);
        assert_eq!(candidates(&["https://chatgpt.com/c/a?x=1".into(), "https://chatgpt.com/c/a#y".into()]), vec![Candidate::Read("a".into())]);
        assert_eq!(candidates(&["https://chatgpt.com/c/a?x=1".into(), "https://chatgpt.com/c/a?x=1".into()]), vec![Candidate::Duplicate("a".into())]);
    }

    #[test]
    fn autopilot_discovery_tab_urls_accept_each_listing_shape() {
        let tab = |url: &str| json!({"tabId": 1, "url": url});
        let cases: Vec<(Value, Option<Vec<&str>>)> = vec![
            (json!([tab("https://chatgpt.com/c/a")]), Some(vec!["https://chatgpt.com/c/a"])),
            (json!({"tabs": [tab("https://chatgpt.com/c/b")]}), Some(vec!["https://chatgpt.com/c/b"])),
            (json!({"items": [tab("https://chatgpt.com/c/c")]}), Some(vec!["https://chatgpt.com/c/c"])),
            (json!({"tabs": []}), Some(vec![])),
            (json!([{"tabId": 2}]), Some(vec![])),
            (json!({"error": "no tabs"}), None),
            (json!("text"), None),
        ];
        for (listing, expected) in cases {
            let got = tab_urls(&listing);
            let want = expected.map(|urls| urls.into_iter().map(str::to_owned).collect::<Vec<_>>());
            assert_eq!(got, want, "listing={listing}");
        }
    }

    #[test]
    fn autopilot_discovery_absent_table() {
        let snapshot = ConversationSnapshot { messages: Vec::new(), omitted: None, contiguous_tail_start: None };
        let cases: Vec<(Result<Option<ConversationSnapshot>, PassiveError>, bool)> = vec![
            (Ok(None), true),
            (Ok(Some(snapshot)), false),
            (Err(PassiveError::Transport), false),
            (Err(PassiveError::RateLimited(None)), false),
            (Err(PassiveError::AccountChanged), false),
            (Err(PassiveError::Duplicate), false),
        ];
        for (result, expected) in cases {
            assert_eq!(is_absent(&result), expected, "{result:?}");
        }
    }

    #[test]
    fn autopilot_discovery_failed_read_table() {
        let snapshot = ConversationSnapshot { messages: Vec::new(), omitted: None, contiguous_tail_start: None };
        let cases: Vec<(Result<Option<ConversationSnapshot>, PassiveError>, bool)> = vec![
            (Err(PassiveError::Transport), true),
            (Err(PassiveError::NoData), true),
            (Ok(None), false),
            (Ok(Some(snapshot)), false),
            (Err(PassiveError::RateLimited(None)), false),
            (Err(PassiveError::RateLimited(Some(240_000))), false),
            (Err(PassiveError::AccountChanged), false),
            (Err(PassiveError::Duplicate), false),
        ];
        for (result, expected) in cases {
            assert_eq!(is_failed_read(&result), expected, "{result:?}");
        }
    }

    #[test]
    fn autopilot_discovery_listing_request_names_the_browser() {
        assert_eq!(listing_request("bt-1"), json!({"action": "list", "browserId": "bt-1"}));
    }

    #[test]
    fn autopilot_discovery_listing_detail_keeps_code_and_adds_message_once() {
        let cases = [
            ("browser_chat_tool_error", "", "browser_chat_tool_error"),
            ("browser_chat_tool_error", "browser_chat_tool_error", "browser_chat_tool_error"),
            ("browser_chat_unreachable", "connect refused", "browser_chat_unreachable: connect refused"),
        ];
        for (code, message, expected) in cases {
            assert_eq!(listing_detail(code, message), expected, "code={code} message={message}");
        }
    }

    /// Fake bezbrowser: it knows one browser id, like the real bridge, and answers no other.
    struct KnownBrowser {
        browser: &'static str,
        calls: std::sync::Mutex<Vec<Value>>,
    }

    impl BrowserMcp for KnownBrowser {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            let known = tool == "browser_tabs" && args["browserId"] == self.browser;
            self.calls.lock().unwrap().push(args);
            if known { Ok(json!({"tabs": []})) } else { Err(ParentSinkError::unknown("browser_chat_tool_error")) }
        }
    }

    /// Fake bridge whose listing answers only when the test releases it, so the simulated clock
    /// decides how long the call took. Dropping the release sender also lets the call return.
    struct GatedListing {
        gate: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl BrowserMcp for GatedListing {
        fn call(&self, _tool: &str, _args: Value) -> Result<Value, ParentSinkError> {
            let _ = self.gate.lock().unwrap().recv();
            Ok(json!({"tabs": []}))
        }
    }

    fn gated() -> (std::sync::mpsc::Sender<()>, Arc<GatedListing>) {
        let (release, gate) = std::sync::mpsc::channel();
        (release, Arc::new(GatedListing { gate: std::sync::Mutex::new(gate) }))
    }

    fn bezbrowser_identity() -> CdpTargetIdentity {
        CdpTargetIdentity {
            node_id: "node".into(),
            instance_id: "instance".into(),
            browser_context_id: "bt-1".into(),
            target_id: "bezbrowser".into(),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn autopilot_listing_answering_after_eleven_seconds_is_not_a_failure() {
        let (release, fake) = gated();
        let pace = Pace::default();
        let clock = || 0;
        let run = discover(fake, bezbrowser_identity(), "acct", &pace, &clock, &[]);
        let answer_after_eleven_seconds = async {
            tokio::time::advance(std::time::Duration::from_secs(11)).await;
            release.send(()).unwrap();
        };
        let (found, ()) = tokio::join!(run, answer_after_eleven_seconds);
        assert!(found.is_ok(), "an 11 s listing must not fail: {:?}", found.err());
    }

    #[tokio::test(start_paused = true)]
    async fn autopilot_listing_that_never_answers_fails_with_the_timeout_reason() {
        // The fake never answers until this test ends. The clock is advanced by hand: a blocking
        // call in flight stops the paused clock from moving on its own.
        let (_release, fake) = gated();
        let pace = Pace::default();
        let clock = || 0;
        let bounded = tokio::time::timeout(
            std::time::Duration::from_secs(300),
            discover(fake, bezbrowser_identity(), "acct", &pace, &clock, &[]),
        );
        let overrun = async { tokio::time::advance(std::time::Duration::from_secs(301)).await };
        let (outcome, ()) = tokio::join!(bounded, overrun);
        let failure = outcome.expect("discover must end before the test's own bound").unwrap_err();
        assert!(matches!(failure.error, PassiveError::Transport));
        assert_eq!(failure.detail, "listing timed out after 60 s");
    }

    #[tokio::test(start_paused = true)]
    async fn autopilot_read_wait_answers_eleven_seconds_and_names_the_read_on_overrun() {
        let late = async {
            tokio::time::sleep(std::time::Duration::from_secs(11)).await;
            7u8
        };
        assert_eq!(within("read", crate::workflows::autopilot::read_deadline::READ_DEADLINE, late).await, Ok(7));
        let never = std::future::pending::<u8>();
        assert_eq!(
            within("read", crate::workflows::autopilot::read_deadline::READ_DEADLINE, never).await,
            Err("read timed out after 60 s".to_owned())
        );
    }

    #[tokio::test]
    async fn autopilot_discovery_lists_the_browser_named_by_the_binding_not_the_profile() {
        let fake = Arc::new(KnownBrowser { browser: "bt-1", calls: Default::default() });
        let identity = CdpTargetIdentity {
            node_id: "node".into(),
            instance_id: "instance".into(),
            browser_context_id: "bt-1".into(),
            target_id: "bezbrowser".into(),
        };
        let clock = || 0;
        let found = discover(fake.clone(), identity, "acct", &Pace::default(), &clock, &[]).await;
        assert!(found.is_ok(), "listing must use the binding browser id: {:?}", fake.calls.lock().unwrap());
        assert!(found.unwrap().chats.is_empty());
    }
}
