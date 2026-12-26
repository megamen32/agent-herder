#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::completion::ParentSinkError;
    use serde_json::Value;
    use std::sync::Mutex;

    struct Missing(Mutex<Vec<String>>);
    impl BrowserMcp for Missing {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            self.0
                .lock()
                .unwrap()
                .push(format!("{tool}:{}", args["action"]));
            Ok(json!({"tabs":[]}))
        }
    }
    struct Disappearing(Mutex<Vec<String>>);
    impl BrowserMcp for Disappearing {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            self.0
                .lock()
                .unwrap()
                .push(format!("{tool}:{}", args["action"]));
            if tool == "browser_tabs" {
                Ok(json!({"tabs":[{"id":1,"url":"https://chatgpt.com/c/abc"}]}))
            } else {
                Err(ParentSinkError::unknown("gone"))
            }
        }
    }
    #[tokio::test]
    async fn repeated_observation_never_creates_or_navigates() {
        let transport = Arc::new(Missing(Mutex::new(Vec::new())));
        let identity = CdpTargetIdentity {
            node_id: "node".into(),
            instance_id: "instance".into(),
            browser_context_id: "profile".into(),
            target_id: "unused".into(),
        };
        for _ in 0..3 {
            assert!(
                observe(
                    transport.clone(),
                    identity.clone(),
                    "profile",
                    "abc",
                    "account"
                )
                .await
                .unwrap()
                .is_none()
            );
        }
        assert_eq!(
            *transport.0.lock().unwrap(),
            vec!["browser_tabs:\"list\""; 3]
        );
        let gone = Arc::new(Disappearing(Mutex::new(Vec::new())));
        assert!(
            observe(gone.clone(), identity, "profile", "abc", "account")
                .await
                .is_err()
        );
        assert_eq!(
            *gone.0.lock().unwrap(),
            vec!["browser_tabs:\"list\"", "browser_tab_claim:null"]
        );
    }

    fn tab(id: &str, profile: &str, url: &str) -> Target {
        Target {
            id: id.into(),
            profile: profile.into(),
            url: url.into(),
            account: "account".into(),
        }
    }

    #[test]
    fn selects_only_one_exact_target_and_pinned_account() {
        let expected = Request {
            profile: "p",
            conversation: "abc",
            account: "account",
        };
        let good = tab("1", "p", "https://chatgpt.com/c/abc");
        assert_eq!(select_target(&[], &expected), Ok(None));
        assert_eq!(
            select_target(&[tab("1", "other", &good.url)], &expected),
            Ok(None)
        );
        for url in [
            "https://evil.example/c/abc",
            "https://chatgpt.com/c/abc/extra",
            "https://chatgpt.com/c/abcd",
        ] {
            assert_eq!(select_target(&[tab("1", "p", url)], &expected), Ok(None));
        }
        assert_eq!(
            select_target(&[good.clone()], &expected),
            Ok(Some("1".into()))
        );
        assert_eq!(
            select_target(&[tab("bezbrowser-tab-9", "p", &good.url), tab("bezbrowser-tab-12", "p", &good.url)], &expected),
            Ok(Some("bezbrowser-tab-12".into()))
        );
        assert_eq!(
            select_target(
                &[
                    tab("1", "p", "https://chatgpt.com/c/abc"),
                    tab("2", "p", "https://chatgpt.com/c/abc?x=1")
                ],
                &expected
            ),
            Ok(Some("1".into()))
        );
        let mut changed = tab("1", "p", "https://chatgpt.com/c/abc");
        changed.account = "other".into();
        assert_eq!(
            select_target(&[changed], &expected),
            Err(SelectError::AccountChanged)
        );
    }
    #[test]
    fn account_pin_is_lowercase_for_reading_after_selection() {
        for pin in ["ABCDEF", "abcdef"] {
            let request = Request {
                profile: "p",
                conversation: "abc",
                account: pin,
            };
            let mut target = tab("1", "p", "https://chatgpt.com/c/abc");
            target.account = pin.into();
            assert_eq!(select_target(&[target], &request), Ok(Some("1".into())));
            assert_eq!(read_account_pin(pin), "abcdef");
        }
    }
    #[test]
    fn read_errors_are_classified() {
        assert_eq!(
            classify_read_error(&ChatGptReadError::WrongOrigin),
            PassiveError::AccountChanged
        );
        assert_eq!(
            classify_read_error(&ChatGptReadError::AccountMismatch),
            PassiveError::AccountChanged
        );
        assert_eq!(
            classify_read_error(&ChatGptReadError::InvalidResponse),
            PassiveError::NoData
        );
        assert_eq!(
            classify_read_error(&ChatGptReadError::ProviderStatus(500)),
            PassiveError::Transport
        );
        assert_eq!(
            classify_read_error(&ChatGptReadError::ProviderStatus(429)),
            PassiveError::RateLimited(None)
        );
        assert_eq!(
            classify_read_error(&ChatGptReadError::RateLimited(240_000)),
            PassiveError::RateLimited(Some(240_000))
        );
    }
    #[test]
    fn autopilot_passive_bridge_error_keeps_only_a_named_retry_as_a_cooldown() {
        use crate::application::completion::ParentSinkError;
        let cases = [
            (ParentSinkError { code: "browser_chat_tool_error", retry_at: None, retry_after_ms: Some(240_000), message: "owner_read_cooling_down".into() }, PassiveError::RateLimited(Some(240_000))),
            (ParentSinkError { code: "browser_chat_tool_error", retry_at: None, retry_after_ms: None, message: "owner_read_cooling_down".into() }, PassiveError::Transport),
            (ParentSinkError::unknown("browser_chat_unreachable"), PassiveError::Transport),
        ];
        for (error, expected) in cases {
            assert_eq!(bridge_error(&error), expected, "{error:?}");
        }
    }
}
// Read-only discovery of an existing ChatGPT page. No creation or navigation.
use super::{ChatGptReadError, ChatGptReader};
use crate::adapters::browser::page::{BEZBROWSER_OWNER, PageConnection};
use crate::adapters::cdp::{CdpError, CdpTargetIdentity};
use crate::application::browser_chat_parent::BrowserMcp;
use crate::application::completion::ParentSinkError;
use lease::{Borrowing, borrow_for};
use serde_json::json;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct Target {
    pub id: String,
    pub profile: String,
    pub url: String,
    pub account: String,
}
pub struct Request<'a> {
    pub profile: &'a str,
    pub conversation: &'a str,
    pub account: &'a str,
}
#[derive(Debug, PartialEq, Eq)]
pub enum SelectError {
    AccountChanged,
}

