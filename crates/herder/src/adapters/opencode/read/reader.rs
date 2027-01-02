use super::*;

impl OpenCodeSessionReader {
    pub fn new(connection: OpenCodeConnection) -> Self {
        Self { connection }
    }

    pub fn instance(&self) -> &InstanceRef {
        self.connection.instance()
    }

    pub async fn confirms_missing_session(&self, id: &str) -> bool {
        if !valid_native_session_id(id) {
            return true;
        }
        let path = format!("/api/session/{id}");
        let Ok(request) = self
            .connection
            .request("herder-recovery-presence", Method::GET, &path)
        else {
            return false;
        };
        let Ok(response) = request.send().await else {
            return false;
        };
        response.status() == StatusCode::NOT_FOUND
            && response
                .json::<serde_json::Value>()
                .await
                .is_ok_and(|error| {
                    error["_tag"] == "SessionNotFoundError" && error["sessionID"] == id
                })
    }

    /// Read one exact session through the v2 session resource route.
    pub async fn get_session(
        &self,
        address: &SessionAddress,
        request_id: impl Into<String>,
    ) -> Result<OpenCodeSession, ReadError> {
        self.validate_address(address)?;
        let path = format!("/api/session/{}", address.native_session_id);
        let response = self
            .connection
            .request(request_id, Method::GET, &path)
            .map_err(map_connection_error)?
            .send()
            .await
            .map_err(|error| ReadError(error.to_string()))?;
        if response.status() == StatusCode::UNAUTHORIZED {
            return Err(ReadError(
                "OpenCode session read rejected the configured identity".into(),
            ));
        }
        if !response.status().is_success() {
            return Err(ReadError(format!(
                "OpenCode session read returned HTTP {}",
                response.status().as_u16()
            )));
        }
        let wire = response
            .json::<SessionResponseWire>()
            .await
            .map_err(|error| ReadError(error.to_string()))?;
        let session = match wire {
            SessionResponseWire::Direct(session)
            | SessionResponseWire::Wrapped { data: session } => session,
        };
        if session.id != address.native_session_id {
            return Err(ReadError(
                "OpenCode session read returned another identity".into(),
            ));
        }
        self.project_session(session)
    }

