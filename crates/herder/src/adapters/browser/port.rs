pub(super) use super::message_values::chatgpt_values;
use super::message_values::message;
use super::{
    BrowserActivity, BrowserAttachment, BrowserSubmitError, Config, Provider,
    RecoveryInput, page::PageConnection, protocol::RpcError,
};
use crate::adapters::{
    chatgpt::{ChatGptReadError, ChatGptReader},
    deepseek::{DeepSeekReadError, DeepSeekReader, Role as DeepSeekRole},
    zai::{Role as ZaiRole, ZaiReadError, ZaiReader},
};
use serde_json::{Value, json};

pub(super) enum Page {
    ChatGpt(ChatGptReader),
    DeepSeek(DeepSeekReader),
    Zai(ZaiReader),
}

#[test]
fn cold_account_limit_still_uses_the_not_submitted_refusal() {
    assert_eq!(RpcError::from(ChatGptReadError::ProviderStatus(429)), RpcError::Unavailable);
}

impl From<ChatGptReadError> for RpcError {
    fn from(value: ChatGptReadError) -> Self {
        match value {
            ChatGptReadError::ProviderStatus(404) => Self::Missing,
            ChatGptReadError::AccountMismatch | ChatGptReadError::WrongOrigin => Self::Identity,
            _ => Self::Unavailable,
        }
    }
}

/// A read's failure names who stopped it. Keep the generic conversion for
/// create/send preflight, where an unavailable page means no send was made.
fn chatgpt_read_error(error: ChatGptReadError) -> RpcError {
    match error {
        ChatGptReadError::ProviderStatus(429) => RpcError::RateLimited(None),
        ChatGptReadError::RateLimited(ms) => RpcError::RateLimited(Some(ms)),
        ChatGptReadError::Cdp(crate::adapters::cdp::CdpError::RateLimited { retry_after_ms }) => {
            RpcError::Paused("local_read_pause", retry_after_ms)
        }
        other => RpcError::from(other),
    }
}

#[test]
fn the_read_error_keeps_the_source_and_the_reported_delay() {
    use crate::adapters::cdp::CdpError;
    for (error, expected) in [
        (ChatGptReadError::ProviderStatus(429), RpcError::RateLimited(None)),
        (ChatGptReadError::RateLimited(9000), RpcError::RateLimited(Some(9000))),
        (ChatGptReadError::Cdp(CdpError::RateLimited { retry_after_ms: 7250 }), RpcError::Paused("local_read_pause", 7250)),
        (ChatGptReadError::ProviderStatus(404), RpcError::Missing),
    ] {
        assert_eq!(chatgpt_read_error(error), expected);
    }
}

impl From<ZaiReadError> for RpcError {
    fn from(value: ZaiReadError) -> Self {
        match value {
            ZaiReadError::ProviderStatus(404) => Self::Missing,
            ZaiReadError::AccountMismatch | ZaiReadError::WrongOrigin => Self::Identity,
            _ => Self::Unavailable,
        }
    }
}

impl From<DeepSeekReadError> for RpcError {
    fn from(value: DeepSeekReadError) -> Self {
        match value {
            DeepSeekReadError::AccountMismatch | DeepSeekReadError::WrongOrigin => Self::Identity,
            DeepSeekReadError::Paused(reason, ms) => Self::Paused(reason, ms),
            _ => Self::Unavailable,
        }
    }
}

/// This proof belongs to a ChatGPT tab open, not to an arbitrary page error.
fn tab_claim_error(error: crate::adapters::cdp::CdpError, new_chatgpt_tab: bool) -> (RpcError, Option<&'static str>) {
    use crate::adapters::cdp::CdpError;
    match error {
        CdpError::TabLimitReached if new_chatgpt_tab => (RpcError::TabLimit([0; 8]), None),
        CdpError::InvalidIdentity => (RpcError::Missing, Some("tab_identity_failed")),
        _ => (RpcError::Unavailable, Some("tab_claim_failed")),
    }
}

#[test]
fn tab_limit_only_proves_the_chatgpt_open_was_refused() {
    use crate::adapters::cdp::CdpError;
    for (error, create, expected) in [
        (CdpError::TabLimitReached, true, (RpcError::TabLimit([0; 8]), None)),
        (CdpError::TabLimitReached, false, (RpcError::Unavailable, Some("tab_claim_failed"))),
        (CdpError::Protocol, true, (RpcError::Unavailable, Some("tab_claim_failed"))),
        (CdpError::OutcomeUnknown { request_id: 0 }, true, (RpcError::Unavailable, Some("tab_claim_failed"))),
        (CdpError::InvalidIdentity, true, (RpcError::Missing, Some("tab_identity_failed"))),
    ] {
        assert_eq!(tab_claim_error(error, create), expected);
    }
}