pub fn select_target(
    targets: &[Target],
    request: &Request<'_>,
) -> Result<Option<String>, SelectError> {
    let path = super::dots::path(request.conversation);
    let mut matched = targets.iter().filter(|target| {
        target.profile == request.profile
            && reqwest::Url::parse(&target.url).is_ok_and(|url| {
                url.origin().ascii_serialization() == "https://chatgpt.com" && url.path() == path
            })
    });
    let Some(first) = matched.next() else {
        return Ok(None);
    };
    // The same chat in two tabs (a writer next to a tab already on it, live pro100 20.12): both show
    // this account's chat, so read the newest instead of refusing (fail open).
    let number = |t: &Target| t.id.trim_start_matches("bezbrowser-tab-").parse::<u64>().unwrap_or(0);
    let target = matched.filter(|o| o.url == first.url).fold(first, |best, o| if number(o) > number(best) { o } else { best });
    if target.account != request.account {
        return Err(SelectError::AccountChanged);
    }
    Ok(Some(target.id.clone()))
}

#[derive(Debug, PartialEq, Eq)]
pub enum PassiveError {
    Transport,
    /// The browser and the page answered, but the page does not hold the conversation (its data are not loaded yet).
    /// It says something of this one tab, not of the account.
    NoData,
    Duplicate,
    AccountChanged,
    /// Refused for a cooldown; `Some` when the refusal names how long it lasts, in ms.
    RateLimited(Option<u64>),
}
fn classify_read_error(error: &ChatGptReadError) -> PassiveError {
    match error {
        ChatGptReadError::AccountMismatch | ChatGptReadError::WrongOrigin => {
            PassiveError::AccountChanged
        }
        ChatGptReadError::RateLimited(retry_after_ms) => PassiveError::RateLimited(Some(*retry_after_ms)),
        ChatGptReadError::ProviderStatus(429) => PassiveError::RateLimited(None),
        ChatGptReadError::Cdp(error) => cdp_passive_error(error),
        ChatGptReadError::InvalidResponse => PassiveError::NoData,
        _ => PassiveError::Transport,
    }
}

