mod accepted;
mod archive; pub(in crate::adapters::browser) mod site_archive;
mod anchor; mod binding;
mod first_send;
pub(in crate::adapters::browser) mod lease_wait;
mod text_binding;
mod bounded_read;
pub(in crate::adapters::browser) mod read_gap; pub(in crate::adapters::browser) mod tasks;
mod read_step;
mod anchor_pause;
pub(super) mod reread;
mod observed;
mod foreign_draft;
pub(crate) use foreign_draft::Producer;
pub(super) mod completed;
mod normalize;
mod reservation; pub(in crate::adapters::browser) mod handoff;
#[cfg(test)]
mod tab_regression;
#[cfg(test)]
mod dot_tab_regression;
mod activity;
mod lifecycle;
pub(super) use lifecycle::CloseProgress;
mod messages;
mod dot_export;
pub(super) use dot_export::dot_room_id;
mod send;
mod tool_pages;
mod text_blank;
mod text_runs;
#[cfg(test)]
mod branch_tests;
#[cfg(test)]
mod tests;
use super::{
    BrowserActivity, BrowserAttachment, BrowserSubmitError, Config, Provider, RecoveryInput,
    drafts::{ChatGptAttempt, Draft, DraftState, DraftStore},
    port::Page,
    protocol::RpcError,
    valid_route,
};
use crate::{
    adapters::chatgpt::{
        answer_ready::{HintAction, HintPhase, hint_lifecycle, hint_transport_allowed},
        answer_ready_edge::OwnedHint,
    },
    application::browser_chat_parent::Lease,
};
use serde_json::{Value, json};
use std::collections::HashSet;
use tokio::time::{Duration, Instant, sleep, timeout_at};
// Leave time for target cleanup and for the reply to cross the owner RPC boundary.
const CLEANUP_BUDGET: Duration = Duration::from_secs(10);
// Reserve time to close the sender and persist a cleared home draft.
const DRAFT_CLEANUP_BUDGET: Duration = Duration::from_secs(20);
const DRAFT_CLOSE_RESERVE: Duration = Duration::from_secs(1);
const REPLY_MARGIN: Duration = Duration::from_secs(2);
/// How long one recovery read may look for the receipt of an unconfirmed send. The profile has one runner, so every other
/// chat waits for it; the caller asks again for as long as the send is unconfirmed, and the page keeps what it shows.
const RECEIPT_READ_BUDGET: Duration = Duration::from_secs(8);
fn receipt_read_deadline(now: Instant) -> Instant {
    now + RECEIPT_READ_BUDGET
}
fn poll_deadline() -> Instant {
    Instant::now() + super::BROWSER_RPC_TIMEOUT - CLEANUP_BUDGET - REPLY_MARGIN
}
enum SessionId<'a> {
    Remote(&'a str),
    Draft(String),
}
impl Provider {
    fn parse_id(self, id: &str) -> Result<SessionId<'_>, RpcError> {
        let native = if let Some((harness, native)) = id.split_once("::") {
            if harness != self.name() {
                return Err(RpcError::Identity);
            }
            native
        } else {
            id
        };
        if let Some(suffix) = native
            .strip_prefix("draft%3A")
            .or_else(|| native.strip_prefix("draft:"))
            && valid_route(suffix)
        {
            return Ok(SessionId::Draft(format!("draft:{suffix}")));
        }
        let route = match self {
            Self::ChatGpt | Self::DeepSeek => native,
            Self::Zai => native
                .strip_prefix("route%3A")
                .or_else(|| native.strip_prefix("route:"))
                .unwrap_or(native),
        };
        if valid_route(route) {
            Ok(SessionId::Remote(route))
        } else {
            Err(RpcError::Invalid)
        }
    }
    pub(super) fn public_route(self, remote: &str) -> String {
        match self {
            Self::ChatGpt => format!("chatgpt::{remote}"),
            Self::DeepSeek => format!("deepseek::{remote}"),
            Self::Zai => format!("zai::route%3A{remote}"),
        }
    }
    fn public_draft(self, draft: &Draft) -> String {
        format!("{}::{}", self.name(), draft.id.replacen(':', "%3A", 1))
    }
}