impl Page {
    pub(super) async fn anchor(config: &Config) -> Result<Self, RpcError> {
        match &config.extension {
            Some(link) => Ok(Self::from_connection(
                config,
                PageConnection::anchor(link.clone(), config.identity.clone()),
                false,
            )),
            None if config.bezbrowser.is_some() && matches!(config.provider, Provider::ChatGpt) => super::tab_open::open(config, super::tab_choice::Intent::Anchor).await,
            None if config.bezbrowser.is_some() => Self::verified_bezbrowser(config, None).await,
            None => Self::attach(config, &config.identity.target_id).await,
        }
    }

    pub(super) fn from_connection(config: &Config, transport: PageConnection, created: bool) -> Self {
        let scope = &config.scope;
        match config.provider {
            Provider::ChatGpt => {
                Self::ChatGpt(ChatGptReader::from_connection(transport, scope, created))
            }
            Provider::DeepSeek => {
                Self::DeepSeek(DeepSeekReader::from_connection(transport, scope, created))
            }
            Provider::Zai => Self::Zai(ZaiReader::from_extension(transport, scope, created)),
        }
    }

    pub(super) async fn verified_bezbrowser(config: &Config, target: Option<&str>) -> Result<Self, RpcError> {
        Self::verified_bezbrowser_owner(config, target, None, None).await
    }
    pub(super) async fn verified_bezbrowser_owner(config: &Config, target: Option<&str>, owner: Option<&str>, expected: Option<Value>) -> Result<Self, RpcError> {
        // One claim per gone tab per runner life, checked here for every path (attach, exact open, hold, sweep): no bridge call, no log.
        if let Some(target) = target && super::dead_targets::is_dead(target) { super::cause::note("tab_claim_failed"); return Err(RpcError::Unavailable); }
        let mcp = config.bezbrowser.clone().ok_or(RpcError::Unavailable)?;
        let browser_id = config.browser_id.clone().ok_or(RpcError::Unavailable)?;
        let connection = PageConnection::claim_bezbrowser(
            mcp,
            browser_id,
            config.identity.clone(),
            target,
            config.provider.origin(),
            owner, expected,
        )
        .await
        .map_err(|error| {
            crate::adapters::chatgpt::diag_emit(&format!("chatgpt tab claim failed target={} error={error:?}", target.unwrap_or("new")));
            // The bridge says the tab is gone: the chat bound to it is not tried against it again.
            if let (Some(target), crate::adapters::cdp::CdpError::TabNotFound) = (target, &error) { super::dead_targets::mark(target); }
            error
        })
        .map_err(|error| {
            let (error, cause) = tab_claim_error(error, config.provider == Provider::ChatGpt && target.is_none());
            if let Some(cause) = cause { super::cause::note(cause); }
            error
        })?;
        let created = connection.owns_target(); let mut page = Self::from_connection(config, connection, created);
        if let Err(error) = page.verify_scope(config).await {
            if !created {
                page.release().await;
            } else {
                page.close_created().await;
            }
            return Err(error);
        }
        Ok(page)
    }

    async fn verified_extension(
        config: &Config,
        link: &super::extension::ExtensionLink,
        target: Option<&str>,
    ) -> Result<Self, RpcError> {
        let connection = PageConnection::claim(link.clone(), config.identity.clone(), target)
            .await
            .map_err(|_| RpcError::Unavailable)?;
        let mut page = Self::from_connection(config, connection, target.is_none());
        if let Err(error) = page.verify_scope(config).await {
            page.close_created().await;
            return Err(error);
        }
        Ok(page)
    }

    pub(super) async fn attach(config: &Config, target: &str) -> Result<Self, RpcError> {
        if let Some(link) = &config.extension {
            return Self::verified_extension(config, link, Some(target)).await;
        }
        if config.bezbrowser.is_some() {
            // A tab found by its id that herder's record names is ours (a restored chat, a read tab): its script outlives the lease.
            let ours = target.strip_prefix("bezbrowser-tab-").and_then(|tab| tab.parse::<u64>().ok())
                .is_some_and(|tab| super::tab_open::memory(config).is_ok_and(|memory| memory.holds(tab)));
            return super::page::OURS.scope(ours, Self::verified_bezbrowser(config, Some(target))).await;
        }
        let mut identity = config.identity.clone();
        identity.target_id = target.to_owned();
        let url = &config.endpoint;
        let scope = &config.scope;
        let port = config.origin_port;
        Ok(match config.provider {
            Provider::ChatGpt => {
                Self::ChatGpt(ChatGptReader::attach_via_browser(url, identity, scope, port).await?)
            }
            Provider::DeepSeek => Self::DeepSeek(
                DeepSeekReader::attach_via_browser(url, identity, scope, port).await?,
            ),
            Provider::Zai => {
                Self::Zai(ZaiReader::attach_via_browser(url, identity, scope, port).await?)
            }
        })
    }