/// Pure: the passive kind of a page-level CDP failure. A profile cooldown the owner named keeps its
/// retry; every other page failure is a transport failure.
pub(super) fn cdp_passive_error(error: &CdpError) -> PassiveError {
    match error {
        CdpError::RateLimited { retry_after_ms } => PassiveError::RateLimited(Some(*retry_after_ms)),
        _ => PassiveError::Transport,
    }
}
pub struct PassiveReader {
    reader: ChatGptReader,
    conversation: String,
}
#[derive(Clone, Debug)]
pub struct ConversationSnapshot {
    pub messages: Vec<super::NormalizedMessage>,
    pub omitted: Option<bool>,
    pub contiguous_tail_start: Option<String>,
}
pub(super) const OBSERVE_BYTES: usize = 2 * 1024 * 1024;
pub(super) fn cache_policy(op: &str, display: bool, denied: bool) -> serde_json::Value {
    match op {
        "read" | "list" | "activity" => json!({
            "maxAge": 30_000, "reuse": 15_000, "observeBytes": OBSERVE_BYTES,
            "localOnly": op == "activity" || (display && op == "read"),
            "mounted": display && op == "read",
            "sidebar": denied && op == "list",
        }),
        // A DOM-only read: the page's account pin replaces the session request.
        "handoff" | "model" => json!({"maxAge": 30_000, "reuse": 15_000}),
        _ => serde_json::Value::Null,
    }
}

pub(super) fn watchdog_cache_policy() -> serde_json::Value {
    json!({"maxAge": 30_000, "reuse": 15_000, "observeBytes": OBSERVE_BYTES,
        "localOnly": true, "mounted": true, "sidebar": false})
}

#[test]
fn only_display_uses_mounted_data_with_or_without_cooldown() {
    for (op, display, denied, mounted, sidebar) in [
        ("read", true, true, true, false),
        ("read", true, false, true, false),
        ("read", false, true, false, false),
        ("activity", true, true, false, false),
        ("list", false, true, false, true),
    ] {
        let policy = cache_policy(op, display, denied);
        assert_eq!(policy["localOnly"], op == "activity" || (op == "read" && display));
        assert_eq!(policy["mounted"], mounted);
        assert_eq!(policy["sidebar"], sidebar);
    }
    for op in ["click", "recovery", "receipt", "baseline"] {
        assert!(cache_policy(op, true, true).is_null());
    }
}

#[test]
fn watchdog_cache_policy_never_permits_network() {
    let policy = watchdog_cache_policy();
    assert_eq!(policy["localOnly"], true);
    assert_eq!(policy["mounted"], true);
    assert_eq!(policy["sidebar"], false);
}

impl ChatGptReader {
    pub async fn read_conversation(
        &mut self,
        id: &str,
    ) -> Result<Vec<super::NormalizedMessage>, ChatGptReadError> {
        Ok(self.snapshot(id, true).await?.messages)
    }

    pub(crate) async fn verify_account_pin(&mut self) -> Result<(), ChatGptReadError> {
        self.verify_account_pin_mode(false).await
    }

    async fn verify_account_pin_mode(&mut self, local_only: bool) -> Result<(), ChatGptReadError> {
        let gated = self.cdp.is_bezbrowser();
        let gate = if gated && !local_only {
            super::throttle::admission(&self.cdp.identity().browser_context_id)
                .await
                .flatten()
        } else {
            None
        };
        let cache_only = local_only || (gated && gate.is_none());
        let result = self
            .cdp
            .site(
                "account",
                json!({"cacheOnly":cache_only,"usePage":true}),
                || format!("({})({cache_only},true)", include_str!("account.js")),
            )
            .await
            .map_err(ChatGptReadError::Cdp)?;
        if result["status"] == 429
            && let Some(file) = gate
        {
            super::throttle::block(file, result["retryAfter"].as_str(), "account")
                .map_err(|_| ChatGptReadError::InvalidResponse)?;
            return Err(ChatGptReadError::ProviderStatus(429));
        }
        super::check_chatgpt_scope(&result, &self.account_scope)
    }