    /// Capture verbatim API page bodies in ascending order. A newline separates successive pages.
    pub async fn raw_transcript(
        &self,
        address: &SessionAddress,
    ) -> Result<(Vec<u8>, OpenCodeSession), ReadError> {
        use std::collections::HashSet;
        let before = self.get_session(address, "export-before").await?;
        let route = format!("/api/session/{}/message", address.native_session_id);
        let mut url = reqwest::Url::parse("http://localhost").expect("constant URL");
        url.query_pairs_mut()
            .append_pair("limit", "200")
            .append_pair("order", "asc");
        let mut seen = HashSet::new();
        let mut ids = HashSet::new();
        let mut bytes = Vec::new();
        for page in 0..1000 {
            let path = format!("{route}?{}", url.query().unwrap_or_default());
            let response = self
                .connection
                .request("export-page", Method::GET, &path)
                .map_err(map_connection_error)?
                .send()
                .await
                .map_err(|e| ReadError(e.to_string()))?;
            if !response.status().is_success() {
                return Err(ReadError("native page unavailable".into()));
            }
            let body = response
                .bytes()
                .await
                .map_err(|e| ReadError(e.to_string()))?;
            if bytes.len() + body.len() > 16 * 1024 * 1024 {
                return Err(ReadError("native archive limit".into()));
            }
            let envelope: serde_json::Value =
                serde_json::from_slice(&body).map_err(|e| ReadError(e.to_string()))?;
            for row in envelope["data"]
                .as_array()
                .ok_or_else(|| ReadError("missing native messages".into()))?
            {
                let id = row["id"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .ok_or_else(|| ReadError("missing native message identity".into()))?;
                if !ids.insert(id.to_owned())
                    || row
                        .get("sessionID")
                        .or_else(|| row.get("sessionId"))
                        .is_some_and(|v| v != address.native_session_id.as_str())
                {
                    return Err(ReadError("inconsistent native history".into()));
                }
            }
            if page > 0 {
                bytes.push(b'\n')
            }
            bytes.extend_from_slice(&body);
            match envelope["cursor"].get("next") {
                Some(serde_json::Value::Null) => {
                    let after = self.get_session(address, "export-after").await?;
                    if before.time.updated != after.time.updated {
                        return Err(ReadError("session changed during export".into()));
                    }
                    return Ok((bytes, after));
                }
                Some(serde_json::Value::String(cursor))
                    if !cursor.is_empty() && seen.insert(cursor.clone()) =>
                {
                    url.set_query(None);
                    url.query_pairs_mut().append_pair("cursor", cursor);
                }
                _ => return Err(ReadError("invalid native cursor".into())),
            }
        }
        Err(ReadError("native page limit".into()))
    }

    /// Read the native message page without filtering away roles or content.
    pub async fn get_session_messages(
        &self,
        address: &SessionAddress,
        request_id: impl Into<String>,
    ) -> Result<OpenCodeSessionMessages, ReadError> {
        self.message_page(address, request_id, "").await
    }
    pub async fn get_session_messages_page(
        &self,
        address: &SessionAddress,
        cursor: &str,
    ) -> Result<OpenCodeSessionMessages, ReadError> {
        let mut url = reqwest::Url::parse("http://localhost").expect("constant URL");
        url.query_pairs_mut().append_pair("cursor", cursor);
        self.message_page(
            address,
            "herder-owner-message-page",
            &format!("?{}", url.query().unwrap_or_default()),
        )
        .await
    }
    /// The whole history, oldest first. Like the newest page, it also tells of a
    /// prompt that OpenCode dropped without a word.
    pub async fn snapshot_messages(
        &self,
        address: &SessionAddress,
    ) -> Result<Vec<OpenCodeMessage>, ReadError> {
        let messages = self.native_snapshot(address).await?;
        if !self.may_be_dropped(address, &messages).await {
            return Ok(messages);
        }
        // The answer may have come between the two reads above.
        let mut messages = self.native_snapshot(address).await?;
        if let Some(failed) = unanswered::waiting(&messages, now_ms()).map(unanswered::failed) {
            messages.push(failed);
        }
        Ok(messages)
    }

    async fn native_snapshot(
        &self,
        address: &SessionAddress,
    ) -> Result<Vec<OpenCodeMessage>, ReadError> {
        let (bytes, _) = self.raw_transcript(address).await?;
        let mut messages = Vec::new();
        for page in serde_json::Deserializer::from_slice(&bytes).into_iter::<MessageListWire>() {
            let page = page.map_err(|error| ReadError(error.to_string()))?;
            messages.extend(page.data.into_iter().filter_map(project_message));
        }
        Ok(messages)
    }

    /// Fetch enough of the newest history to include the active turn's user message.
    pub async fn workflow_turn_messages(
        &self,
        address: &SessionAddress,
    ) -> Result<OpenCodeSessionMessages, ReadError> {
        self.workflow_messages_through(address, None).await
    }

    /// Fetch all pages that can contain a turn completed in the recovery window.
    /// Unlike `workflow_messages_through`, this cannot stop at the newest user:
    /// an older turn may finish after a newer user message was sent.
    pub async fn workflow_recent_turn_messages(
        &self,
        address: &SessionAddress,
        since_ms: u64,
    ) -> Result<OpenCodeSessionMessages, ReadError> {
        let request_id = "herder-recent-turn-messages";
        let mut history = self.message_page(address, request_id, "?order=desc").await?;
        let since = since_ms as f64;
        let mut seen = std::collections::HashSet::new();
        let mut url = self.connection.endpoint().clone();
        loop {
            let has_recent_message = history.messages.iter().any(|message| {
                message.created >= since || message.completed.is_some_and(|completed| completed >= since)
            });
            if !has_recent_message {
                break;
            }
            let Some(cursor) = history.next.take() else { break; };
            if !seen.insert(cursor.clone()) {
                return Err(ReadError("OpenCode message history repeated a cursor".into()));
            }
            url.set_query(None);
            url.query_pairs_mut().append_pair("cursor", &cursor);
            let query = format!("?{}", url.query().unwrap_or_default());
            let page = self.message_page(address, request_id.clone(), &query).await?;
            history.messages.extend(page.messages);
            history.next = page.next;
        }
        Ok(history)
    }

    /// Fetch enough history to include one exact enrolled user message.
    pub async fn workflow_messages_through(
        &self,
        address: &SessionAddress,
        user_message_id: Option<&str>,
    ) -> Result<OpenCodeSessionMessages, ReadError> {
        let request_id = "herder-workflow-messages";
        let mut history = self
            .message_page(address, request_id, "?order=desc")
            .await?;
        let mut seen = std::collections::HashSet::new();
        let mut url = self.connection.endpoint().clone();
        while !history.messages.iter().any(|message| {
            message.role == "user" && user_message_id.is_none_or(|id| message.id == id)
        }) {
            let Some(cursor) = history.next.take() else {
                break;
            };
            if !seen.insert(cursor.clone()) {
                return Err(ReadError(
                    "OpenCode message history repeated a cursor".into(),
                ));
            }
            url.set_query(None);
            url.query_pairs_mut().append_pair("cursor", &cursor);
            let query = format!("?{}", url.query().unwrap_or_default());
            let page = self.message_page(address, request_id, &query).await?;
            history.messages.extend(page.messages);
            history.next = page.next;
        }
        Ok(history)
    }

    /// A page of the history. The newest one also tells of a prompt that OpenCode
    /// dropped without a word, which is a failed turn like any other.
    async fn message_page(
        &self,
        address: &SessionAddress,
        request_id: impl Into<String>,
        query: &str,
    ) -> Result<OpenCodeSessionMessages, ReadError> {
        let request_id = request_id.into();
        let page = self.native_message_page(address, request_id.clone(), query).await?;
        if query.contains("cursor=") || !self.may_be_dropped(address, &page.messages).await {
            return Ok(page);
        }
        // The answer may have come between the two reads above.
        let mut page = self.native_message_page(address, request_id, query).await?;
        if let Some(failed) = unanswered::waiting(&page.messages, now_ms()).map(unanswered::failed) {
            page.messages.insert(0, failed);
        }
        Ok(page)
    }

    /// Whether `messages` end with an old prompt that nothing works on. OpenCode is
    /// asked for its activity only when such a prompt is there.
    async fn may_be_dropped(&self, address: &SessionAddress, messages: &[OpenCodeMessage]) -> bool {
        unanswered::waiting(messages, now_ms()).is_some()
            && unanswered::idle(self.active_ids().await.ok().as_ref(), &address.native_session_id)
    }

    async fn native_message_page(
        &self,
        address: &SessionAddress,
        request_id: impl Into<String>,
        query: &str,
    ) -> Result<OpenCodeSessionMessages, ReadError> {
        self.validate_address(address)?;
        let path = format!("/api/session/{}/message{query}", address.native_session_id);
        let response = self
            .connection
            .request(request_id, Method::GET, &path)
            .map_err(map_connection_error)?
            .send()
            .await
            .map_err(|error| ReadError(error.to_string()))?;
        if response.status() == StatusCode::UNAUTHORIZED {
            return Err(ReadError(
                "OpenCode message history rejected the configured identity".into(),
            ));
        }
        if !response.status().is_success() {
            return Err(ReadError(format!(
                "OpenCode message history returned HTTP {}",
                response.status().as_u16()
            )));
        }
        let value = response
            .json::<serde_json::Value>()
            .await
            .map_err(|error| ReadError(error.to_string()))?;
        let complete = !query.contains("cursor=") && message_cursor_exhausted(&value);
        let wire = parse_message_list(value, &address.native_session_id)?;
        Ok(OpenCodeSessionMessages {
            complete,
            session_id: address.native_session_id.clone(),
            messages: wire.data.into_iter().filter_map(project_message).collect(),
            previous: wire
                .cursor
                .as_ref()
                .and_then(|cursor| cursor.previous.clone()),
            next: wire.cursor.and_then(|cursor| cursor.next),
        })
    }

    /// Read the newest user and assistant message independently from the
    /// explicitly addressed session. OpenCode's schema does not expose a
    /// turn or parent reference, so this projection deliberately leaves both
    /// correlation fields unknown.
    pub async fn recent_messages(
        &self,
        address: &SessionAddress,
        request_id: impl Into<String>,
    ) -> Result<RecentMessages, ReadError> {
        self.validate_address(address)?;
        let request_id = request_id.into();
        let user = self
            .latest_message(
                &address.native_session_id,
                "user",
                format!("{request_id}:user"),
            )
            .await?;
        // A separate read keeps each native filter and request receipt explicit.
        let assistant = self
            .latest_message(
                &address.native_session_id,
                "assistant",
                format!("{request_id}:assistant"),
            )
            .await?;
        Ok(normalize_recent(user, assistant))
    }

    pub async fn latest_assistant_message(
        &self,
        address: &SessionAddress,
    ) -> Result<Option<SourceMessage>, ReadError> {
        self.validate_address(address)?;
        self.latest_message(
            &address.native_session_id,
            "assistant",
            "herder-last-assistant".into(),
        )
        .await
    }

    async fn latest_message(
        &self,
        session_id: &str,
        kind: &str,
        request_id: String,
    ) -> Result<Option<SourceMessage>, ReadError> {
        let path = format!("/api/session/{session_id}/message?order=desc&limit=50&type={kind}");
        let response = self
            .connection
            .request(request_id, Method::GET, &path)
            .map_err(map_connection_error)?
            .send()
            .await
            .map_err(|error| ReadError(error.to_string()))?;
        if response.status() == StatusCode::UNAUTHORIZED {
            return Err(ReadError(
                "OpenCode message history rejected the configured identity".into(),
            ));
        }
        if !response.status().is_success() {
            return Err(ReadError(format!(
                "OpenCode message history returned HTTP {}",
                response.status().as_u16()
            )));
        }
        let value = response
            .json::<serde_json::Value>()
            .await
            .map_err(|error| ReadError(error.to_string()))?;
        let wire = parse_message_list(value, session_id)?;
        let Some(message) = wire.data.into_iter().find_map(|message| match message {
            MessageWire::User { id, time, text } if kind == "user" => Some(SourceMessage {
                text,
                turn_id: None,
                time: Some(time.created.to_string()),
                partial: None,
                truncated: None,
                message_id: Some(id),
                reply_to_input_id: None,
            }),
            MessageWire::Assistant {
                id, time, content, ..
            } if kind == "assistant" => Some(SourceMessage {
                text: content
                    .into_iter()
                    .filter_map(|part| match part {
                        AssistantContentWire::Text { text } => Some(text),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join(""),
                turn_id: None,
                time: Some(time.created.to_string()),
                partial: time.completed.map(|_| false),
                truncated: None,
                message_id: Some(id),
                reply_to_input_id: None,
            }),
            _ => None,
        }) else {
            return Ok(None);
        };
        Ok(Some(message))
    }

    pub(super) fn validate_address(&self, address: &SessionAddress) -> Result<(), ReadError> {
        if address.instance != *self.connection.instance()
            || !valid_native_session_id(&address.native_session_id)
        {
            return Err(ReadError(
                "OpenCode session address does not belong to this instance".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn project_session(
        &self,
        session: SessionWire,
    ) -> Result<OpenCodeSession, ReadError> {
        if !valid_native_session_id(&session.id) {
            return Err(ReadError(
                "OpenCode returned a session ID outside its native ID namespace".into(),
            ));
        }
        Ok(OpenCodeSession {
            title: session.title,
            address: SessionAddress {
                instance: self.connection.instance().clone(),
                native_session_id: session.id,
            },
            parent_session_id: session.parent_id,
            project_id: session.project_id,
            outcome: session.outcome,
            needs_permission: session.needs_permission,
            model: session.model.and_then(SessionModelWire::qualified_id),
            time: OpenCodeSessionTime {
                created: session.time.created,
                updated: session.time.updated,
                busy: session.time.busy,
                idle: session.time.idle,
                archived: session.time.archived,
            },
            directory: session.location.directory,
        })
    }
}