    pub(super) async fn create(config: &Config) -> Result<Self, RpcError> {
        if config.provider == Provider::ChatGpt && config.bezbrowser.is_some() {
            return Err(RpcError::Unavailable);
        }
        if let Some(link) = &config.extension {
            return Self::verified_extension(config, link, None).await;
        }
        if config.bezbrowser.is_some() {
            return Self::verified_bezbrowser(config, None).await;
        }
        let i = &config.identity;
        let url = &config.endpoint;
        let scope = &config.scope;
        let port = config.origin_port;
        Ok(match config.provider {
            Provider::ChatGpt => Self::ChatGpt(
                ChatGptReader::create_new_chat(
                    url,
                    &i.node_id,
                    &i.instance_id,
                    &i.browser_context_id,
                    scope,
                    port,
                )
                .await?,
            ),
            Provider::DeepSeek => Self::DeepSeek(
                DeepSeekReader::create_new_chat(
                    url,
                    &i.node_id,
                    &i.instance_id,
                    &i.browser_context_id,
                    scope,
                    port,
                )
                .await?,
            ),
            Provider::Zai => Self::Zai(
                ZaiReader::create_new_chat(
                    url,
                    &i.node_id,
                    &i.instance_id,
                    &i.browser_context_id,
                    scope,
                    port,
                )
                .await?,
            ),
        })
    }

    pub(super) fn set_model(&mut self, model: Option<&str>) {
        if let Self::ChatGpt(page) = self {
            page.model = model.map(str::to_owned);
        }
    }

    pub(super) fn target(&self) -> &str {
        match self {
            Self::ChatGpt(page) => &page.identity().target_id,
            Self::DeepSeek(page) => &page.identity().target_id,
            Self::Zai(page) => &page.identity().target_id,
        }
    }

    pub(super) fn owned_hint_lease(
        &mut self,
        now: std::time::Instant,
    ) -> Option<crate::application::browser_chat_parent::Lease> {
        match self {
            Self::ChatGpt(page) => page.connection_mut().owned_hint_lease(now),
            _ => None,
        }
    }

    pub(super) fn connection(&mut self) -> &mut PageConnection {
        match self {
            Self::ChatGpt(page) => page.connection_mut(),
            Self::DeepSeek(page) => page.connection_mut(),
            Self::Zai(page) => page.connection_mut(),
        }
    }

    pub(super) async fn verify_scope(&mut self, config: &Config) -> Result<(), RpcError> {
        let observed = match self {
            Self::ChatGpt(page) => {
                page.verify_account_pin().await?;
                page.account_scope().to_owned()
            }
            Self::DeepSeek(page) => {
                page.verify_account().await?;
                config.scope.clone()
            }
            Self::Zai(page) => {
                page.verify_account().await?;
                config.scope.clone()
            }
        };
        if observed == config.scope {
            Ok(())
        } else {
            Err(RpcError::Identity)
        }
    }

    pub(super) async fn on_route(
        &mut self,
        provider: Provider,
        id: &str,
    ) -> Result<bool, RpcError> {
        let location = self
            .connection()
            .location()
            .await
            .map_err(|_| RpcError::Unavailable)?;
        if location["origin"].as_str() != Some(provider.origin()) {
            return Err(RpcError::Identity);
        }
        Ok(location["path"].as_str() == Some(provider.route_path(id).as_str()))
    }

    /// Recover a pre-existing chat tab after the subprocess restarts. Never
    /// navigate a tab for cancellation or choose between duplicate chat tabs.
    pub(super) async fn existing_target(
        &mut self,
        config: &Config,
        remote: &str,
    ) -> Result<String, RpcError> {
        let route = config.provider.route_path(remote);
        let targets = self
            .connection()
            .list_targets()
            .await
            .map_err(|_| RpcError::Unavailable)?;
        let mut matches = targets.into_iter().filter(|t| {
            t.target_type == "page"
                && t.browser_context_id.as_deref() == Some(&config.identity.browser_context_id)
                && reqwest::Url::parse(&t.url).is_ok_and(|u| {
                    u.origin().ascii_serialization() == config.provider.origin()
                        && u.path() == route
                })
        });
        let target = matches.next().ok_or(RpcError::Unavailable)?;
        if matches.next().is_some() {
            return Err(RpcError::Unavailable);
        }
        Ok(target.target_id)
    }