    pub async fn read_conversation_snapshot(&mut self, id: &str) -> Result<ConversationSnapshot, ChatGptReadError> {
        self.snapshot(id, false).await
    }
    pub(super) async fn snapshot(
        &mut self,
        id: &str,
        display_only: bool,
    ) -> Result<ConversationSnapshot, ChatGptReadError> {
        self.snapshot_mode(id, display_only, false).await.map(|(snapshot, _)| snapshot)
    }
    pub(crate) async fn snapshot_mode(
        &mut self,
        id: &str,
        display_only: bool,
        cache_only: bool,
    ) -> Result<(ConversationSnapshot, Option<(String,String)>), ChatGptReadError> {
        self.snapshot_page(id, display_only, cache_only).await.map(|(snapshot, live, _)| (snapshot, live))
    }
    /// `snapshot_mode`, and the prompt of a turn the page draws but its data lack (see `old_copy`).
    pub(super) async fn snapshot_page(
        &mut self,
        id: &str,
        display_only: bool,
        cache_only: bool,
    ) -> Result<(ConversationSnapshot, Option<(String,String)>, Option<String>), ChatGptReadError> {
        if super::dots::is_session(id) || super::dot_tasks::placed(id).is_some() {
            return if cache_only { Err(ChatGptReadError::InvalidResponse) } else { Ok((self.dot_snapshot(id).await?, None, None)) };
        }
        super::native::check_id(id)?;
        let mut value = self
            .native(
                "read",
                json!({"id": id, "displayOnly":display_only,"watchdogCacheOnly":cache_only}),
            )
            .await?;
        if value["id"].as_str() != Some(id) {
            return Err(ChatGptReadError::Normalize(
                super::NormalizeError::ConversationMismatch,
            ));
        }
        let omitted = value["omitted"].as_bool();
        let mut contiguous_tail_start = value["contiguous_tail_start"].as_str().map(str::to_owned);
        let mut messages: Vec<super::NormalizedMessage> = serde_json::from_value(value["messages"].take())
            .map_err(|_| ChatGptReadError::InvalidResponse)?;
        // The cache of a tab that streamed the turn lacks the end of its answer; the stream the page's script copied has it.
        // Also for the display read: `read_conversation` (the messages of a session) asks for it, and had no overlay before.
        let mut missing = None;
        if !cache_only {
            let page = super::answer_events::page_prompts(&serde_json::from_value::<Vec<super::answer_events::PageNode>>(value["page_nodes"].take()).unwrap_or_default());
            let mut turns = super::answer_events::with_page_prompts(self.confirmed_turns(id).await, &page);
            super::merged_answer::keep_stream_ids(&mut messages, &mut turns, &value["merged"], &mut contiguous_tail_start);
            super::answer_events::overlay_turns(&mut messages, &turns);
            missing = super::old_copy::missing_turn(&messages, &page);
            super::merged_answer::still_writing(&mut messages, value["page_busy"] == true);
        }
        let live = mounted::turn(&value["watchdog_nodes"]);
        if cache_only && live.is_none() {
            return Err(ChatGptReadError::InvalidResponse);
        }
        Ok((ConversationSnapshot {
            messages,
            omitted,
            contiguous_tail_start,
        }, live, missing))
    }
}
pub fn snapshot_complete(
    omitted: Option<bool>,
    tail: Option<&str>,
    cursor: Option<&str>,
    messages: &[super::NormalizedMessage],
) -> bool {
    let Some(cursor) = cursor else { return false };
    if cursor.is_empty() {
        return omitted == Some(false);
    }
    let Some(index) = messages.iter().position(|message| message.id == cursor) else {
        return false;
    };
    match omitted {
        Some(false) => true,
        Some(true) => tail
            .and_then(|id| messages.iter().position(|message| message.id == id))
            .is_some_and(|start| start <= index),
        None => false,
    }
}
mod lease;
mod mounted;
#[cfg(test)]
mod cooldown_tests;
impl PassiveReader {
    pub(crate) fn reader_mut(&mut self) -> &mut ChatGptReader { &mut self.reader }
    pub(crate) fn into_reader(self) -> ChatGptReader {
        self.reader
    }
    pub async fn read_cached_activity(&mut self) -> Result<crate::adapters::browser::BrowserActivity, PassiveError> {
        self.reader.session_activity(&self.conversation).await.map_err(|error| classify_read_error(&error))
    }
    pub async fn read_cached_conversation(&mut self) -> Result<(String, String), PassiveError> {
        self.reader
            .snapshot_mode(&self.conversation, false, true)
            .await
            .and_then(|(_, live)| live.ok_or(ChatGptReadError::InvalidResponse))
            .map_err(|error| classify_read_error(&error))
    }
    pub(crate) async fn cached_preview(&mut self) -> Result<Option<String>, PassiveError> {
        let rows = match self.reader.read_conversation(&self.conversation).await {
            Ok(rows) => rows,
            Err(ChatGptReadError::InvalidResponse) => return Ok(None),
            Err(error) => return Err(classify_read_error(&error)),
        };
        Ok(rows.into_iter().last().filter(|row| row.role == super::Role::Assistant).map(|row| row.text))
    }
    pub async fn read_conversation(&mut self) -> Result<ConversationSnapshot, PassiveError> {
        self.read_conversation_or_cause().await.map_err(|(error, _)| error)
    }
    /// The read, and for a failed one the name of what failed; the names hold no chat text.
    pub async fn read_conversation_or_cause(&mut self) -> Result<ConversationSnapshot, (PassiveError, String)> {
        self.reader.current_snapshot(&self.conversation).await.map_err(|error| (classify_read_error(&error), format!("{error:?}")))
    }
    pub async fn close(self) {
        self.reader.close().await;
    }
}
/// Pure: the passive kind of a bridge error. A cooldown the bridge named keeps its retry; anything
/// else is a transport failure.
pub fn bridge_error(error: &ParentSinkError) -> PassiveError {
    error.retry_after_ms.map_or(PassiveError::Transport, |retry_after_ms| PassiveError::RateLimited(Some(retry_after_ms)))
}
fn read_account_pin(account: &str) -> String {
    account.to_ascii_lowercase()
}

