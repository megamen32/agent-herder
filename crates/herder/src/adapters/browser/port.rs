use super::{
    BrowserActivity, BrowserAttachment, BrowserFile, BrowserSubmitError, Config, Provider,
    RecoveryInput, page::PageConnection, protocol::RpcError,
};
use crate::adapters::{
    chatgpt::{ChatGptReadError, ChatGptReader, Role as ChatGptRole},
    deepseek::{DeepSeekReadError, DeepSeekReader, Role as DeepSeekRole},
    zai::{Role as ZaiRole, ZaiReadError, ZaiReader},
};
use serde_json::{Value, json};

pub(super) enum Page {
    ChatGpt(ChatGptReader),
    DeepSeek(DeepSeekReader),
    Zai(ZaiReader),
}

impl From<ChatGptReadError> for RpcError {
    fn from(value: ChatGptReadError) -> Self {
        match value {
            ChatGptReadError::ProviderStatus(404) => Self::Missing,
            ChatGptReadError::Refused(reason) => Self::Refused(reason),
            ChatGptReadError::AccountMismatch | ChatGptReadError::WrongOrigin => Self::Identity,
            _ => Self::Unavailable,
        }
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
            _ => Self::Unavailable,
        }
    }
}

impl Page {
    pub(super) async fn anchor(config: &Config) -> Result<Self, RpcError> {
        match &config.extension {
            Some(link) => Ok(Self::from_extension(
                config,
                PageConnection::anchor(link.clone(), config.identity.clone()),
                false,
            )),
            None if config.bezbrowser.is_some() => Self::verified_bezbrowser(config, None).await,
            None => Self::attach(config, &config.identity.target_id).await,
        }
    }

    fn from_extension(config: &Config, transport: PageConnection, created: bool) -> Self {
        let scope = &config.scope;
        match config.provider {
            Provider::ChatGpt => {
                Self::ChatGpt(ChatGptReader::from_extension(transport, scope, created))
            }
            Provider::DeepSeek => {
                Self::DeepSeek(DeepSeekReader::from_connection(transport, scope, created))
            }
            Provider::Zai => Self::Zai(ZaiReader::from_extension(transport, scope, created)),
        }
    }