    pub(super) async fn clear_home_draft(&mut self, text: &str) -> bool {
        match self {
            Self::ChatGpt(page) => page.clear_home_draft(text).await.unwrap_or(false),
            Self::DeepSeek(_) => false,
            Self::Zai(_) => false,
        }
    }

    pub(super) async fn open_conversation(&mut self, id: &str) -> Result<(), RpcError> {
        match self {
            Self::ChatGpt(page) => Ok(page.open_conversation(id).await?),
            Self::DeepSeek(page) => Ok(page.open_conversation(id).await?),
            Self::Zai(page) => Ok(page.open_conversation(id).await?),
        }
    }

    pub(super) async fn close_created(self) {
        match self {
            Self::ChatGpt(page) => page.close_created_chat().await,
            Self::DeepSeek(page) => page.close_created_chat().await,
            Self::Zai(page) => page.close_created_chat().await,
        }
    }

    pub(super) async fn release_checked(self) -> Result<(), RpcError> {
        match self {
            Self::ChatGpt(page) => page.close_checked().await,
            Self::DeepSeek(page) => page.close_checked().await,
            Self::Zai(page) => page.close_checked().await,
        }.map_err(|_| RpcError::Unavailable)
    }

    pub(super) async fn release(self) {
        match self {
            Self::ChatGpt(page) => page.close().await,
            Self::DeepSeek(page) => page.close().await,
            Self::Zai(page) => page.close().await,
        }
    }

    pub(super) async fn list(&mut self, limit: usize) -> Result<Vec<String>, RpcError> {
        match self {
            Self::ChatGpt(page) => page.list_native_ids(limit).await.map_err(chatgpt_read_error),
            Self::DeepSeek(page) => Ok(page.list_native_ids(limit).await?),
            Self::Zai(page) => Ok(page.list_native_ids(limit).await?),
        }
    }

    /// Read-only: the GenUI handoff button of the last assistant turn, if any.
    pub(super) async fn handoff(
        &mut self,
        id: &str,
    ) -> Result<Option<crate::adapters::chatgpt::Handoff>, RpcError> {
        match self {
            Self::ChatGpt(page) => Ok(page.pending_handoff(id).await?),
            _ => Ok(None),
        }
    }

    pub(super) async fn activity(&mut self, id: &str) -> Result<BrowserActivity, RpcError> {
        match self {
            Self::ChatGpt(page) => page.session_activity(id).await.map_err(chatgpt_read_error),
            Self::DeepSeek(page) => Ok(page.session_activity(id).await?),
            Self::Zai(page) => Ok(page.session_activity(id).await?),
        }
    }

    pub(super) async fn recovery_boundary(&mut self, id: &str) -> Result<Value, RpcError> {
        match self {
            Self::ChatGpt(page) => page
                .recovery_boundary(id)
                .await
                .map(|value| value.unwrap_or(Value::Null))
                .map_err(|_| RpcError::Unavailable),
            Self::DeepSeek(_) => Ok(Value::Null),
            Self::Zai(page) => page
                .recovery_boundary(id)
                .await
                .map(|value| value.unwrap_or(Value::Null))
                .map_err(|_| RpcError::Unavailable),
        }
    }

    pub(super) async fn first_send_route(
        &mut self,
        ticket: &str,
        deadline: tokio::time::Instant,
    ) -> Result<Option<String>, RpcError> {
        match self {
            Self::ChatGpt(page) => page
                .first_send_route(ticket, deadline)
                .await
                .map_err(RpcError::from),
            Self::DeepSeek(_) => Ok(None),
            Self::Zai(_) => Ok(None),
        }
    }

    pub(super) async fn messages(
        &mut self,
        remote: &str,
        session: &str,
        limit: usize,
    ) -> Result<Value, RpcError> {
        self.messages_except(remote, session, limit, &[]).await
    }