/// A single observation; the caller schedules retries when no tab exists.
pub async fn observe(
    mcp: Arc<dyn BrowserMcp + Send + Sync>,
    identity: CdpTargetIdentity,
    browser_id: &str,
    conversation: &str,
    account: &str,
) -> Result<Option<PassiveReader>, PassiveError> {
    observe_mode(mcp, identity, browser_id, conversation, account, false).await
}

pub async fn observe_cached(
    mcp: Arc<dyn BrowserMcp + Send + Sync>,
    identity: CdpTargetIdentity,
    browser_id: &str,
    conversation: &str,
    account: &str,
) -> Result<Option<PassiveReader>, PassiveError> {
    observe_mode(mcp, identity, browser_id, conversation, account, true).await
}

async fn observe_mode(
    mcp: Arc<dyn BrowserMcp + Send + Sync>,
    identity: CdpTargetIdentity,
    browser_id: &str,
    conversation: &str,
    account: &str,
    cache_only: bool,
) -> Result<Option<PassiveReader>, PassiveError> {
    let browser = browser_id.to_owned();
    let transport = mcp.clone();
    let listing = tokio::task::spawn_blocking(move || {
        transport.call(
            "browser_tabs",
            json!({"action":"list", "browserId":browser}),
        )
    })
    .await
    .map_err(|_| PassiveError::Transport)?
    .map_err(|error| bridge_error(&error))?;
    let tabs = listing
        .as_array()
        .or_else(|| listing["tabs"].as_array())
        .or_else(|| listing["items"].as_array())
        .ok_or(PassiveError::Transport)?;
    let targets: Vec<_> = tabs
        .iter()
        .filter_map(|tab| {
            let id = tab["tabId"].as_u64().or_else(|| tab["id"].as_u64())?;
            Some(Target {
                id: format!("bezbrowser-tab-{id}"),
                profile: browser_id.into(),
                url: tab["url"].as_str()?.into(),
                account: account.into(),
            })
        })
        .collect();
    let request = Request {
        profile: browser_id,
        conversation,
        account,
    };
    let target = select_target(&targets, &request).map_err(|_| PassiveError::Duplicate)?;
    let Some(target) = target else {
        return Ok(None);
    };
    // The session writer holds the tab under the same owner: borrow its lease instead of a refused claim.
    let borrowed = target
        .strip_prefix("bezbrowser-tab-")
        .and_then(|tab| tab.parse::<u64>().ok())
        .and_then(|tab| borrow_for(&listing, tab, BEZBROWSER_OWNER));
    let mcp: Arc<dyn BrowserMcp + Send + Sync> = match borrowed {
        Some(borrowed) => Arc::new(Borrowing { inner: mcp, borrowed }),
        None => mcp,
    };
    let connection = PageConnection::claim_bezbrowser(
        mcp,
        browser_id.into(),
        identity,
        Some(&target),
        "https://chatgpt.com",
        None,
        None,
    )
    .await
    .map_err(|error| cdp_passive_error(&error))?;
    let mut reader = ChatGptReader::from_connection(connection, &read_account_pin(account), false);
    let href = match reader.connection_mut().href().await {
        Ok(href) => href,
        Err(error) => {
            reader.close().await;
            return Err(cdp_passive_error(&error));
        }
    };
    let current = Target {
        id: target,
        profile: browser_id.into(),
        url: href.as_str().unwrap_or_default().into(),
        account: account.into(),
    };
    if select_target(&[current], &request).ok().flatten().is_none() {
        reader.close().await;
        return Ok(None);
    }
    if let Err(error) = reader.verify_account_pin_mode(cache_only).await {
        reader.close().await;
        return Err(classify_read_error(&error));
    }
    Ok(Some(PassiveReader {
        reader,
        conversation: conversation.into(),
    }))
}
