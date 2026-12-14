mod archive;
mod anchor;
mod normalize;
mod reservation;
#[cfg(test)]
mod tab_regression;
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

    fn public_route(self, remote: &str) -> String {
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

#[cfg(test)]
mod branch_tests {
    use super::*;

    #[test]
    fn chatgpt_recovery_accepts_all_provider_draft_id_forms() {
        let suffix = "11111111-1111-4111-8111-111111111111";
        for id in [
            format!("chatgpt::draft%3A{suffix}"),
            format!("draft:{suffix}"),
            format!("chatgpt::draft:{suffix}"),
        ] {
            assert!(matches!(
                Provider::ChatGpt.parse_id(&id).unwrap(),
                SessionId::Draft(key) if key == format!("draft:{suffix}")
            ));
        }
    }

    #[test]
    fn chatgpt_recovery_without_an_attempt_is_empty() {
        let draft = Draft {
            id: "draft:11111111-1111-4111-8111-111111111111".into(),
            title: "test".into(),
            state: DraftState::Uncertain,
            remote_id: None,
            target_id: None,
            first_message: None,
            zai_attempt: None,
            chatgpt_attempt: None,
        };
        assert!(Sessions::recovery_attempt(&draft, "input").is_none());
    }

    #[test]
    fn chatgpt_recovery_requires_the_exact_attempt_input() {
        let draft = Draft {
            id: "draft:11111111-1111-4111-8111-111111111111".into(),
            title: "test".into(),
            state: DraftState::Uncertain,
            remote_id: None,
            target_id: None,
            first_message: None,
            zai_attempt: None,
            chatgpt_attempt: Some(ChatGptAttempt {
                input: "input-1".into(),
                text: "same text".into(),
                ticket: Some("ticket-1".into()),
                remote: Some("11111111-1111-4111-8111-111111111111".into()),
                target: "bezbrowser-tab-1".into(),
                boundary: vec!["before-message".into()],
                binding: "a".repeat(64),
            }),
        };
        assert!(Sessions::recovery_attempt(&draft, "input-1").is_some());
        assert!(Sessions::recovery_attempt(&draft, "input-2").is_none());
    }

    #[test]
    fn chatgpt_recovery_keeps_target_and_witness_ticket_without_a_route() {
        let draft = Draft {
            id: "draft:11111111-1111-4111-8111-111111111111".into(),
            title: "late route".into(),
            state: DraftState::Uncertain,
            remote_id: None,
            target_id: None,
            first_message: None,
            zai_attempt: None,
            chatgpt_attempt: Some(ChatGptAttempt {
                input: "input-1".into(),
                text: "same text".into(),
                ticket: Some("ticket-1".into()),
                remote: None,
                target: "bezbrowser-tab-1".into(),
                boundary: vec![],
                binding: "a".repeat(64),
            }),
        };
        let attempt = Sessions::recovery_attempt(&draft, "input-1").unwrap();
        assert_eq!(attempt.target, "bezbrowser-tab-1");
        assert_eq!(attempt.ticket.as_deref(), Some("ticket-1"));
        assert_eq!(attempt.remote, None);
    }

    #[test]
    fn chatgpt_recovery_keeps_polling_after_a_stale_successful_read() {
        let boundary = vec!["old".into()];
        let stale = json!([{"id":"old","role":"user","text":"same"}]);
        let present = json!([
            {"id":"old","role":"user","text":"same"},
            {"id":"new","role":"user","text":"same"}
        ]);
        assert!(Sessions::exact_chatgpt_row(&stale, "same", &boundary).is_none());
        assert_eq!(
            Sessions::exact_chatgpt_row(&present, "same", &boundary).unwrap()["id"],
            "new"
        );
    }

    #[test]
    fn chatgpt_recovery_normalizes_readback_and_accepts_image_only_rows() {
        let boundary = Vec::new();
        let rows = json!([
            {"id":"text","role":"user","text":"  same  "},
            {"id":"image","role":"user","text":"[Изображение]",
             "attachments":[{"id":"file","image":true}]}
        ]);
        assert_eq!(
            Sessions::exact_chatgpt_row(&rows, "same\n", &boundary).unwrap()["id"],
            "text"
        );
        assert_eq!(
            Sessions::exact_chatgpt_row(&rows, "", &boundary).unwrap()["id"],
            "image"
        );
    }

    #[test]
    fn unknown_cleanup_closes_chatgpt_but_keeps_zai_target() {
        assert!(should_close_unknown_target(Provider::ChatGpt));
        assert!(!should_close_unknown_target(Provider::Zai));
    }

    #[test]
    fn uncertain_first_send_releases_the_previous_writer_before_replacement() {
        let source = include_str!("sessions.rs");
        assert!(source.contains(
            "timeout_at(deadline + CLEANUP_BUDGET, self.release_writer()).await;\n                    self.writer = Some((remote, fresh));"
        ));
    }

    #[test]
    fn refused_chatgpt_send_cleans_only_an_armed_draft_without_leaking_its_tab() {
        assert!(should_clear_home_draft(Provider::ChatGpt, true));
        assert!(!should_clear_home_draft(Provider::ChatGpt, false));
        assert!(!should_clear_home_draft(Provider::Zai, true));
    }

    #[test]
    fn draft_cleanup_reserves_close_time_within_one_deadline() {
        let now = Instant::now();
        let cleanup = now + Duration::from_secs(5);
        assert_eq!(
            draft_cleanup_deadlines(now, cleanup),
            Some((cleanup - DRAFT_CLOSE_RESERVE, cleanup))
        );
        assert_eq!(
            draft_cleanup_deadlines(cleanup - DRAFT_CLOSE_RESERVE, cleanup),
            None
        );
        assert_eq!(draft_cleanup_deadlines(cleanup, cleanup), None);
    }

    #[test]
    fn message_reads_follow_the_bound_writer_route() {
        assert!(writer_owns_route(Some("chat"), "chat"));
        assert!(!writer_owns_route(Some("other"), "chat"));
        assert!(!writer_owns_route(None, "chat"));
    }
}

fn writer_owns_route(writer_route: Option<&str>, remote: &str) -> bool {
    writer_route == Some(remote)
}

fn session(
    config: &Config,
    id: &str,
    title: &str,
    activity: BrowserActivity,
    remote: Option<&str>,
) -> Value {
    let status = match activity {
        BrowserActivity::Idle => "idle",
        BrowserActivity::Busy => "running",
        BrowserActivity::Unknown => "unknown",
    };
    let mut meta =
        json!({"pendingRemoteCreation":remote.is_none(),"browserProvider":config.provider.name()});
    if let Some(route) = remote {
        meta["sourceRoute"] = json!(format!("{}/c/{route}", config.provider.origin()));
    }
    json!({"id":id,"harness":config.provider.name(),"title":title,"cwd":config.cwd,
        "hostId":config.identity.node_id,"status":status,"needsPermission":false,
        "meta":meta})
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
    reserved: std::collections::HashMap<String, Page>,
    drafts: DraftStore,
    answer_ready: Option<AnswerReadyState>,
    retired_releases: Vec<tokio::task::JoinHandle<()>>,
}

impl Sessions {
    pub(super) async fn open(config: &Config) -> Result<Self, RpcError> {
        let anchor = Page::anchor(config).await?;
        Self::with_anchor(config, anchor)
    }

    fn with_anchor(config: &Config, mut anchor: Page) -> Result<Self, RpcError> {
        let drafts = Self::store(config);
        Ok(Self {
            anchor_slot: anchor::Slot::new(config, &mut anchor),
            anchor,
            drafts,
            writer: None,
            reserved: Default::default(),
            answer_ready: None,
            retired_releases: Vec::new(),
        })
    }

    pub(super) async fn close(mut self) {
        for (_, page) in self.reserved.drain() { page.release().await; }
        let _ = self.wait_retired_releases(Instant::now()+CLEANUP_BUDGET).await;
        if let Some((_, page)) = self.writer {
            page.release().await;
        }
        if matches!(&self.anchor, Page::ChatGpt(_)) && self.anchor.connection().reusable() { self.anchor.release().await; } else { self.anchor.close_created().await; }
    }

    async fn release_writer(&mut self) {
        if let Some((_, page)) = self.writer.take() {
            if let Some(hint) = &mut self.answer_ready
                && hint.binding.target == page.target()
                && let Some(active) = &hint.active
            {
                active.stop();
                hint.retired.push(page);
            } else {
                page.release().await;
            }
        }
    }

    /// Only explicit shutdown may wait for an unfinished optional observation.
    /// A failed cleanup receipt keeps the Sessions record and its leases intact.
    pub(super) async fn prepare_close(&mut self) -> Result<(), RpcError> {
        if let Some(hint) = &mut self.answer_ready
            && let Some(active) = &mut hint.active
        {
            active.settle().await;
            if active.receipt().is_none() {
                return Err(RpcError::Unavailable);
            }
        }
        self.consume_hint(false).await;
        self.wait_retired_releases(Instant::now()+CLEANUP_BUDGET).await
    }

    async fn wait_retired_releases(&mut self, deadline: Instant) -> Result<(), RpcError> {
        while let Some(task) = self.retired_releases.last_mut() {
            if timeout_at(deadline, task).await.is_err() {
                return Err(RpcError::Unavailable);
            }
            self.retired_releases.pop();
        }
        Ok(())
    }

    async fn consume_hint(&mut self, disable: bool) {
        let Some(hint) = &mut self.answer_ready else {
            return;
        };
        let Some(receipt) = hint.active.as_ref().and_then(OwnedHint::receipt).cloned() else {
            return;
        };
        hint.cursor = receipt.cursor;
        hint.state = receipt.state;
        hint.unavailable = disable;
        hint.active = None;
        let retired = std::mem::take(&mut hint.retired);
        self.retired_releases.retain(|task|!task.is_finished());
        for page in retired {
            self.retired_releases.push(tokio::spawn(async move { page.release().await; }));
        }
    }

    fn answer_binding(&mut self, config: &Config, id: &str) -> Option<AnswerReadyBinding> {
        let parallel_calls = config.bezbrowser.as_ref()
            .is_some_and(|mcp| mcp.supports_parallel_calls());
        if !hint_transport_allowed(config.provider == Provider::ChatGpt, parallel_calls) {
            return None;
        }
        let page = match &mut self.writer {
            Some((route, page)) if route == id => page,
            _ => &mut self.anchor,
        };
        let lease = page.owned_hint_lease(std::time::Instant::now())?;
        Some(AnswerReadyBinding {
            lease,
            conversation: id.to_owned(),
            target: page.target().to_owned(),
        })
    }

    pub(super) async fn create(&mut self, config: &Config, title: &str) -> Result<Value, RpcError> {
        self.verify_create_anchor(config).await?;
        let draft = self.reserve_draft(config, title).await?;
        Ok(session(
            config,
            &config.provider.public_draft(&draft),
            &draft.title,
            BrowserActivity::Idle,
            None,
        ))
    }

    pub(super) async fn list(&mut self, config: &Config, limit: usize) -> Result<Value, RpcError> {
        let native = match self.anchor.list(limit).await {
            Err(RpcError::Unavailable | RpcError::Missing) if config.provider == Provider::ChatGpt && config.bezbrowser.is_some() => Vec::new(),
            result => result?,
        };
        Self::listing(config, limit, native)
    }

    pub(super) fn listing(config: &Config, limit: usize, native: Vec<String>) -> Result<Value, RpcError> {
        let drafts = Self::store(config).list().map_err(stored_error)?;
        let bound: HashSet<_> = drafts.iter().filter_map(|d| d.remote_id.as_deref()).collect();
        let local = drafts.iter().map(|d| {
            session(
                config,
                &config.provider.public_draft(d),
                &d.title,
                local_activity(d),
                d.remote_id.as_deref(),
            )
        });
        let remote = native
            .iter()
            .filter(|id| valid_route(id) && !bound.contains(id.as_str()))
            .map(|id| {
                session(
                    config,
                    &config.provider.public_route(id),
                    id,
                    BrowserActivity::Unknown,
                    Some(id),
                )
            });
        Ok(Value::Array(local.chain(remote).take(limit).collect()))
    }

    async fn activity(
        &mut self,
        config: &Config,
        id: &str,
        target: Option<&str>,
    ) -> Result<BrowserActivity, RpcError> {
        // Native state remains authoritative and does not wait behind an
        // optional observer on this sequential AHAP connection.
        let status = self.read_activity(config, id, target).await?;
        let binding = self.answer_binding(config, id);
        if let Some(hint) = &mut self.answer_ready
            && let Some(active) = &mut hint.active
        {
            active.refresh(false).await;
        }
        let same = self
            .answer_ready
            .as_ref()
            .is_some_and(|hint| binding.as_ref() == Some(&hint.binding));
        let phase = self
            .answer_ready
            .as_ref()
            .map_or(HintPhase::Empty, AnswerReadyState::phase);
        match hint_lifecycle(
            phase,
            binding.is_some(),
            status == BrowserActivity::Busy,
            same,
        ) {
            HintAction::Start => {
                let (Some(binding), Some(mcp)) = (binding, config.bezbrowser.clone()) else {
                    return Ok(status);
                };
                if !same {
                    self.answer_ready = Some(AnswerReadyState {
                        binding,
                        cursor: 0,
                        state: Value::Null,
                        unavailable: false,
                        active: None,
                        retired: Vec::new(),
                    });
                }
                if let Some(hint) = &mut self.answer_ready {
                    hint.active = Some(OwnedHint::start(
                        mcp,
                        hint.binding.lease.clone(),
                        id.to_owned(),
                        hint.cursor,
                        hint.state.clone(),
                    ));
                }
            }
            HintAction::Stop => {
                if let Some(active) = self
                    .answer_ready
                    .as_ref()
                    .and_then(|hint| hint.active.as_ref())
                {
                    active.stop();
                }
            }
            HintAction::Consume { recheck, disable } => {
                self.consume_hint(disable).await;
                if recheck {
                    // A hint only asks for a fresh authoritative read. It never
                    // supplies Idle, text, completion or a cancellation result.
                    let page = match &mut self.writer {
                        Some((route,page)) if route==id => page,
                        _ => &mut self.anchor,
                    };
                    let rechecked = page.activity(id).await.ok();
                    return Ok(native_hint_recheck_status(status, rechecked));
                }
            }
            HintAction::Keep | HintAction::FallBack | HintAction::Retain => {}
        }
        Ok(status)
    }

    async fn read_activity(
        &mut self,
        config: &Config,
        id: &str,
        target: Option<&str>,
    ) -> Result<BrowserActivity, RpcError> {
        if let Some((route, page)) = &mut self.writer
            && route == id
        {
            match page.activity(id).await {
                Err(RpcError::Unavailable) => self.release_writer().await,
                result => return result,
            }
        }
        let status = self.anchor.activity(id).await?;
        if status == BrowserActivity::Unknown
            && let Some(target) = target.filter(|t| *t != self.anchor.target())
            && let Ok(mut page) = Page::attach(config, target).await
        {
            match page.on_route(config.provider, id).await {
                Ok(true) => {
                    let observed = match page.activity(id).await {
                        Ok(observed) => observed,
                        Err(error) => {
                            page.release().await;
                            return Err(error);
                        }
                    };
                    self.release_writer().await;
                    self.writer = Some((id.to_owned(), page));
                    return Ok(observed);
                }
                Ok(false) => page.release().await,
                Err(error) => {
                    page.release().await;
                    return Err(error);
                }
            }
        }
        Ok(status)
    }

    pub(super) async fn get(&mut self, config: &Config, id: &str) -> Result<Value, RpcError> {
        match config.provider.parse_id(id)? {
            SessionId::Remote(remote) => {
                let activity = self.activity(config, remote, None).await?;
                Ok(session(config, id, remote, activity, Some(remote)))
            }
            SessionId::Draft(key) => {
                self.anchor.verify_scope(config).await?;
                let draft = self.drafts.get(&key).map_err(stored_error)?;
                let activity = match &draft.remote_id {
                    Some(remote) => self.activity(config, remote, draft.target_id.as_deref()).await?,
                    None => local_activity(&draft),
                };
                Ok(session(config, id, &draft.title, activity, draft.remote_id.as_deref()))
            }
        }
    }

    pub(super) async fn messages(
        &mut self,
        config: &Config,
        id: &str,
        limit: usize,
    ) -> Result<Value, RpcError> {
        match config.provider.parse_id(id)? {
            SessionId::Remote(remote) => self.messages_for_remote(remote, id, limit).await,
            SessionId::Draft(key) => {
                let draft = self.drafts.get(&key).map_err(stored_error)?;
                if let Some(remote) = &draft.remote_id {
                    return self.messages_for_remote(remote, id, limit).await;
                }
                self.anchor.verify_scope(config).await?;
                match draft.state {
                    DraftState::Pending => Ok(json!([])),
                    _ => Err(RpcError::Unavailable),
                }
            }
        }
    }

    async fn messages_for_remote(
        &mut self,
        remote: &str,
        session: &str,
        limit: usize,
    ) -> Result<Value, RpcError> {
        if writer_owns_route(
            self.writer.as_ref().map(|(route, _)| route.as_str()),
            remote,
        ) {
            let (_, page) = self.writer.as_mut().ok_or(RpcError::Unavailable)?;
            page.messages(remote, session, limit).await
        } else {
            self.anchor.messages(remote, session, limit).await
        }
    }

    pub(super) async fn recovery_boundary(
        &mut self,
        config: &Config,
        id: &str,
    ) -> Result<Value, RpcError> {
        let draft;
        let remote = match config.provider.parse_id(id)? {
            SessionId::Remote(remote) => remote,
            SessionId::Draft(key) => {
                self.anchor.verify_scope(config).await?;
                draft = self.drafts.get(&key).map_err(stored_error)?;
                let (DraftState::Admitted, Some(remote)) =
                    (draft.state, draft.remote_id.as_deref())
                else {
                    return Ok(Value::Null);
                };
                remote
            }
        };
        let mut value = self.anchor.recovery_boundary(remote).await?;
        if value.is_null() {
            return Ok(value);
        }
        let messages = self.anchor.messages(remote, id, 200).await?;
        let input = value["inputItemId"].as_str().ok_or(RpcError::Unavailable)?;
        let exact_parent = messages.as_array().is_some_and(|rows| {
            rows.iter().any(|row| {
                row["id"].as_str() == Some(input) && row["role"].as_str() == Some("user")
            })
        });
        if !exact_parent {
            return Err(RpcError::Unavailable);
        }
        value["id"] = json!(id);
        Ok(value)
    }

    /// Only the first send has a private tab, a pre-click ticket and a reserved
    /// draft. Check the requested key before attaching to that tab.
    pub(super) async fn zai_receipt_messages(
        &mut self,
        config: &Config,
        id: &str,
        input: &str,
        limit: usize,
    ) -> Result<Value, RpcError> {
        let SessionId::Draft(key) = config.provider.parse_id(id)? else {
            return Ok(json!([]));
        };
        let draft = self.drafts.get(&key).map_err(stored_error)?;
        let Some(attempt) = draft.zai_attempt.filter(|a| a.matches(input)) else {
            return Ok(json!([]));
        };
        self.anchor.verify_scope(config).await?;
        let (remote, message) = match (draft.remote_id, draft.first_message) {
            (Some(remote), Some(message)) => (remote, message),
            (None, None) if matches!(draft.state, DraftState::Sending | DraftState::Uncertain) => {
                let mut page = Page::attach(config, &attempt.target).await?;
                if !matches!(page, Page::Zai(_)) {
                    page.release().await;
                    return Err(RpcError::Identity);
                }
                let submission = match &mut page {
                    Page::Zai(reader) => reader
                        .read_submission(None, &attempt.ticket)
                        .await
                        .map_err(RpcError::from),
                    Page::ChatGpt(_) => unreachable!(),
                    Page::DeepSeek(_) => unreachable!(),
                };
                page.release().await;
                let Some((remote, message)) = submission? else {
                    return Ok(json!([]));
                };
                self.drafts
                    .bind(&key, &remote, &message, &attempt.target)
                    .map_err(stored_error)?;
                (remote, message)
            }
            _ => return Err(RpcError::Unavailable),
        };
        let mut rows = self.anchor.messages(&remote, id, limit).await?;
        let matched = rows.as_array_mut().ok_or(RpcError::Unavailable)?;
        matched.retain(|row| {
            row["role"] == "user"
                && row["sessionId"] == id
                && row["id"] == message
                && row["nativeMessageId"] == message
        });
        if let [row] = matched.as_mut_slice() {
            row["inputId"] = json!(input);
        } else {
            matched.clear();
        }
        Ok(rows)
    }

    pub(super) async fn chatgpt_receipt_messages(
        &mut self,
        config: &Config,
        id: &str,
        input: &str,
    ) -> Result<Value, RpcError> {
        let deadline = poll_deadline();
        if config.extension.is_some() {
            let Some((remote, _)) = self.bound_route(Provider::ChatGpt, id)? else {
                return Ok(json!([]));
            };
            let Page::ChatGpt(page) = &mut self.anchor else {
                return Err(RpcError::Identity);
            };
            let Some(message) = page.recovery_receipt(&remote, input).await? else {
                return Ok(json!([]));
            };
            return Ok(
                json!([{"id":message,"nativeMessageId":message,"role":"user",
                "sessionId":id,"inputId":input}]),
            );
        }

        let SessionId::Draft(key) = config.provider.parse_id(id)? else {
            return Ok(json!([]));
        };
        let draft = self.drafts.get(&key).map_err(stored_error)?;
        if draft.state == DraftState::Admitted
            && draft
                .chatgpt_attempt
                .as_ref()
                .is_some_and(|attempt| attempt.input == input)
            && let (Some(_remote), Some(message), Some(_target)) = (
                draft.remote_id.as_deref(),
                draft.first_message.as_deref(),
                draft.target_id.as_deref(),
            )
        {
            return Ok(
                json!([{"id":message,"nativeMessageId":message,"role":"user",
                "sessionId":id,"inputId":input}]),
            );
        }
        if draft.state != DraftState::Uncertain {
            return Ok(json!([]));
        }
        let Some(attempt) = Self::recovery_attempt(&draft, input).cloned() else {
            return Ok(json!([]));
        };
        let Some(ticket) = attempt.ticket.as_deref() else { return Ok(json!([])) };
        let target = attempt.target.clone();
        let mut remote = attempt.remote.clone();
        timeout_at(deadline + CLEANUP_BUDGET, async {
            for _ in 0..60 {
                if Instant::now() >= deadline {
                    break;
                }
                if remote.is_none()
                    && let Ok(Ok(mut page)) =
                        timeout_at(deadline, Page::attach(config, &target)).await
                {
                    if let Ok(Some(route)) = page.first_send_route(ticket, deadline).await
                        && valid_route(&route)
                    {
                        self.drafts
                            .uncertain_chatgpt(&key, &route)
                            .map_err(stored_error)?;
                        remote = Some(route);
                    }
                    page.release().await;
                }
                if let Some(route) = remote.as_deref()
                    && let Ok(Ok(rows)) = timeout_at(
                        deadline,
                        self.chatgpt_attempt_messages(config, route, id, &attempt, ticket),
                    )
                    .await
                    && let Some(mut row) =
                        Self::exact_chatgpt_row(&rows, &attempt.text, &attempt.boundary)
                {
                    let message = row["id"].as_str().ok_or(RpcError::Unavailable)?;
                    self.drafts
                        .bind(&key, route, message, &target)
                        .map_err(stored_error)?;
                    row["inputId"] = json!(input);
                    return Ok(json!([row]));
                }
                sleep(Duration::from_millis(500)).await;
            }
            Ok(json!([]))
        })
        .await
        .unwrap_or_else(|_| Ok(json!([])))
    }

    fn recovery_attempt<'a>(draft: &'a Draft, input: &str) -> Option<&'a ChatGptAttempt> {
        (draft.state == DraftState::Uncertain)
            .then_some(draft.chatgpt_attempt.as_ref())
            .flatten()
            .filter(|attempt| attempt.input == input)
    }

    fn exact_chatgpt_row(rows: &Value, text: &str, boundary: &[String]) -> Option<Value> {
        let expected = text.trim();
        rows.as_array()?
            .iter()
            .rev()
            .find(|row| {
                row["role"] == "user"
                    && Self::chatgpt_text_matches(row, expected)
                    && row["id"]
                        .as_str()
                        .is_some_and(|id| !boundary.iter().any(|before| before == id))
            })
            .cloned()
    }

    fn chatgpt_text_matches(row: &Value, expected: &str) -> bool {
        let Some(observed) = row["text"].as_str().map(str::trim) else {
            return false;
        };
        observed == expected
            || (expected.is_empty()
                && observed == "[Изображение]"
                && row["attachments"]
                    .as_array()
                    .is_some_and(|files| files.iter().any(|file| file["image"] == true)))
    }

    async fn chatgpt_attempt_messages(
        &mut self,
        config: &Config,
        remote: &str,
        id: &str,
        attempt: &ChatGptAttempt,
        ticket: &str,
    ) -> Result<Value, RpcError> {
        let target = attempt.target.as_str();
        if self.anchor.target() == target && self.anchor.on_route(config.provider, remote).await? {
            return Self::confirmed_history(&mut self.anchor, remote, id, attempt, ticket).await;
        }
        if let Some((route, page)) = self.writer.as_mut()
            && route == remote
            && page.target() == target
            && page.on_route(config.provider, remote).await?
        {
            return Self::confirmed_history(page, remote, id, attempt, ticket).await;
        }
        let mut page = Page::attach(config, target).await?;
        let result = match page.on_route(config.provider, remote).await {
            Ok(true) => Self::confirmed_history(&mut page, remote, id, attempt, ticket).await,
            Ok(false) => Err(RpcError::Identity),
            Err(error) => Err(error),
        };
        page.release().await;
        result
    }

    async fn confirmed_history(
        page: &mut Page, remote: &str, session: &str, attempt: &ChatGptAttempt, ticket: &str,
    ) -> Result<Value, RpcError> {
        let Page::ChatGpt(reader) = page else { return Err(RpcError::Identity) };
        let (_, message) = reader.confirm_submission(None, Some(remote), ticket, &attempt.text, &attempt.boundary)
            .await.map_err(|_| RpcError::Unavailable)?;
        let mut rows = page.messages(remote, session, 200).await?;
        rows.as_array_mut().ok_or(RpcError::Unavailable)?.retain(|row| row["id"] == message);
        Ok(rows)
    }

    /// A pending draft has no provider conversation. An unsettled draft cannot
    /// be inferred from the current tab, even when it happens to be busy.
    fn bound_route(
        &self,
        provider: Provider,
        id: &str,
    ) -> Result<Option<(String, Option<String>)>, RpcError> {
        match provider.parse_id(id)? {
            SessionId::Remote(remote) => Ok(Some((remote.to_owned(), None))),
            SessionId::Draft(key) => {
                let draft = self.drafts.get(&key).map_err(stored_error)?;
                match (draft.state, draft.remote_id) {
                    (DraftState::Pending, None) => Ok(None),
                    (DraftState::Admitted, Some(remote)) => Ok(Some((remote, draft.target_id))),
                    _ => Err(RpcError::Unavailable),
                }
            }
        }
    }

    pub(super) async fn attachment(
        &mut self,
        config: &Config,
        id: &str,
        message: &str,
        file: &str,
    ) -> Result<BrowserAttachment, RpcError> {
        let (remote, _) = self
            .bound_route(config.provider, id)?
            .ok_or(RpcError::Missing)?;
        self.anchor.attachment(&remote, message, file).await
    }

    pub(super) async fn cancel(
        &mut self,
        config: &Config,
        id: &str,
        input: &str,
    ) -> Result<bool, RpcError> {
        self.anchor.verify_scope(config).await?;
        let Some((remote, saved_target)) = self.bound_route(config.provider, id)? else {
            return Ok(false);
        };
        if let Some(hint) = &self.answer_ready
            && hint.binding.conversation == remote
            && let Some(active) = &hint.active
        {
            active.stop();
        }
        if let Some((route, page)) = &mut self.writer
            && route == &remote
        {
            match page.on_route(config.provider, &remote).await {
                Ok(true) => return page.cancel(&remote, input).await,
                Ok(false) | Err(RpcError::Unavailable) => self.release_writer().await,
                Err(error) => return Err(error),
            }
        }
        if self.anchor.on_route(config.provider, &remote).await? {
            return self.anchor.cancel(&remote, input).await;
        }
        if let Some(target) = saved_target.filter(|t| t != self.anchor.target())
            && let Ok(mut page) = Page::attach(config, &target).await
        {
            match page.on_route(config.provider, &remote).await {
                Ok(true) => {
                    let result = page.cancel(&remote, input).await;
                    page.release().await;
                    return result;
                }
                Ok(false) => page.release().await,
                Err(error) => {
                    page.release().await;
                    return Err(error);
                }
            }
        }
        let target = self.anchor.existing_target(config, &remote).await?;
        let mut page = Page::attach(config, &target).await?;
        let result = page.cancel(&remote, input).await;
        page.release().await;
        result
    }

    /// Never navigate a pinned or reattached tab. Only a newly created private
    /// working tab can be opened on an off-screen conversation.
    async fn writer_for(
        &mut self,
        config: &Config,
        remote: &str,
        target: Option<&str>,
    ) -> Result<&mut Page, RpcError> {
        if let Some((route, page)) = &mut self.writer
            && route == remote
        {
            match page.on_route(config.provider, remote).await {
                Ok(true) => {
                    return self
                        .writer
                        .as_mut()
                        .map(|(_, page)| page)
                        .ok_or(RpcError::Unavailable);
                }
                Ok(false) | Err(RpcError::Unavailable) => self.release_writer().await,
                Err(error) => return Err(error),
            }
        }
        if self.anchor.on_route(config.provider, remote).await? {
            return Ok(&mut self.anchor);
        }
        let mut page = None;
        let bound = self.saved_target(config, remote)?;
        let target = target.or(bound.as_deref());
        if let Some(target) = target.filter(|t| *t != self.anchor.target())
            && let Ok(mut attached) = Page::attach(config, target).await
        {
            match attached.on_route(config.provider, remote).await {
                Ok(true) => page = Some(attached),
                Ok(false) => attached.release().await,
                Err(error) => {
                    attached.release().await;
                    return Err(error);
                }
            }
        }
        let page = match page {
            Some(page) => page,
            None => {
                let mut fresh = if matches!(config.provider, Provider::ChatGpt) && config.bezbrowser.is_some() { super::tab_open::open(config, super::tab_choice::Intent::Conversation(remote)).await? } else { Page::create(config).await? };
                if !(matches!(config.provider, Provider::ChatGpt) && config.bezbrowser.is_some()) && let Err(error) = fresh.open_conversation(remote).await {
                    fresh.close_created().await;
                    return Err(error);
                }
                fresh
            }
        };
        self.release_writer().await;
        Ok(&mut self.writer.insert((remote.to_owned(), page)).1)
    }

    async fn first(
        &mut self,
        config: &Config,
        deadline: Instant,
        key: &str,
        input: &str,
        text: &str,
        files: &[BrowserAttachment],
    ) -> Result<String, BrowserSubmitError> {
        use BrowserSubmitError::{BeforeSend, Unknown};
        let _home = (config.provider == Provider::ChatGpt).then(|| self.drafts.home_lease()).transpose().map_err(|_| BeforeSend)?;
        self.drafts.begin(key).map_err(|_| Unknown)?;
        let use_anchor = self.anchor_slot.matches(key);
        let reserved = if use_anchor { Ok(None) } else if config.provider == Provider::ChatGpt && config.bezbrowser.is_some() {
            self.reserved.remove(key).map(Some).ok_or(RpcError::Missing)
        } else { Page::create(config).await.map(Some) };
        let mut owned = match reserved {
            Ok(page) => page,
            Err(_) => {
                self.drafts.reset(key).map_err(|_| Unknown)?;
                return Err(BrowserSubmitError::Refused(super::Refusal::Page));
            }
        };
        let fresh = owned.as_mut().unwrap_or(&mut self.anchor);
        let target = fresh.target().to_owned();
        // Set only after the attempt is durably armed; a later read error must
        // never be mistaken for "nothing could have been sent".
        let armed = std::cell::Cell::new(false);
        let submitted = match &mut *fresh {
            Page::Zai(page) => {
                let target = page.identity().target_id.clone();
                page.submit_with_ticket(None, text, files, |ticket| {
                    self.drafts
                        .arm_zai(key, input, &target, ticket)
                        .map_err(|_| BeforeSend)
                })
                .await
            }
            Page::DeepSeek(page) if files.is_empty() => page.submit_message(None, text).await,
            Page::DeepSeek(_) => Err(BeforeSend),
            page @ Page::ChatGpt(_) => timeout_at(
                deadline,
                page.submit_first(text, files, input, self.drafts.baseline_proof(deadline), |boundary, ticket| {
                    self.drafts
                        .arm_chatgpt(key, input, text, ticket, &target, boundary.to_vec())
                        .inspect(|_| {
                            armed.set(true);
                        })
                        .map_err(|_| BeforeSend)
                }),
            )
            .await
            // A deadline that expires before the attempt was armed cannot have
            // typed or clicked anything: keep the draft retryable.
            .unwrap_or_else(|_| {
                if armed.get() {
                    Err(Unknown)
                } else {
                    Err(BeforeSend)
                }
            }),
        };
        let Some(mut fresh) = owned else {
            return self.finish_anchor(config, key, deadline, text, armed.get(), submitted).await;
        };
        match submitted {
            Ok((remote, message)) if valid_route(&remote) && super::valid_label(&message) => {
                self.drafts
                    .bind(key, &remote, &message, fresh.target())
                    .map_err(|_| Unknown)?;
                self.release_writer().await;
                if config.provider == Provider::ChatGpt && config.bezbrowser.is_none() {
                    // The sending tab keeps the sent text as the home draft in
                    // memory and would write it back after any cleanup. Close
                    // it first.
                    // Bounded from now, not from the send deadline, so a fast
                    // confirmed send is not held back by a slow cleanup.
                    let cleanup =
                        (Instant::now() + DRAFT_CLEANUP_BUDGET).min(deadline + CLEANUP_BUDGET);
                    let _ = timeout_at(cleanup, fresh.close_created()).await;
                    clear_home_draft(config, text, cleanup).await;
                    // Reopen the chat in a fresh tab that loads the cleaned
                    // state, so Stop and the next send find it at once.
                    let reopen =
                        (Instant::now() + DRAFT_CLEANUP_BUDGET).min(deadline + CLEANUP_BUDGET);
                    // Each owner call may run in a new process: record the
                    // new tab, or later status reads cannot find the chat.
                    if let Ok(Ok(page)) =
                        timeout_at(reopen, self.writer_for(config, &remote, None)).await
                    {
                        let reopened_target = page.target().to_owned();
                        let expected = target;
                        let drafts = self.drafts.clone();
                        let key = key.to_owned();
                        let saved = timeout_at(
                            reopen,
                            tokio::task::spawn_blocking(move || {
                                drafts.retarget(&key, &expected, &reopened_target)
                            }),
                        )
                        .await;
                        // A timeout leaves the blocking write in flight. Only a known failure permits cleanup.
                        if matches!(saved, Ok(Ok(Err(_)))) && let Some((_, page)) = self.writer.take() {
                            let _ = timeout_at(reopen, page.close_created()).await;
                        }
                    }
                } else {
                    self.writer = Some((remote, fresh));
                }
                Ok(message)
            }
            Err(error @ (BeforeSend | BrowserSubmitError::Refused(_))) => {
                if config.provider == Provider::ChatGpt && config.bezbrowser.is_some() {
                    if !armed.get() || fresh.clear_home_draft(text).await { self.reserved.insert(key.to_owned(), fresh); }
                    else { reservation::invalidate(config, key)?; fresh.close_created().await; }
                } else { fresh.close_created().await; }
                self.drafts.reset(key).map_err(|_| Unknown)?;
                if config.bezbrowser.is_none() && should_clear_home_draft(config.provider, armed.get()) {
                    // A refused first send can leave the filled text as the
                    // shared home draft; it would make every later first send
                    // and chat reopen fail. Nothing was sent, so remove it.
                    let cleanup =
                        (Instant::now() + DRAFT_CLEANUP_BUDGET).min(deadline + CLEANUP_BUDGET);
                    clear_home_draft(config, text, cleanup).await;
                }
                Err(error)
            }
            _ => {
                if config.provider == Provider::ChatGpt
                    && let Some(ticket) =
                        self.drafts.get(key).ok().and_then(|draft| {
                            draft.chatgpt_attempt.and_then(|attempt| attempt.ticket)
                        })
                    && let Ok(Some(remote)) = fresh.first_send_route(&ticket, deadline).await
                    && valid_route(&remote)
                {
                    let _ = self.drafts.uncertain_chatgpt(key, &remote);
                    let _ = timeout_at(deadline + CLEANUP_BUDGET, self.release_writer()).await;
                    self.writer = Some((remote, fresh));
                    return Err(Unknown);
                }
                // An armed ChatGPT attempt keeps its tab: receipt recovery
                // must reattach to exactly that target, read-only.
                let _ = self.drafts.uncertain(key);
                if should_close_unknown_target(config.provider) && !armed.get() {
                    let _ = timeout_at(deadline + CLEANUP_BUDGET, fresh.close_created()).await;
                }
                Err(Unknown)
            }
        }
    }

    pub(super) async fn send(
        &mut self,
        config: &Config,
        id: &str,
        input: &str,
        text: &str,
        files: &[BrowserAttachment],
        recovery: Option<&RecoveryInput>,
    ) -> Result<String, BrowserSubmitError> {
        use BrowserSubmitError::{BeforeSend, Unknown};
        let normalized = (config.provider == Provider::ChatGpt).then(|| normalize::normalize(text));
        let text = normalized.as_deref().unwrap_or(text);
        let deadline = poll_deadline();
        if recovery.is_some() && !config.provider.supports_guarded_recovery() {
            return Err(BeforeSend);
        }
        let session = config.provider.parse_id(id).map_err(|_| BeforeSend)?;
        self.anchor
            .verify_scope(config)
            .await
            .map_err(|_| BrowserSubmitError::Refused(super::Refusal::Scope))?;
        let draft;
        let (remote, target) = match session {
            SessionId::Remote(remote) => (remote, None),
            SessionId::Draft(key) => {
                draft = self.drafts.get(&key).map_err(|_| BeforeSend)?;
                match (&draft.state, draft.remote_id.as_deref()) {
                    (DraftState::Pending, None) if recovery.is_none() => {
                        self.restore_if_needed(config, &key).await.map_err(|_| BeforeSend)?;
                        return self.first(config, deadline, &key, input, text, files).await;
                    }
                    (DraftState::Admitted, Some(remote)) => (remote, draft.target_id.as_deref()),
                    _ if recovery.is_some() => return Err(BeforeSend),
                    _ => return Err(Unknown),
                }
            }
        };
        let writer = self
            .writer_for(config, remote, target)
            .await
            .map_err(|_| BeforeSend)?;
        let (confirmed, message) = writer
            .submit(Some(remote), text, files, recovery, input)
            .await?;
        if confirmed != remote || !super::valid_label(&message) {
            return Err(Unknown);
        }
        Ok(message)
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };
    const TEST_REMOTE: &str = "c0010000-0000-4000-8000-000000000001";

    struct ActivityBrowser {
        calls: Mutex<Vec<(String, Value)>>,
        activities: Mutex<std::collections::VecDeque<&'static str>>,
        available: bool,
        matched: bool,
        parallel_calls: bool,
        hint_tab: u64,
        next_tab: std::sync::atomic::AtomicU64,
        anchor_activity_error: bool,
        release_gate: Option<Arc<ReleaseGate>>,
    }

    fn hint_options(expression: &str, operation: &str) -> Value {
        let marker = format!(").{operation}(");
        serde_json::from_str(
            expression
                .rsplit_once(&marker)
                .unwrap()
                .1
                .strip_suffix(')')
                .unwrap(),
        )
        .unwrap()
    }

    impl BrowserMcp for ActivityBrowser {
        fn supports_parallel_calls(&self) -> bool {
            self.parallel_calls
        }

        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            self.calls.lock().unwrap().push((tool.into(), args.clone()));
            match tool { "browser_tabs" if args["action"] == "list" => Ok(json!({"tabs":[],"leases":[]})),
                "browser_tabs" if args["action"] == "create" => {
                    let tab=self.next_tab.fetch_add(1,Ordering::SeqCst);
                    Ok(json!({"tab":{"tabId":tab},"lease":{"leaseId":format!("lease-{tab}")}}))
                }
                "browser_tab_release" => {
                    if args["tabId"]==2 && let Some(gate)=&self.release_gate { gate.hold(); }
                    Ok(Value::Null)
                }
                "browser_tabs" => Ok(Value::Null),
                "browser_tab_claim" => Ok(json!({"lease":{"leaseId":"lease-2"}})),
                "browser_cdp" if args["method"] == "Runtime.evaluate" => {
                    let expression = args["params"]["expression"].as_str().unwrap();
                    let value = if expression.contains("herder.answer_ready.probe") {
                        json!({"clockMs":1000,"documentId":"fixture-document",
                            "origin":"https://chatgpt.com","route":if self.available {Some(TEST_REMOTE)} else {None}})
                    } else if expression.contains("herder.answer_ready.observe") {
                        assert_eq!(args["browserId"], "fixture");
                        assert_eq!(args["tabId"], self.hint_tab);
                        assert_eq!(args["leaseId"], format!("lease-{}",self.hint_tab));
                        let options = hint_options(expression, "observe");
                        let events = if self.matched {
                            json!([{"seq":1,"script":"herder-chatgpt-answer-ready","name":"answer-ready",
                                "data":{"conversationId":TEST_REMOTE,"messageId":"assistant-1","ts":1}}])
                        } else {
                            json!([])
                        };
                        json!({"owner":options["owner"],"documentId":options["documentId"],
                            "deadlineMs":options["deadlineMs"],"available":true,"cleaned":true,
                            "next":1,"events":events,"state":null})
                    } else if expression.contains("herder.chatgpt.activity") {
                        if self.anchor_activity_error && args["tabId"]==1 {
                            return Err(ParentSinkError::unknown("fixture_anchor_activity_failed"));
                        }
                        let activity = self.activities.lock().unwrap().pop_front().unwrap();
                        if activity == "fixture_error" {
                            return Err(ParentSinkError::unknown("fixture_native_recheck_failed"));
                        }
                        json!({"origin":"https://chatgpt.com", "scope":"a".repeat(64), "value":{"id":TEST_REMOTE,"activity":activity}})
                    } else {
                        json!({"origin":"https://chatgpt.com", "scope":"a".repeat(64)})
                    };
                    Ok(json!({"result":{"value":value}}))
                }
                "browser_cdp" => Ok(json!({})),
                _ => panic!("unexpected operation: {tool}"),
            }
        }
    }

    fn activity_config(home:&std::path::Path,browser:Arc<ActivityBrowser>)->Config {
        Config {
            provider: Provider::ChatGpt,
            identity: crate::adapters::cdp::CdpTargetIdentity {
                node_id: "node".into(),
                instance_id: "instance".into(),
                browser_context_id: "fixture".into(),
                target_id: "bezbrowser-anchor".into(),
            },
            endpoint: "https://chatgpt.com".into(),
            scope: "a".repeat(64),
            origin_port: None,
            extension: None,
            browser_id: Some("fixture".into()),
            bezbrowser_namespace: Some("fixture".into()),
            bezbrowser_legacy_namespace: None,
            bezbrowser: Some(browser.clone()),
            home: home.into(),
            cwd: home.into(),
        }
    }

    async fn activity_fixture(
        available: bool,
        matched: bool,
        activities: &[&'static str],
    ) -> (Vec<BrowserActivity>, Vec<(String, Value)>) {
        activity_fixture_with_parallel_calls(available, matched, activities, true).await
    }

    async fn activity_fixture_with_parallel_calls(
        available: bool,
        matched: bool,
        activities: &[&'static str],
        parallel_calls: bool,
    ) -> (Vec<BrowserActivity>, Vec<(String, Value)>) {
        let home = tempfile::tempdir().unwrap();
        let browser = Arc::new(ActivityBrowser {
            calls: Mutex::new(vec![]),
            activities: Mutex::new(activities.iter().copied().collect()),
            available,
            matched,
            parallel_calls,
            hint_tab:1, next_tab:std::sync::atomic::AtomicU64::new(1),
            anchor_activity_error:false, release_gate:None,
        });
        let config = activity_config(home.path(),browser.clone());
        let mut sessions = Sessions::open(&config).await.unwrap();
        let mut result = Vec::new();
        while !browser.activities.lock().unwrap().is_empty() {
            result.push(sessions.activity(&config, TEST_REMOTE, None).await.unwrap());
            // The test waits for its fake receipt; the public get/cancel path
            // must never wait for an unfinished hint (covered in protocol.rs).
            if let Some(hint) = &mut sessions.answer_ready
                && let Some(active) = &mut hint.active
            {
                active.refresh(true).await;
            }
        }
        sessions.prepare_close().await.unwrap();
        sessions.close().await;
        let calls = browser.calls.lock().unwrap().clone();
        (result, calls)
    }

    #[tokio::test]
    async fn serialized_transport_uses_native_activity_without_optional_hint() {
        let (values, calls) = activity_fixture_with_parallel_calls(
            true, false, &["busy", "busy"], false,
        ).await;
        assert_eq!(values, [BrowserActivity::Busy, BrowserActivity::Busy]);
        assert!(!calls.iter().any(|(_, args)| args["params"]["expression"].as_str()
            .is_some_and(|expression| expression.contains("herder.answer_ready."))));
    }

    #[test]
    fn optional_recheck_keeps_a_confirmed_native_observation_on_error() {
        use BrowserActivity::{Busy, Idle, Unknown};
        for (initial, rechecked, expected) in [
            (Busy, None, Busy), (Busy, Some(Idle), Idle),
            (Busy, Some(Busy), Busy), (Busy, Some(Unknown), Unknown),
            (Idle, None, Idle), (Unknown, None, Unknown),
        ] {
            assert_eq!(native_hint_recheck_status(initial, rechecked), expected);
        }
    }

    #[tokio::test]
    async fn failed_hint_recheck_preserves_the_first_native_busy() {
        let (values, _) = activity_fixture(true, true, &["busy", "busy", "fixture_error"]).await;
        assert_eq!(values, [BrowserActivity::Busy, BrowserActivity::Busy]);
        let (values, _) = activity_fixture(true, true, &["busy", "busy", "idle"]).await;
        assert_eq!(values, [BrowserActivity::Busy, BrowserActivity::Idle]);
    }

    #[tokio::test]
    async fn owned_answer_hint_rechecks_native_state_and_unavailable_is_cached() {
        let (values, calls) = activity_fixture(true, true, &["busy", "busy", "idle"]).await;
        assert_eq!(values, [BrowserActivity::Busy, BrowserActivity::Idle]);
        assert!(
            !calls
                .iter()
                .any(|(tool, _)| tool.starts_with("browser_script_"))
        );
        let probes = |calls: &[(String, Value)]| {
            calls
                .iter()
                .filter(|(_, args)| {
                    args["params"]["expression"]
                        .as_str()
                        .is_some_and(|s| s.contains("herder.answer_ready.probe"))
                })
                .count()
        };
        assert_eq!(probes(&calls), 1);

        let (values, calls) = activity_fixture(false, false, &["busy", "busy", "busy"]).await;
        assert_eq!(
            values,
            [
                BrowserActivity::Busy,
                BrowserActivity::Busy,
                BrowserActivity::Busy
            ]
        );
        assert_eq!(probes(&calls), 1, "cache the unavailable bound target");
        assert!(!calls.iter().any(|(_, args)| {
            args["params"]["expression"]
                .as_str()
                .is_some_and(|s| s.contains("herder.answer_ready.observe"))
        }));

        let (values, _) = activity_fixture(true, false, &["busy", "busy"]).await;
        assert_eq!(
            values,
            [BrowserActivity::Busy, BrowserActivity::Busy],
            "an empty hint cannot manufacture Idle or an extra native read"
        );
    }

    #[derive(Default)]
    struct StopBrowser {
        calls: Mutex<Vec<(String, Value)>>,
        uncertain: AtomicBool,
    }

    impl BrowserMcp for StopBrowser {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            self.calls.lock().unwrap().push((tool.into(), args.clone()));
            let result = match tool { "browser_tabs" if args["action"] == "list" => json!({"tabs":[],"leases":[]}),
                "browser_tabs" if args["action"] == "create" => json!({
                    "tab": {"tabId": 1}, "lease": {"leaseId": "lease-1"}
                }),
                "browser_tab_claim" => json!({"lease": {"leaseId": "lease-2"}}),
                "browser_tab_release" => Value::Null,
                "browser_cdp" if args["method"] == "Runtime.evaluate" => {
                    let expression = args["params"]["expression"].as_str().unwrap();
                    let tab = args["tabId"].as_u64().unwrap();
                    let value = if expression.contains("herder.chatgpt.cancel") {
                        if self.uncertain.load(Ordering::SeqCst) {
                            json!({"origin":"https://chatgpt.com", "scope":"a".repeat(64), "error":"unconfirmed"})
                        } else {
                            json!({"origin":"https://chatgpt.com", "scope":"a".repeat(64),
                                "value":{"id":TEST_REMOTE, "inputMessageId":"input", "stopped":tab == 1}})
                        }
                    } else if expression.contains("location.pathname") {
                        json!({"origin":"https://chatgpt.com", "path":format!("/c/{TEST_REMOTE}"), "href":format!("https://chatgpt.com/c/{TEST_REMOTE}")})
                    } else {
                        json!({"origin":"https://chatgpt.com", "scope":"a".repeat(64)})
                    };
                    json!({"result":{"value":value}})
                }
                "browser_cdp" => json!({}),
                _ => panic!("unexpected fake browser operation: {tool}"),
            };
            Ok(result)
        }
    }

    #[tokio::test]
    async fn stop_uses_sending_anchor_once_with_two_targets() {
        let home = tempfile::tempdir().unwrap();
        let browser = Arc::new(StopBrowser::default());
        let config = Config {
            provider: Provider::ChatGpt,
            identity: crate::adapters::cdp::CdpTargetIdentity {
                node_id: "node".into(),
                instance_id: "instance".into(),
                browser_context_id: "fixture".into(),
                target_id: "bezbrowser-anchor".into(),
            },
            endpoint: "https://chatgpt.com".into(),
            scope: "a".repeat(64),
            origin_port: None,
            extension: None,
            browser_id: Some("fixture".into()),
            bezbrowser_namespace: Some("fixture".into()),
            bezbrowser_legacy_namespace: None,
            bezbrowser: Some(browser.clone()),
            home: home.path().into(),
            cwd: home.path().into(),
        };
        let mut sessions = Sessions::open(&config).await.unwrap();
        let id = sessions.drafts.create("fixture").unwrap().id;
        sessions.drafts.begin(&id).unwrap();
        sessions
            .drafts
            .bind(&id, TEST_REMOTE, "input", "bezbrowser-tab-2")
            .unwrap();
        assert!(sessions.cancel(&config, &id, "input").await.unwrap());
        browser.uncertain.store(true, Ordering::SeqCst);
        assert!(sessions.cancel(&config, &id, "input").await.is_err());
        let calls = browser.calls.lock().unwrap();
        let stops: Vec<_> = calls
            .iter()
            .filter(|(tool, args)| {
                tool == "browser_cdp"
                    && args["params"]["expression"]
                        .as_str()
                        .is_some_and(|s| s.contains("herder.chatgpt.cancel"))
            })
            .map(|(_, args)| args["tabId"].as_u64().unwrap())
            .collect();
        assert_eq!(
            stops,
            [1, 1],
            "each stop must target the sending tab exactly once"
        );
        assert!(
            !calls
                .iter()
                .any(|(tool, args)| tool == "browser_tab_claim" && args["tabId"] == 2)
        );
    }

    #[test]
    fn chatgpt_recovery_accepts_all_provider_draft_id_forms() {
        let suffix = "11111111-1111-4111-8111-111111111111";
        for id in [
            format!("chatgpt::draft%3A{suffix}"),
            format!("draft:{suffix}"),
            format!("chatgpt::draft:{suffix}"),
        ] {
            assert!(matches!(
                Provider::ChatGpt.parse_id(&id).unwrap(),
                SessionId::Draft(key) if key == format!("draft:{suffix}")
            ));
        }
    }

    #[test]
    fn chatgpt_recovery_without_an_attempt_is_empty() {
        let draft = Draft {
            id: "draft:11111111-1111-4111-8111-111111111111".into(),
            title: "test".into(),
            state: DraftState::Uncertain,
            remote_id: None,
            target_id: None,
            first_message: None,
            zai_attempt: None,
            chatgpt_attempt: None,
        };
        assert!(Sessions::recovery_attempt(&draft, "input").is_none());
    }

    #[test]
    fn chatgpt_recovery_requires_the_exact_attempt_input() {
        let draft = Draft {
            id: "draft:11111111-1111-4111-8111-111111111111".into(),
            title: "test".into(),
            state: DraftState::Uncertain,
            remote_id: None,
            target_id: None,
            first_message: None,
            zai_attempt: None,
            chatgpt_attempt: Some(ChatGptAttempt {
                input: "input-1".into(),
                text: "same text".into(),
                ticket: Some("ticket-1".into()),
                remote: Some("11111111-1111-4111-8111-111111111111".into()),
                target: "bezbrowser-tab-1".into(),
                boundary: vec!["before-message".into()],
                binding: "a".repeat(64),
            }),
        };
        assert!(Sessions::recovery_attempt(&draft, "input-1").is_some());
        assert!(Sessions::recovery_attempt(&draft, "input-2").is_none());
    }

    #[test]
    fn chatgpt_recovery_keeps_target_and_witness_ticket_without_a_route() {
        let draft = Draft {
            id: "draft:11111111-1111-4111-8111-111111111111".into(),
            title: "late route".into(),
            state: DraftState::Uncertain,
            remote_id: None,
            target_id: None,
            first_message: None,
            zai_attempt: None,
            chatgpt_attempt: Some(ChatGptAttempt {
                input: "input-1".into(),
                text: "same text".into(),
                ticket: Some("ticket-1".into()),
                remote: None,
                target: "bezbrowser-tab-1".into(),
                boundary: vec![],
                binding: "a".repeat(64),
            }),
        };
        let attempt = Sessions::recovery_attempt(&draft, "input-1").unwrap();
        assert_eq!(attempt.target, "bezbrowser-tab-1");
        assert_eq!(attempt.ticket.as_deref(), Some("ticket-1"));
        assert_eq!(attempt.remote, None);
    }

    #[test]
    fn chatgpt_recovery_rejects_historical_duplicate_by_boundary() {
        let rows = json!([
            {"id":"old","role":"user","text":"same"},
            {"id":"assistant","role":"assistant","text":"answer"},
            {"id":"new","role":"user","text":"same"}
        ]);
        assert_eq!(
            Sessions::exact_chatgpt_row(&rows, "same", &["old".into()]).unwrap()["id"],
            "new"
        );
        assert!(
            Sessions::exact_chatgpt_row(
                &json!([{"id":"old","role":"user","text":"same"}]),
                "same",
                &["old".into()]
            )
            .is_none()
        );
    }

    #[test]
    fn chatgpt_recovery_keeps_polling_after_a_stale_successful_read() {
        let boundary = vec!["old".into()];
        let stale = json!([{"id":"old","role":"user","text":"same"}]);
        let present = json!([
            {"id":"old","role":"user","text":"same"},
            {"id":"new","role":"user","text":"same"}
        ]);
        assert!(Sessions::exact_chatgpt_row(&stale, "same", &boundary).is_none());
        assert_eq!(
            Sessions::exact_chatgpt_row(&present, "same", &boundary).unwrap()["id"],
            "new"
        );
    }

    #[test]
    fn chatgpt_recovery_normalizes_readback_and_accepts_image_only_rows() {
        let boundary = Vec::new();
        let rows = json!([
            {"id":"text","role":"user","text":"  same  "},
            {"id":"image","role":"user","text":"[Изображение]",
             "attachments":[{"id":"file","image":true}]}
        ]);
        assert_eq!(
            Sessions::exact_chatgpt_row(&rows, "same\n", &boundary).unwrap()["id"],
            "text"
        );
        assert_eq!(
            Sessions::exact_chatgpt_row(&rows, "", &boundary).unwrap()["id"],
            "image"
        );
    }

    #[test]
    fn unknown_cleanup_closes_chatgpt_but_keeps_zai_target() {
        assert!(should_close_unknown_target(Provider::ChatGpt));
        assert!(!should_close_unknown_target(Provider::Zai));
    }

    #[test]
    fn uncertain_first_send_releases_the_previous_writer_before_replacement() {
        let source = include_str!("sessions.rs");
        assert!(source.contains(
            "timeout_at(deadline + CLEANUP_BUDGET, self.release_writer()).await;\n                    self.writer = Some((remote, fresh));"
        ));
    }

    #[test]
    fn message_reads_follow_the_bound_writer_route() {
        assert!(writer_owns_route(Some("chat"), "chat"));
        assert!(!writer_owns_route(Some("other"), "chat"));
        assert!(!writer_owns_route(None, "chat"));
    }
    #[derive(Default)]
    struct ReleaseGate {
        entered: tokio::sync::Notify,
        armed: AtomicBool,
        released: Mutex<bool>,
        release: std::sync::Condvar,
    }

    impl ReleaseGate {
        fn hold(&self) {
            if !self.armed.load(Ordering::SeqCst) { return; }
            self.entered.notify_one();
            let mut released=self.released.lock().unwrap();
            while !*released { released=self.release.wait(released).unwrap(); }
        }

        fn open(&self) {
            *self.released.lock().unwrap()=true;
            self.release.notify_all();
        }
    }

    fn writer_activity_browser(
        activities: &[&'static str],
        matched: bool,
        anchor_activity_error: bool,
        release_gate: Option<Arc<ReleaseGate>>,
    ) -> Arc<ActivityBrowser> {
        Arc::new(ActivityBrowser {
            calls: Mutex::new(Vec::new()),
            activities: Mutex::new(activities.iter().copied().collect()),
            available:true, matched, parallel_calls:true, hint_tab:2,
            next_tab:std::sync::atomic::AtomicU64::new(1),
            anchor_activity_error, release_gate,
        })
    }

    #[tokio::test(flavor = "current_thread")]
    async fn retired_hint_release_does_not_hold_native_activity_and_close_is_bounded() {
        let home=tempfile::tempdir().unwrap();
        let gate=Arc::new(ReleaseGate::default());
        let browser=writer_activity_browser(&["busy","busy"],false,false,Some(gate.clone()));
        let config=activity_config(home.path(),browser.clone());
        let mut sessions=Sessions::open(&config).await.unwrap();
        let writer=crate::adapters::browser::tab_open::open(&config, crate::adapters::browser::tab_choice::Intent::Fresh).await.unwrap();
        sessions.writer=Some((TEST_REMOTE.into(),writer));
        let first=sessions.activity(&config,TEST_REMOTE,None).await.unwrap();
        sessions.answer_ready.as_mut().unwrap().active.as_mut().unwrap().refresh(true).await;
        sessions.release_writer().await;
        gate.armed.store(true,Ordering::SeqCst);

        let foreground=tokio::spawn(async move {
            let observed=sessions.activity(&config,TEST_REMOTE,None).await;
            (sessions,observed)
        });
        let entered=tokio::time::timeout(Duration::from_secs(5),gate.entered.notified()).await.is_ok();
        // On this current-thread test runtime, a release spawned by the query
        // cannot enter until that query has returned from its non-yielding tail.
        let returned_before_release=foreground.is_finished();
        if !returned_before_release { gate.open(); }
        let (mut sessions,observed)=foreground.await.unwrap();
        let tracked=sessions.retired_releases.len();
        let bounded=sessions.wait_retired_releases(Instant::now()).await.is_err();
        // Release the private fake even on the old, blocking production path.
        gate.open();
        let drained=sessions.wait_retired_releases(Instant::now()+Duration::from_secs(5)).await;
        sessions.prepare_close().await.unwrap();
        sessions.close().await;
        assert_eq!(first,BrowserActivity::Busy);
        assert_eq!(observed.unwrap(),BrowserActivity::Busy);
        assert!(entered);
        assert!(returned_before_release,"native activity must return while the old tab release is held");
        assert_eq!(tracked,1);
        assert!(bounded,"explicit close must retain a still-running release after its budget");
        assert!(drained.is_ok());
        assert_eq!(browser.calls.lock().unwrap().iter().filter(|(tool,args)|tool=="browser_tab_release"&&args["tabId"]==2).count(),1);
    }

    #[tokio::test]
    async fn failed_optional_recheck_keeps_the_same_writer_for_the_next_request() {
        let home=tempfile::tempdir().unwrap();
        let browser=writer_activity_browser(&["busy","busy","fixture_error","busy"],true,true,None);
        let config=activity_config(home.path(),browser.clone());
        let mut sessions=Sessions::open(&config).await.unwrap();
        let writer=crate::adapters::browser::tab_open::open(&config, crate::adapters::browser::tab_choice::Intent::Fresh).await.unwrap();
        let target=writer.target().to_owned();
        sessions.writer=Some((TEST_REMOTE.into(),writer));
        let first=sessions.activity(&config,TEST_REMOTE,None).await;
        sessions.answer_ready.as_mut().unwrap().active.as_mut().unwrap().refresh(true).await;
        let second=sessions.activity(&config,TEST_REMOTE,None).await;
        let retained=sessions.writer.as_ref().is_some_and(|(route,page)|route==TEST_REMOTE&&page.target()==target.as_str());
        let third=sessions.activity(&config,TEST_REMOTE,None).await;
        let native_tabs=browser.calls.lock().unwrap().iter().filter(|(_,args)|args["params"]["expression"].as_str()
            .is_some_and(|expression|expression.contains("herder.chatgpt.activity")))
            .map(|(_,args)|args["tabId"].clone()).collect::<Vec<_>>();
        if let Some(active)=sessions.answer_ready.as_mut().and_then(|hint|hint.active.as_mut()) {
            active.refresh(true).await;
        }
        sessions.prepare_close().await.unwrap();
        sessions.close().await;
        assert!(matches!(first,Ok(BrowserActivity::Busy)));
        assert!(matches!(second,Ok(BrowserActivity::Busy)));
        assert!(retained,"an optional read error cannot evict the successful writer");
        assert!(matches!(third,Ok(BrowserActivity::Busy)));
        assert_eq!(native_tabs,vec![json!(2),json!(2),json!(2),json!(2)]);
    }
}
