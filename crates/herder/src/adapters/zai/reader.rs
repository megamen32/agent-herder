//! Z.ai reader: exact-target CDP reads, chat creation and first-message send.
use super::*;

impl ZaiReader {
    pub(crate) fn from_extension(cdp: PageConnection, scope: &str, fresh_blank: bool) -> Self {
        Self {
            cdp,
            account_scope: scope.to_owned(),
            fresh_blank,
        }
    }

    pub async fn account_scope_for_target(cdp: &mut CdpConnection) -> Result<String, ZaiReadError> {
        let value = cdp
            .evaluate(&native::expression("account", None, Value::Null))
            .await
            .map_err(ZaiReadError::Cdp)?;
        Ok(native::verified_scope(&value)?.to_ascii_lowercase())
    }

    pub(crate) fn connection_mut(&mut self) -> &mut PageConnection {
        &mut self.cdp
    }

    pub async fn create_new_chat(
        browser_websocket_endpoint: &str,
        node_id: &str,
        instance_id: &str,
        browser_context_id: &str,
        expected_account_scope: &str,
        origin_port: Option<u16>,
    ) -> Result<Self, ZaiReadError> {
        if expected_account_scope.len() != 64
            || !expected_account_scope
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(ZaiReadError::AccountMismatch);
        }
        let cdp = create_page_target_with_origin_port(
            browser_websocket_endpoint,
            "https://chat.z.ai",
            node_id,
            instance_id,
            browser_context_id,
            origin_port,
        )
        .await
        .map_err(ZaiReadError::TargetCreate)?;
        let mut reader = Self {
            cdp: cdp.into(),
            account_scope: expected_account_scope.to_ascii_lowercase(),
            fresh_blank: true,
        };
        match reader.cdp.wait_for_origin("https://chat.z.ai").await {
            Ok(true) => {}
            Ok(false) => {
                reader.cdp.close_created_target().await;
                return Err(ZaiReadError::WrongOrigin);
            }
            Err(error) => {
                reader.cdp.close_created_target().await;
                return Err(ZaiReadError::Cdp(error));
            }
        }
        if let Err(error) = reader.verify_account().await {
            reader.cdp.close_created_target().await;
            return Err(error);
        }
        Ok(reader)
    }

    pub async fn attach(
        endpoint: &str,
        identity: CdpTargetIdentity,
        expected_account_scope: &str,
    ) -> Result<Self, ZaiReadError> {
        if expected_account_scope.len() != 64
            || !expected_account_scope
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(ZaiReadError::AccountMismatch);
        }
        let mut reader = Self {
            cdp: CdpConnection::connect_page(endpoint, identity)
                .await
                .map_err(ZaiReadError::Cdp)?
                .into(),
            account_scope: expected_account_scope.to_ascii_lowercase(),
            fresh_blank: false,
        };
        reader.verify_account().await?;
        Ok(reader)
    }

    pub async fn attach_via_browser(
        browser_websocket_endpoint: &str,
        identity: CdpTargetIdentity,
        expected_account_scope: &str,
        origin_port: Option<u16>,
    ) -> Result<Self, ZaiReadError> {
        if expected_account_scope.len() != 64
            || !expected_account_scope
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(ZaiReadError::AccountMismatch);
        }
        let mut cdp = match origin_port {
            Some(port) => {
                CdpConnection::connect_browser_with_origin_port(
                    browser_websocket_endpoint,
                    &identity.node_id,
                    &identity.instance_id,
                    port,
                )
                .await
            }
            None => {
                CdpConnection::connect_browser(
                    browser_websocket_endpoint,
                    &identity.node_id,
                    &identity.instance_id,
                )
                .await
            }
        }
        .map_err(ZaiReadError::Cdp)?;
        cdp.attach_target(&identity.target_id, &identity.browser_context_id)
            .await
            .map_err(ZaiReadError::Cdp)?;
        let mut reader = Self {
            cdp: cdp.into(),
            account_scope: expected_account_scope.to_ascii_lowercase(),
            fresh_blank: false,
        };
        reader.verify_account().await?;
        Ok(reader)
    }

    pub(crate) async fn verify_account(&mut self) -> Result<(), ZaiReadError> {
        self.native_read("account", None, Value::Null)
            .await
            .map(|_| ())
    }

    pub fn identity(&self) -> &CdpTargetIdentity {
        self.cdp.identity()
    }

    /// Read Z.ai's first chat-list page for the account already verified by
    /// this reader. The observed API is page based; this method does not claim
    /// that later pages are absent.
    pub async fn list_chats(&mut self) -> Result<Vec<ZaiChatRef>, ZaiReadError> {
        self.list_page(None).await
    }

    pub async fn list_native_ids(&mut self, limit: usize) -> Result<Vec<String>, ZaiReadError> {
        Ok(self
            .list_page(Some(limit.min(180)))
            .await?
            .into_iter()
            .map(|chat| chat.id)
            .collect())
    }

    async fn list_page(
        &mut self,
        native_limit: Option<usize>,
    ) -> Result<Vec<ZaiChatRef>, ZaiReadError> {
        let account = serde_json::json!(self.account_scope);
        let authenticate = native_limit.is_some();
        // The list operation already proves the owner of its own page. Only IDs
        // cross CDP, including when a provider adds fields such as chat titles.
        let limit = native_limit.unwrap_or(u32::MAX as usize);
        let result = self
            .cdp
            .site("list", serde_json::json!({"scope": account, "limit": limit, "authenticate": authenticate}), || format!(
                "(async()=>{{const r=await ({ZAI_CHAT_LIST})({account},{authenticate}); if(Array.isArray(r.chats)) r.chats=r.chats.slice(0,{limit}).map(row=>({{id:row?.id}})); return r}})()"
            ))
            .await
            .map_err(ZaiReadError::Cdp)?;
        native::verify_response(&result, &self.account_scope, None)?;
        let chats = result.get("chats").ok_or(ZaiReadError::InvalidResponse)?;
        if chats.as_array().is_none_or(|rows| rows.len() > limit) {
            return Err(ZaiReadError::InvalidResponse);
        }
        normalize_chat_list(chats).map_err(ZaiReadError::Normalize)
    }

    pub async fn read_chat(
        &mut self,
        chat_id: &str,
    ) -> Result<Vec<NormalizedMessage>, ZaiReadError> {
        let (ids, batch) = self.read_chat_batch(chat_id).await?;
        project_batch(chat_id, ids.iter().map(String::as_str), batch)
            .map_err(ZaiReadError::Normalize)
    }

    async fn read_chat_batch(
        &mut self,
        chat_id: &str,
    ) -> Result<(Vec<String>, Batch), ZaiReadError> {
        let value = self.native_read("read", Some(chat_id), Value::Null).await?;
        #[derive(Deserialize)]
        struct Readback {
            ids: Vec<String>,
            #[serde(flatten)]
            batch: Batch,
        }
        let result: Readback =
            serde_json::from_value(value).map_err(|_| ZaiReadError::InvalidResponse)?;
        let data = result
            .batch
            .data
            .as_ref()
            .ok_or(ZaiReadError::InvalidResponse)?;
        let ids: std::collections::HashSet<_> = result.ids.iter().collect();
        if result.ids.len() > 180
            || ids.len() != result.ids.len()
            || ids.iter().any(|id| !native::valid_message_id(id))
            || data
                .iter()
                .any(|(id, row)| !ids.contains(id) || row.id.as_ref() != Some(id))
        {
            return Err(ZaiReadError::InvalidResponse);
        }
        Ok((result.ids, result.batch))
    }

    /// Project the newest user and assistant records from one explicitly
    /// addressed native chat. Z.ai's captured response has stable message IDs
    /// and timestamps, but no observed turn or reply reference fields, so
    /// those remain unknown in the shared projection.
    pub async fn recent_messages(&mut self, chat_id: &str) -> Result<RecentMessages, ZaiReadError> {
        let messages = self.read_chat(chat_id).await?;
        Ok(project_recent_messages(&messages))
    }

    /// Read the currently observed Z.ai batch window into the shared transcript
    /// shape. Z.ai's captured route exposes neither a native continuation cursor
    /// nor a completeness signal, so the returned page is explicitly truncated.
    pub async fn transcript_page(
        &mut self,
        principal_id: &str,
        chat_id: &str,
    ) -> Result<TranscriptPage, ZaiReadError> {
        if principal_id.trim().is_empty() {
            return Err(ZaiReadError::InvalidResponse);
        }
        let identity = self.cdp.identity().clone();
        let account_scope = self.account_scope.clone();
        let (ids, batch) = self.read_chat_batch(chat_id).await?;
        project_transcript_page(
            principal_id,
            &account_scope,
            &identity,
            chat_id,
            &ids,
            &batch,
        )
    }

    /// Send exactly one first prompt in a fresh target and prove its reply by
    /// reading the same provider chat. Never retries an uncertain send.
    pub async fn send_first_message(
        &mut self,
        text: &str,
        expected_response_marker: &str,
    ) -> Result<ZaiSendReceipt, ZaiSendError> {
        if !has_browser_caption(text)
            || text.len() > 8_000
            || expected_response_marker.trim().is_empty()
        {
            return Err(ZaiSendError::InvalidInput);
        }
        let (chat_id, _) = self
            .submit_message(None, text)
            .await
            .map_err(|error| match error {
                crate::adapters::browser::BrowserSubmitError::BeforeSend
                | crate::adapters::browser::BrowserSubmitError::Refused(_) => {
                    ZaiSendError::Preflight
                }
                crate::adapters::browser::BrowserSubmitError::Unknown => {
                    ZaiSendError::ResponseNotObserved { chat_id: None }
                }
            })?;
        for _ in 0..30 {
            match self.read_chat(&chat_id).await {
                Ok(messages)
                    if messages.iter().any(|message| {
                        message.role == Role::Assistant
                            && message.text.contains(expected_response_marker)
                    }) =>
                {
                    return Ok(ZaiSendReceipt {
                        chat_id,
                        expected_response_seen: true,
                    });
                }
                Ok(_) | Err(ZaiReadError::ProviderStatus(_)) => {}
                Err(error) => return Err(ZaiSendError::Read(error)),
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        Err(ZaiSendError::ResponseNotObserved {
            chat_id: Some(chat_id),
        })
    }

    pub async fn close(self) {
        self.cdp.close().await;
    }

    pub(crate) async fn close_checked(self) -> Result<(), CdpError> {
        self.cdp.close_checked().await
    }

    pub async fn close_created_chat(self) {
        self.cdp.close_created_target().await;
    }
}

const ZAI_CHAT_LIST: &str = include_str!("list.js");
