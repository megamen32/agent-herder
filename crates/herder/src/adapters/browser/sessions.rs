use super::{
    BrowserActivity, BrowserAttachment, BrowserSubmitError, Config, Provider, RecoveryInput,
    drafts::{ChatGptAttempt, Draft, DraftState, DraftStore},
    port::Page,
    protocol::RpcError,
    valid_route,
};
use serde_json::{Value, json};
use std::collections::HashSet;
use tokio::time::{Duration, Instant, sleep, timeout_at};

// Leave time for target cleanup and for the reply to cross the owner RPC boundary.
const CLEANUP_BUDGET: Duration = Duration::from_secs(10);
// Closing the sending tab, loading a fresh home page and letting the site
// persist the cleared draft.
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

fn stored_error(error: std::io::Error) -> RpcError {
    match error.kind() {
        std::io::ErrorKind::NotFound => RpcError::Missing,
        _ => RpcError::Unavailable,
    }
}

/// One persistent read connection and at most one additional write connection.
/// Created conversations retain their native route in the existing draft store.
pub(super) struct Sessions {
    anchor: Page,
    writer: Option<(String, Page)>,
    drafts: DraftStore,
}

impl Sessions {
    pub(super) async fn open(config: &Config) -> Result<Self, RpcError> {
        let anchor = Page::anchor(config).await?;
        let drafts = DraftStore::new(
            &config.home,
            config.provider.name(),
            &config.scope,
            config
                .bezbrowser_namespace
                .as_deref()
                .unwrap_or(&config.endpoint),
            &config.identity.node_id,
            &config.identity.instance_id,
            &config.identity.browser_context_id,
        );
        let drafts = if let Some(legacy_endpoint) = config.bezbrowser_legacy_namespace.as_deref() {
            let legacy_binding = DraftStore::target_binding(
                config.provider.name(),
                &config.scope,
                legacy_endpoint,
                &config.identity.node_id,
                &config.identity.instance_id,
                &config.identity.browser_context_id,
            );
            drafts.with_legacy_target_binding(&legacy_binding)
        } else {
            drafts
        };
        Ok(Self {
            anchor,
            drafts,
            writer: None,
        })
    }

    pub(super) async fn close(self) {
        if let Some((_, page)) = self.writer {
            page.release().await;
        }
        self.anchor.close_created().await;
    }

    async fn release_writer(&mut self) {
        if let Some((_, page)) = self.writer.take() {
            page.release().await;
        }
    }

    pub(super) async fn create(&mut self, config: &Config, title: &str) -> Result<Value, RpcError> {
        self.anchor.verify_scope(config).await?;
        let draft = self.drafts.create(title).map_err(stored_error)?;
        Ok(session(
            config,
            &config.provider.public_draft(&draft),
            &draft.title,
            BrowserActivity::Idle,
            None,
        ))
    }

    pub(super) async fn list(&mut self, config: &Config, limit: usize) -> Result<Value, RpcError> {
        let native = self.anchor.list(limit).await?;
        let drafts = self.drafts.list().map_err(stored_error)?;
        let bound: HashSet<_> = drafts
            .iter()
            .filter_map(|d| d.remote_id.as_deref())
            .collect();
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
        if config.provider == Provider::ChatGpt
            && let Some((route, page)) = &mut self.writer
            && route == id
        {
            match page.on_route(config.provider, id).await {
                Ok(true) => {}
                Ok(false) | Err(RpcError::Unavailable) => self.release_writer().await,
                Err(error) => return Err(error),
            }
        }
        if let Some((route, page)) = &mut self.writer
            && route == id
        {
            match page.activity(id).await {
                Err(RpcError::Unavailable) => self.release_writer().await,
                result => return result,
            }
        }
        // A new owner process starts with an off-screen anchor. Its inventory
        // can be rate-limited even while this session's saved tab is healthy.
        if config.provider == Provider::ChatGpt
            && let Some(observed) = self.saved_activity(config, id, target).await?
        {
            return Ok(observed);
        }
        let status = self.anchor.activity(id).await?;
        if status == BrowserActivity::Unknown
            && config.provider != Provider::ChatGpt
            && let Some(observed) = self.saved_activity(config, id, target).await?
        {
            return Ok(observed);
        }
        Ok(status)
    }