    pub(super) async fn messages_except(&mut self, remote: &str, session: &str, limit: usize, roots: &[String]) -> Result<Value, RpcError> {
        let rows = match self {
            Self::ChatGpt(page) => {
                let rows = page.read_conversation_limited(remote, limit, roots).await
                    .map_err(chatgpt_read_error)?;
                chatgpt_values(rows, session, limit)
            }
            Self::DeepSeek(page) => {
                let (rows, activity) = page.read_chat_snapshot(remote).await?;
                let skip = rows.len().saturating_sub(limit);
                let mut rows: Vec<_> = rows
                    .into_iter()
                    .skip(skip)
                    .map(|m| {
                        message(
                            session,
                            m.id,
                            match m.role {
                                DeepSeekRole::User => "user",
                                DeepSeekRole::Assistant => "assistant",
                            },
                            m.text,
                            None,
                            vec![],
                        )
                    })
                    .collect();
                if activity == BrowserActivity::Busy
                    && let Some(message) =
                        rows.iter_mut().rev().find(|row| row["role"] == "assistant")
                {
                    message["partial"] = json!(true);
                }
                rows
            }
            Self::Zai(page) => {
                let rows = page.read_chat(remote).await?;
                let skip = rows.len().saturating_sub(limit);
                rows.into_iter()
                    .skip(skip)
                    .map(|m| {
                        let role = match m.role {
                            ZaiRole::User => "user",
                            ZaiRole::Assistant => "assistant",
                        };
                        let mut row = message(session, m.id, role, m.text, m.model, m.attachments);
                        if let Some(t) = m.timestamp {
                            row["nativeTimestamp"] = json!(t);
                        }
                        row
                    })
                    .collect()
            }
        };
        Ok(Value::Array(rows))
    }

    /// `before_click`: called with the chat's prompts once the page listed them, before anything is typed.
    pub(super) async fn submit(
        &mut self,
        remote: Option<&str>,
        text: &str,
        files: &[BrowserAttachment],
        recovery: Option<&RecoveryInput>,
        before_click: Option<&mut dyn FnMut(&[String], &str) -> Result<(), BrowserSubmitError>>,
    ) -> Result<(String, String), BrowserSubmitError> {
        match self {
            Self::ChatGpt(page) => {
                page.submit_guarded(remote, text, files, recovery, before_click)
                    .await
            }
            Self::DeepSeek(_) if !files.is_empty() || recovery.is_some() => {
                Err(BrowserSubmitError::BeforeSend)
            }
            Self::DeepSeek(page) => page.submit_message(remote, text).await,
            Self::Zai(_) if recovery.is_some() => Err(BrowserSubmitError::BeforeSend),
            Self::Zai(page) => page.submit_with_attachments(remote, text, files).await,
        }
    }

    pub(super) fn take_dot_warning(&mut self) -> Option<Value> {
        match self { Self::ChatGpt(page) => page.dot_warning.take(), _ => None }
    }

    pub(super) async fn submit_first<F>(
        &mut self,
        text: &str,
        files: &[BrowserAttachment],
        prior_home: Option<(Vec<String>, i64)>,
        arm_attempt: F,
    ) -> Result<(String, String), BrowserSubmitError>
    where
        F: FnMut(&[String], &str) -> Result<(), BrowserSubmitError>,
    {
        match self {
            Self::ChatGpt(page) => {
                let mut arm_attempt = arm_attempt;
                page.submit_guarded_with_attempt(
                    None,
                    text,
                    files,
                    None,
                    prior_home,
                    Some(&mut arm_attempt),
                )
                .await
            }
            Self::DeepSeek(_) if !files.is_empty() => Err(BrowserSubmitError::BeforeSend),
            Self::DeepSeek(page) => page.submit_message(None, text).await,
            Self::Zai(_) => Err(BrowserSubmitError::BeforeSend),
        }
    }

    /// The model in this tab may still ask for a call that herder has to press.
    pub(super) fn tools_run(&self) -> bool {
        matches!(self, Self::DeepSeek(page) if page.tools_run())
    }

    pub(super) async fn press_tool(&mut self) {
        if let Self::DeepSeek(page) = self {
            page.press_tool().await;
        }
    }

    pub(super) async fn cancel(&mut self, remote: &str, input: &str) -> Result<bool, RpcError> {
        match self {
            Self::ChatGpt(page) => Ok(page.cancel_turn(remote, input).await?),
            Self::DeepSeek(page) => Ok(page.cancel_turn(remote, input).await?),
            Self::Zai(page) => Ok(page.cancel_turn(remote, input).await?),
        }
    }

    pub(super) async fn attachment(
        &mut self,
        remote: &str,
        message: &str,
        attachment: &str,
    ) -> Result<BrowserAttachment, RpcError> {
        match self {
            Self::ChatGpt(page) => Ok(page.read_attachment(remote, message, attachment).await?),
            Self::DeepSeek(_) => Err(RpcError::Unavailable),
            Self::Zai(page) => Ok(page.read_attachment(remote, message, attachment).await?),
        }
    }
}