/// A declaration for an exact registered route, not a statement about the whole browser.
fn attachment_delivery(provider: Provider, id: &str, draft: Option<&Draft>, dot_upload: bool) -> Option<Value> {
    if provider != Provider::ChatGpt { return None; }
    use crate::adapters::chatgpt::{dot_tasks, dots};
    let ordinary = |remote: &str| valid_route(remote)
        && !dots::is_session(remote) && !dot_tasks::is_session(remote) && dot_tasks::placed(remote).is_none();
    let room_or_ordinary = |remote: &str| ordinary(remote) || (dot_upload && dots::is_session(remote));
    let allowed = match provider.parse_id(id) {
        Ok(SessionId::Remote(remote)) => room_or_ordinary(remote),
        Ok(SessionId::Draft(key)) => draft.is_some_and(|row| row.id == key && row.state == DraftState::Admitted
            && row.remote_id.as_deref().is_some_and(ordinary)),
        Err(_) => false,
    };
    Some(json!({"imageInput":allowed,"fileInput":allowed,
        "maxFiles":crate::domain::attachment::MAX_ATTACHMENTS,"maxTotalBytes":super::MAX_ATTACHMENT_BYTES}))
}

fn declare_draft_attachment(config: &Config, id: &str, draft: &Draft, row: &mut Value) {
    if let Some(caps) = attachment_delivery(config.provider, id, Some(draft), config.bezbrowser.is_some()) { row["meta"]["attachmentDelivery"] = caps; }
}

/// Only the existing account-scoped draft record may establish an admitted draft binding.
/// No page is opened, navigated or read to answer this capability request.
pub(in crate::adapters::browser) fn attachment_metadata(config: &Config, id: &str) -> Result<Value, RpcError> {
    if config.provider != Provider::ChatGpt { return Err(RpcError::Unsupported); }
    let draft = match config.provider.parse_id(id) {
        Ok(SessionId::Draft(key)) => Sessions::store(config).get(&key).ok(),
        _ => None,
    };
    let caps = attachment_delivery(config.provider, id, draft.as_ref(), config.bezbrowser.is_some()).ok_or(RpcError::Unsupported)?;
    Ok(json!({"id":id,"meta":{"attachmentDelivery":caps}}))
}

fn writer_owns_route(writer_route: Option<&str>, remote: &str) -> bool {
    writer_route == Some(remote)
}

fn waiting_for_work(wait: &Value, remote: Option<&str>) -> bool {
    if wait["readsPaused"] != true {
        // A chat wait without work (a send refused before the press) must not keep a finished chat running.
        return wait["pendingWork"] != false;
    }
    wait["pendingWork"] == true && remote.is_some_and(|chat| wait["chat"] == chat)
}

#[test]
fn only_the_chat_with_work_runs_during_an_account_pause() {
    let mut wait = json!({"readsPaused":true,"chat":"active","pendingWork":true});
    assert!(waiting_for_work(&wait, Some("active")));
    assert!(!waiting_for_work(&wait, Some("finished")));
    assert!(!waiting_for_work(&wait, None));
    wait["pendingWork"] = json!(false);
    assert!(!waiting_for_work(&wait, Some("active")));
    assert!(waiting_for_work(&json!({"reason":"pace"}), Some("active")));
    assert!(waiting_for_work(&json!({"reason":"pace","pendingWork":true}), Some("active")));
    assert!(!waiting_for_work(&json!({"reason":"pace","pendingWork":false}), Some("finished")));
}

fn session(
    config: &Config,
    id: &str,
    title: &str,
    activity: BrowserActivity,
    remote: Option<&str>,
) -> Value {
    let wait = config.session_wait(remote.unwrap_or_default());
    let status = match activity {
        _ if wait.as_ref().is_some_and(|w| w["failed"] == true) => "failed",
        _ if wait.as_ref().is_some_and(|w| waiting_for_work(w, remote)) => "running",
        BrowserActivity::Idle => "idle",
        BrowserActivity::Busy => "running",
        BrowserActivity::Unknown => "unknown",
    };
    let mut meta =
        json!({"pendingRemoteCreation":remote.is_none(),"browserProvider":config.provider.name()});
    if let Some(wait) = wait { meta["wait"] = wait; }
    if let Some(route) = remote {
        meta["sourceRoute"] = json!(format!("{}{}", config.provider.origin(), config.provider.route_path(route)));
    }
    if let Some(caps) = attachment_delivery(config.provider, id, None, config.bezbrowser.is_some()) { meta["attachmentDelivery"] = caps; }
    let title = if config.provider == Provider::ChatGpt && remote.is_some_and(crate::adapters::chatgpt::dots::is_session) { "Dot" } else { title };
    let mut row = json!({"id":id,"harness":config.provider.name(),"title":title,"cwd":config.cwd,
        "hostId":config.identity.node_id,"status":status,"needsPermission":false,
        "meta":meta});
    if status == "failed" { row["failure"] = row["meta"]["wait"]["reason"].clone(); }
    row
}