    async fn saved_activity(
        &mut self,
        config: &Config,
        id: &str,
        target: Option<&str>,
    ) -> Result<Option<BrowserActivity>, RpcError> {
        let Some(target) = target.filter(|t| *t != self.anchor.target()) else {
            return Ok(None);
        };
        let mut page = match Page::attach(config, target).await {
            Ok(page) => page,
            Err(RpcError::Identity) if config.provider == Provider::ChatGpt => {
                return Err(RpcError::Identity);
            }
            Err(_) => return Ok(None),
        };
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
                Ok(Some(observed))
            }
            Ok(false) => {
                page.release().await;
                Ok(None)
            }
            Err(error) => {
                page.release().await;
                Err(error)
            }
        }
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
                    Some(remote) => {
                        let observed = self
                            .activity(config, remote, draft.target_id.as_deref())
                            .await?;
                        if observed == BrowserActivity::Unknown
                            && config.provider == Provider::ChatGpt
                            && draft.state == DraftState::Admitted
                        {
                            self.reopen_for_activity(
                                config,
                                &key,
                                remote,
                                draft.target_id.as_deref(),
                            )
                            .await
                        } else {
                            observed
                        }
                    }
                    None => local_activity(&draft),
                };
                Ok(session(
                    config,
                    id,
                    &draft.title,
                    activity,
                    draft.remote_id.as_deref(),
                ))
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
        let target = attempt.target.clone();
        let mut remote = attempt.remote.clone();
        timeout_at(deadline + CLEANUP_BUDGET, async {
            for _ in 0..60 {
                if Instant::now() >= deadline {
                    break;
                }
                if remote.is_none()
                    && let Some(ticket) = attempt.ticket.as_deref()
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
                        self.chatgpt_attempt_messages(config, route, id, &target),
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
        target: &str,
    ) -> Result<Value, RpcError> {
        if let Some((route, page)) = self.writer.as_mut()
            && route == remote
            && page.target() == target
            && page.on_route(config.provider, remote).await?
        {
            return page.messages(remote, id, 200).await;
        }
        let mut page = Page::attach(config, target).await?;
        let result = match page.on_route(config.provider, remote).await {
            Ok(true) => page.messages(remote, id, 200).await,
            Ok(false) => Err(RpcError::Identity),
            Err(error) => Err(error),
        };
        page.release().await;
        result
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

    /// The chat's Herder tab is gone (closed by a person or by cleanup), and the
    /// conversation API alone does not say whether a turn runs. Reopen the chat
    /// in a Herder tab, read its activity there, and remember the tab so later
    /// owner processes find it.
    async fn reopen_for_activity(
        &mut self,
        config: &Config,
        key: &str,
        remote: &str,
        stored: Option<&str>,
    ) -> BrowserActivity {
        let anchor = self.anchor.target().to_owned();
        let (target, activity) = match self.writer_for(config, remote, None).await {
            Ok(page) => {
                let target = page.target().to_owned();
                let activity = page
                    .activity(remote)
                    .await
                    .unwrap_or(BrowserActivity::Unknown);
                (target, activity)
            }
            Err(_) => return BrowserActivity::Unknown,
        };
        if target != anchor
            && let Some(expected) = stored
        {
            let _ = self.drafts.retarget(key, expected, &target);
        }
        activity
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
                let mut fresh = Page::create(config).await?;
                if let Err(error) = fresh.open_conversation(remote).await {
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
        // A reserved draft stays uncertain across a crash or a missing receipt.
        self.drafts.begin(key).map_err(|_| Unknown)?;
        let mut fresh = match Page::create(config).await {
            Ok(page) => page,
            Err(_) => {
                self.drafts.reset(key).map_err(|_| Unknown)?;
                return Err(BrowserSubmitError::refused("browser_page_create"));
            }
        };
        let target = fresh.target().to_owned();
        // Set only after the attempt is durably armed; a later read error must
        // never be mistaken for "nothing could have been sent".
        let armed = std::cell::Cell::new(false);
        let submitted = match &mut fresh {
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
                page.submit_first(text, files, input, |boundary, ticket| {
                    self.drafts
                        .arm_chatgpt(key, input, text, ticket, &target, boundary.to_vec())
                        .inspect(|_| {
                            armed.set(true);
                        })
                        .map_err(|_| BrowserSubmitError::refused("browser_attempt_persistence"))
                }),
            )
            .await
            // A deadline that expires before the attempt was armed cannot have
            // typed or clicked anything: keep the draft retryable.
            .unwrap_or_else(|_| {
                if armed.get() {
                    Err(Unknown)
                } else {
                    Err(BrowserSubmitError::refused("browser_deadline_before_arm"))
                }
            }),
        };
        match submitted {
            Ok((remote, message)) if valid_route(&remote) && super::valid_label(&message) => {
                self.drafts
                    .bind(key, &remote, &message, fresh.target())
                    .map_err(|_| Unknown)?;
                self.release_writer().await;
                if config.provider == Provider::ChatGpt {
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
                        let _ = timeout_at(
                            reopen,
                            tokio::task::spawn_blocking(move || {
                                drafts.retarget(&key, &expected, &reopened_target)
                            }),
                        )
                        .await;
                    }
                } else {
                    self.writer = Some((remote, fresh));
                }
                Ok(message)
            }
            Err(error @ (BeforeSend | BrowserSubmitError::BeforeSendReason(_))) => {
                fresh.close_created().await;
                self.drafts.reset(key).map_err(|_| Unknown)?;
                if should_clear_home_draft(config.provider, armed.get()) {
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
        use BrowserSubmitError::Unknown;
        let deadline = poll_deadline();
        if recovery.is_some() && !config.provider.supports_guarded_recovery() {
            return Err(BrowserSubmitError::refused("browser_recovery_unsupported"));
        }
        let session = config
            .provider
            .parse_id(id)
            .map_err(|_| BrowserSubmitError::refused("browser_session_invalid"))?;
        self.anchor
            .verify_scope(config)
            .await
            .map_err(|error| match error {
                RpcError::Identity => BrowserSubmitError::refused("browser_scope_mismatch"),
                _ => BrowserSubmitError::refused("browser_scope_unavailable"),
            })?;
        let draft;
        let (remote, target) = match session {
            SessionId::Remote(remote) => (remote, None),
            SessionId::Draft(key) => {
                draft = self
                    .drafts
                    .get(&key)
                    .map_err(|_| BrowserSubmitError::refused("browser_draft_unavailable"))?;
                match (&draft.state, draft.remote_id.as_deref()) {
                    (DraftState::Pending, None) if recovery.is_none() => {
                        return self.first(config, deadline, &key, input, text, files).await;
                    }
                    (DraftState::Admitted, Some(remote)) => (remote, draft.target_id.as_deref()),
                    _ if recovery.is_some() => {
                        return Err(BrowserSubmitError::refused("browser_recovery_draft"));
                    }
                    _ => return Err(Unknown),
                }
            }
        };
        let writer =
            self.writer_for(config, remote, target)
                .await
                .map_err(|error| match error {
                    RpcError::Refused(reason) => BrowserSubmitError::BeforeSendReason(reason),
                    _ => BrowserSubmitError::refused("browser_writer_unavailable"),
                })?;
        let (confirmed, message) = writer
            .submit(Some(remote), text, files, recovery, input)
            .await?;
        if confirmed != remote || !super::valid_label(&message) {
            return Err(Unknown);
        }
        Ok(message)
    }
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
        let _ = timeout_at(clear, page.clear_home_draft(text)).await;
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

    #[derive(Default)]
    struct StopBrowser {
        calls: Mutex<Vec<(String, Value)>>,
        uncertain: AtomicBool,
    }

    impl BrowserMcp for StopBrowser {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            self.calls.lock().unwrap().push((tool.into(), args.clone()));
            let result = match tool {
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

    struct ActivityBrowser {
        calls: Mutex<Vec<(String, Value)>>,
        activity: &'static str,
        wrong_route: bool,
        wrong_scope: bool,
    }

    impl BrowserMcp for ActivityBrowser {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            self.calls.lock().unwrap().push((tool.into(), args.clone()));
            let result = match tool {
                "browser_tabs" if args["action"] == "create" => json!({
                    "tab": {"tabId": 1}, "lease": {"leaseId": "activity-anchor"}
                }),
                "browser_tab_claim" if args["tabId"] == 2 => {
                    json!({"lease": {"leaseId": "activity-writer"}})
                }
                "browser_tab_release" => Value::Null,
                "browser_cdp" if args["method"] == "Runtime.evaluate" => {
                    let expression = args["params"]["expression"].as_str().unwrap();
                    let tab = args["tabId"].as_u64().unwrap();
                    let scope = if tab == 2 && self.wrong_scope {
                        "b".repeat(64)
                    } else {
                        "a".repeat(64)
                    };
                    let value = if expression.contains("herder.chatgpt.activity") {
                        if tab == 1 {
                            json!({"origin":"https://chatgpt.com","scope":scope,
                                "error":"provider","status":429})
                        } else {
                            json!({"origin":"https://chatgpt.com","scope":scope,
                                "value":{"id":TEST_REMOTE,"activity":self.activity}})
                        }
                    } else if expression.contains("location.pathname") {
                        let path = if tab == 2 && !self.wrong_route {
                            format!("/c/{TEST_REMOTE}")
                        } else {
                            "/".to_owned()
                        };
                        json!({"origin":"https://chatgpt.com","path":path,
                            "href":format!("https://chatgpt.com{path}")})
                    } else {
                        json!({"origin":"https://chatgpt.com","scope":scope})
                    };
                    json!({"result":{"value":value}})
                }
                "browser_cdp" => json!({}),
                _ => panic!("unexpected activity fixture operation: {tool}"),
            };
            Ok(result)
        }
    }

    fn activity_config(home: &std::path::Path, browser: Arc<ActivityBrowser>) -> Config {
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
            bezbrowser_namespace: None,
            bezbrowser_legacy_namespace: None,
            bezbrowser: Some(browser),
            home: home.into(),
            cwd: home.into(),
        }
    }

    #[tokio::test]
    async fn chatgpt_activity_uses_saved_owned_writer_before_failing_anchor_inventory() {
        for (activity, expected) in [("idle", "idle"), ("busy", "running")] {
            let home = tempfile::tempdir().unwrap();
            let browser = Arc::new(ActivityBrowser {
                calls: Mutex::new(Vec::new()),
                activity,
                wrong_route: false,
                wrong_scope: false,
            });
            let config = activity_config(home.path(), browser.clone());
            let mut sessions = Sessions::open(&config).await.unwrap();
            let id = sessions.drafts.create("activity").unwrap().id;
            sessions.drafts.begin(&id).unwrap();
            sessions
                .drafts
                .bind(&id, TEST_REMOTE, "input", "bezbrowser-tab-2")
                .unwrap();
            for _ in 0..2 {
                assert_eq!(
                    sessions.get(&config, &id).await.unwrap()["status"],
                    expected
                );
            }
            let calls = browser.calls.lock().unwrap();
            let activity_tabs: Vec<_> = calls
                .iter()
                .filter_map(|(tool, args)| {
                    (tool == "browser_cdp"
                        && args["params"]["expression"]
                            .as_str()
                            .is_some_and(|s| s.contains("herder.chatgpt.activity")))
                    .then(|| args["tabId"].as_u64().unwrap())
                })
                .collect();
            assert_eq!(activity_tabs, [2, 2]);
            assert_eq!(
                calls
                    .iter()
                    .filter(|(tool, _)| tool == "browser_tab_claim")
                    .count(),
                1
            );
            assert_eq!(
                calls
                    .iter()
                    .filter(|(tool, _)| tool == "browser_tabs")
                    .count(),
                1
            );
        }
    }

    #[tokio::test]
    async fn chatgpt_activity_rechecks_cached_writer_route_before_reading_activity() {
        let home = tempfile::tempdir().unwrap();
        let browser = Arc::new(ActivityBrowser {
            calls: Mutex::new(Vec::new()),
            activity: "idle",
            wrong_route: true,
            wrong_scope: false,
        });
        let config = activity_config(home.path(), browser.clone());
        let mut sessions = Sessions::open(&config).await.unwrap();
        let stale = Page::attach(&config, "bezbrowser-tab-2").await.unwrap();
        sessions.writer = Some((TEST_REMOTE.into(), stale));
        assert!(matches!(
            sessions.activity(&config, TEST_REMOTE, None).await,
            Err(RpcError::Unavailable)
        ));
        assert!(sessions.writer.is_none());
        let calls = browser.calls.lock().unwrap();
        assert!(!calls.iter().any(|(tool, args)| {
            tool == "browser_cdp"
                && args["tabId"] == 2
                && args["params"]["expression"]
                    .as_str()
                    .is_some_and(|s| s.contains("herder.chatgpt.activity"))
        }));
        assert!(
            calls
                .iter()
                .any(|(tool, args)| { tool == "browser_tab_release" && args["tabId"] == 2 })
        );
    }

    #[tokio::test]
    async fn chatgpt_activity_rejects_saved_writer_scope_and_route_changes() {
        for wrong_scope in [true, false] {
            let home = tempfile::tempdir().unwrap();
            let browser = Arc::new(ActivityBrowser {
                calls: Mutex::new(Vec::new()),
                activity: "idle",
                wrong_route: !wrong_scope,
                wrong_scope,
            });
            let config = activity_config(home.path(), browser.clone());
            let mut sessions = Sessions::open(&config).await.unwrap();
            let result = sessions
                .activity(&config, TEST_REMOTE, Some("bezbrowser-tab-2"))
                .await;
            if wrong_scope {
                assert!(matches!(result, Err(RpcError::Identity)));
            } else {
                assert!(matches!(result, Err(RpcError::Unavailable)));
            }
            let calls = browser.calls.lock().unwrap();
            assert!(!calls.iter().any(|(tool, args)| {
                tool == "browser_cdp"
                    && args["tabId"] == 2
                    && args["params"]["expression"]
                        .as_str()
                        .is_some_and(|s| s.contains("herder.chatgpt.activity"))
            }));
            assert_eq!(
                calls
                    .iter()
                    .filter(|(tool, _)| tool == "browser_tabs")
                    .count(),
                1
            );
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
            bezbrowser_namespace: None,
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
}