    async fn verified_bezbrowser(config: &Config, target: Option<&str>) -> Result<Self, RpcError> {
        let mcp = config.bezbrowser.clone().ok_or(RpcError::Unavailable)?;
        let browser_id = config.browser_id.clone().ok_or(RpcError::Unavailable)?;
        let connection = PageConnection::claim_bezbrowser(
            mcp,
            browser_id,
            config.identity.clone(),
            target,
            config.provider.origin(),
        )
        .await
        .map_err(|_| RpcError::Unavailable)?;
        let mut page = Self::from_extension(config, connection, target.is_none());
        if let Err(error) = page.verify_scope(config).await {
            if target.is_some() {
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
        let mut page = Self::from_extension(config, connection, target.is_none());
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
            return Self::verified_bezbrowser(config, Some(target)).await;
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

    pub(super) fn target(&self) -> &str {
        match self {
            Self::ChatGpt(page) => &page.identity().target_id,
            Self::DeepSeek(page) => &page.identity().target_id,
            Self::Zai(page) => &page.identity().target_id,
        }
    }

    fn connection(&mut self) -> &mut PageConnection {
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
        let prefix = if matches!(provider, Provider::DeepSeek) {
            "/a/chat/s/"
        } else {
            "/c/"
        };
        Ok(location["path"]
            .as_str()
            .and_then(|path| path.strip_prefix(prefix))
            == Some(id))
    }

    /// Recover a pre-existing chat tab after the subprocess restarts. Never
    /// navigate a tab for cancellation or choose between duplicate chat tabs.
    pub(super) async fn existing_target(
        &mut self,
        config: &Config,
        remote: &str,
    ) -> Result<String, RpcError> {
        let route = if matches!(config.provider, Provider::DeepSeek) {
            format!("/a/chat/s/{remote}")
        } else {
            format!("/c/{remote}")
        };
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

    pub(super) async fn release(self) {
        match self {
            Self::ChatGpt(page) => page.close().await,
            Self::DeepSeek(page) => page.close().await,
            Self::Zai(page) => page.close().await,
        }
    }

    pub(super) async fn list(&mut self, limit: usize) -> Result<Vec<String>, RpcError> {
        match self {
            Self::ChatGpt(page) => Ok(page.list_native_ids(limit).await?),
            Self::DeepSeek(page) => Ok(page.list_native_ids(limit).await?),
            Self::Zai(page) => Ok(page.list_native_ids(limit).await?),
        }
    }

    pub(super) async fn activity(&mut self, id: &str) -> Result<BrowserActivity, RpcError> {
        match self {
            Self::ChatGpt(page) => Ok(page.session_activity(id).await?),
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
        let rows = match self {
            Self::ChatGpt(page) => {
                let rows = page.read_conversation(remote).await?;
                let skip = rows.len().saturating_sub(limit);
                rows.into_iter()
                    .skip(skip)
                    .map(|m| chatgpt_message(session, m))
                    .collect()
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

    pub(super) async fn submit(
        &mut self,
        remote: Option<&str>,
        text: &str,
        files: &[BrowserAttachment],
        recovery: Option<&RecoveryInput>,
        input: &str,
    ) -> Result<(String, String), BrowserSubmitError> {
        match self {
            Self::ChatGpt(page) => {
                page.submit_guarded(remote, text, files, recovery, Some(input))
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

    pub(super) async fn submit_first<F>(
        &mut self,
        text: &str,
        files: &[BrowserAttachment],
        input: &str,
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
                    Some(input),
                    Some(&mut arm_attempt),
                )
                .await
            }
            Self::DeepSeek(_) if !files.is_empty() => Err(BrowserSubmitError::BeforeSend),
            Self::DeepSeek(page) => page.submit_message(None, text).await,
            Self::Zai(_) => Err(BrowserSubmitError::BeforeSend),
        }
    }

    pub(super) async fn cancel(&mut self, remote: &str, input: &str) -> Result<bool, RpcError> {
        match self {
            Self::ChatGpt(page) => Ok(page.cancel_turn(remote, input).await?),
            Self::DeepSeek(_) => Ok(false),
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

fn chatgpt_message(session: &str, m: crate::adapters::chatgpt::NormalizedMessage) -> Value {
    let role = match m.role {
        ChatGptRole::User => "user",
        ChatGptRole::Assistant => "assistant",
    };
    let mut row = message(session, m.id, role, m.text, m.model, m.attachments);
    if let Some(phase) = m.phase {
        row["phase"] = json!(phase);
    }
    if let Some(status) = m.completion_status {
        row["completionStatus"] = json!(status);
    }
    if let Some(ended) = m.end_turn {
        row["endTurn"] = json!(ended);
    }
    if let Some(t) = m
        .create_time
        .and_then(|s| chrono::DateTime::from_timestamp_millis((s * 1000.0) as i64))
    {
        row["timestamp"] = json!(t.to_rfc3339());
    }
    row
}

fn message(
    session: &str,
    id: String,
    role: &str,
    text: String,
    model: Option<String>,
    files: Vec<BrowserFile>,
) -> Value {
    let parts: Vec<_> = (!text.is_empty())
        .then(|| json!({"type":"text","text":text}))
        .into_iter()
        .chain(files.into_iter().map(|file| {
            json!({
            "type": if file.image || file.mime_type.starts_with("image/") { "image" } else { "file" },
                "attachment_id":file.id,"name":file.name,"mime_type":file.mime_type
            })
        }))
        .collect();
    let mut row = json!({"id":id,"nativeMessageId":id,"role":role,"sessionId":session,
        "text":text,"parts":parts});
    if let Some(model) = model {
        row["model"] = Value::String(model);
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chatgpt_completion_metadata_survives_public_message_projection() {
        let source = json!({
            "id":"answer", "role":"assistant", "text":"PONG callback", "create_time":2.0,
            "model":null, "phase":"final", "completionStatus":"finished_successfully", "endTurn":true
        });
        let project =
            |value| chatgpt_message("chatgpt::child", serde_json::from_value(value).unwrap());
        let message = project(source.clone());
        assert_eq!(message["phase"], "final");
        assert_eq!(message["completionStatus"], "finished_successfully");
        assert_eq!(message["endTurn"], true);
        assert_eq!(message["sessionId"], "chatgpt::child");
        assert_eq!(message["nativeMessageId"], "answer");
        let mut partial = source.clone();
        partial["endTurn"] = json!(false);
        assert_eq!(project(partial)["endTurn"], false);
        let mut absent = source;
        let fields = absent.as_object_mut().unwrap();
        fields.remove("phase");
        fields.remove("completionStatus");
        fields.remove("endTurn");
        let absent = project(absent);
        for field in ["phase", "completionStatus", "endTurn"] {
            assert!(absent.get(field).is_none());
        }
    }
}