fn local_activity(draft: &Draft) -> BrowserActivity {
    if matches!(draft.state, DraftState::Pending) {
        BrowserActivity::Idle
    } else {
        BrowserActivity::Unknown
    }
}

use super::protocol::stored_error;

fn native_hint_recheck_status(
    initial: BrowserActivity,
    rechecked: Option<BrowserActivity>,
) -> BrowserActivity {
    rechecked.unwrap_or(initial)
}

#[derive(PartialEq, Eq)]
struct AnswerReadyBinding {
    lease: Lease,
    conversation: String,
    target: String,
}

struct AnswerReadyState {
    binding: AnswerReadyBinding,
    cursor: u64,
    state: Value,
    unavailable: bool,
    active: Option<OwnedHint>,
    // These pages cannot release their lease while an observation is unresolved.
    retired: Vec<Page>,
}

impl AnswerReadyState {
    fn phase(&self) -> HintPhase {
        self.active.as_ref().map_or_else(
            || {
                if self.unavailable {
                    HintPhase::Unavailable
                } else {
                    HintPhase::Empty
                }
            },
            OwnedHint::phase,
        )
    }
}

/// One persistent read connection and at most one active write connection.
/// Retired hint targets remain owned until their cleanup receipt is confirmed.
/// Created conversations retain their native route in the existing draft store.
pub(super) struct Sessions {
    anchor: Page,
    anchor_slot: anchor::Slot,
    writer: Option<(String, Page)>,
    /// Former writers whose model still works with tools.
    at_tools: std::collections::HashMap<String, Page>,
    reserved: std::collections::HashMap<String, Page>,
    drafts: DraftStore,
    foreign_warning: Option<Value>,
    foreign_copy: Option<super::drafts::foreign::ForeignDraft>, model: Option<String>,
    answer_ready: Option<AnswerReadyState>,
    retired_releases: Vec<tokio::task::JoinHandle<Result<(), RpcError>>>,
    retired_release_failed: bool,
    accepted: accepted::Accepted,
    /// Chats whose turn ended with a block: herder answers them (`text_runs`).
    text_runs: std::collections::HashMap<String, text_runs::TextRun>,
}
fn retry_cleanup(attempt: usize, cleared: bool) -> bool {
    attempt == 0 && !cleared
}

/// A Send from a background ChatGPT tab can leave the sent text as the shared
/// home draft in every tab of the profile. Remove it in a short-lived tab of
/// Herder's own; a draft with any other text is left alone. The tab that sent
/// must already be closed, or it writes the stale draft back.
async fn clear_home_draft(config: &Config, text: &str, cleanup: Instant) {
    let Some((clear, close)) = draft_cleanup_deadlines(Instant::now(), cleanup) else {
        return;
    };
    if let Ok(Ok(mut page)) = timeout_at(clear, Page::create(config)).await {
        // Never carry text-only evidence into another send or another document.
        for attempt in 0..2 {
            let Ok(cleared) = timeout_at(clear, page.clear_home_draft(text)).await else { break };
            if !retry_cleanup(attempt, cleared) { break; }
        }
        let _ = timeout_at(close, page.close_created()).await;
    }
}

fn draft_cleanup_deadlines(now: Instant, cleanup: Instant) -> Option<(Instant, Instant)> {
    let clear = cleanup.checked_sub(DRAFT_CLOSE_RESERVE)?;
    (now < clear).then_some((clear, cleanup))
}

fn should_clear_home_draft(provider: Provider, armed: bool) -> bool {
    provider == Provider::ChatGpt && armed
}

fn should_close_unknown_target(provider: Provider) -> bool {
    provider == Provider::ChatGpt
}
