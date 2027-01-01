use super::*;

impl Sessions {
    pub(in crate::adapters::browser) fn unknown_local_history(config: &Config, id: &str) -> bool {
        config.provider == Provider::ChatGpt
            && matches!(config.provider.parse_id(id), Ok(SessionId::Draft(key))
                if Self::store(config).unknown_history(&key).unwrap_or(false))
    }

    pub(in crate::adapters::browser) async fn get(&mut self, config: &Config, id: &str) -> Result<Value, RpcError> {
        match config.provider.parse_id(id)? {
            SessionId::Remote(remote) => {
                if super::tasks::known(config, remote).is_some() {
                    return Self::listed_row(config, id).ok_or(RpcError::Missing);
                }
                let activity = self.activity(config, remote, None).await?;
                let mut row = session(config, id, remote, activity, Some(remote));
                super::tasks::decorate(config, remote, &mut row);
                if activity == BrowserActivity::Busy && let Some(reason) = Self::text_stopped(config) {
                    row["textCommandsStopped"] = json!(reason);
                }
                Ok(row)
            }
            SessionId::Draft(key) => {
                self.anchor.verify_scope(config).await?;
                let mut draft = self.drafts.get(&key).map_err(stored_error)?;
                // A status read retries the binding of an uncertain first send (rate-limited by text_binding).
                if draft.remote_id.is_none() && draft.state == DraftState::Uncertain && self.retry_binding(config, &key).await {
                    draft = self.drafts.get(&key).map_err(stored_error)?;
                }
                let activity = match &draft.remote_id {
                    Some(remote) => self.activity(config, remote, draft.target_id.as_deref()).await?,
                    None => local_activity(&draft),
                };
                let mut row = session(config, id, &draft.title, activity, draft.remote_id.as_deref());
                declare_draft_attachment(config, id, &draft, &mut row);
                // Unknown because no tab shows the chat, or the tab that does cannot tell: a send can still open
                // or use the chat, so say so (the delivery side then treats the chat as cold instead of refusing
                // it for an unknown activity; the send's own preflight still refuses a busy chat).
                mark_openable(config, &draft, activity, &mut row);
                Ok(row)
            }
        }
    }

    pub(in crate::adapters::browser) async fn messages(
        &mut self,
        config: &Config,
        id: &str,
        limit: usize,
    ) -> Result<Value, RpcError> {
        match config.provider.parse_id(id)? {
            SessionId::Remote(remote) => match super::tasks::known(config, remote) {
                Some(seen) => self.task_messages(config, remote, &seen, id, limit).await,
                None => self.messages_for_remote(config, remote, id, limit).await,
            },
            SessionId::Draft(key) => {
                let draft = self.drafts.get(&key).map_err(stored_error)?;
                if let Some(remote) = &draft.remote_id {
                    let read = self.messages_for_remote(config, remote, id, limit).await;
                    if let Ok(rows) = &read && !self.text_running(remote) {
                        // Don't grow the RPC's future with the optional tab cleanup.
                        Box::pin(super::completed::router_tab::close_after_answer(config, &draft, rows))
                            .await;
                    }
                    return read;
                }
                self.anchor.verify_scope(config).await?;
                if draft.state == DraftState::Pending {
                    return Ok(json!([]));
                }
                // Old unbound ChatGPT drafts without a saved attempt have no local
                // message history. Keep their uncertain state and do not infer a chat.
                if config.provider == Provider::ChatGpt
                    && draft.state == DraftState::Uncertain
                    && draft.chatgpt_attempt.is_none()
                    && draft.zai_attempt.is_none()
                    && draft.first_message.is_none()
                {
                    return Ok(json!([]));
                }
                // An uncertain send may have been bound by the page since; read it from there.
                if draft.state == DraftState::Uncertain && self.retry_binding(config, &key).await {
                    let bound = self.drafts.get(&key).map_err(stored_error)?;
                    if let Some(remote) = &bound.remote_id {
                        return self.messages_for_remote(config, remote, id, limit).await;
                    }
                }
                if stale_draft(draft.state, draft.remote_id.as_deref(), self.drafts.idle_for(&key)) {
                    // An uncertain send that never got a chat and has not changed for a day will not get one: the caller
                    // is told to ask again much later instead of every two seconds.
                    return Err(RpcError::Paused("draft_stale", STALE_DRAFT_RETRY_MS));
                }
                Err(RpcError::Unavailable)
            }
        }
    }

    pub(in crate::adapters::browser) async fn recovery_boundary(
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
        if config.provider == Provider::ChatGpt && config.bezbrowser.is_some() {
            // The bridge reads messages from the selected page's cache. The
            // failed turn and its exact user parent must be read on one route.
            if let Some((route, page)) = &mut self.writer
                && route == remote
                && page.on_route(config.provider, remote).await == Ok(true)
            {
                return Self::recovery_on_page(page, remote, id).await;
            }
            if self.anchor.on_route(config.provider, remote).await == Ok(true) {
                return Self::recovery_on_page(&mut self.anchor, remote, id).await;
            }
            // A closed chat does not have observed recovery evidence. This
            // read must not open a tab, or claim a protected running turn.
            let Some(mut page) = super::completed::mounted_page(config, remote).await? else {
                return Ok(Value::Null);
            };
            let result = Self::recovery_on_page(&mut page, remote, id).await;
            page.release().await;
            return result;
        }
        Self::recovery_on_page(&mut self.anchor, remote, id).await
    }

    async fn recovery_on_page(page: &mut Page, remote: &str, id: &str) -> Result<Value, RpcError> {
        let mut value = page.recovery_boundary(remote).await?;
        if value.is_null() {
            return Ok(value);
        }
        let messages = page.messages(remote, id, 200).await?;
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
    pub(in crate::adapters::browser) async fn zai_receipt_messages(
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

    pub(in crate::adapters::browser) fn keep_accepted(&mut self, id: &str, input: &str, message: &str) {
        self.accepted.keep(id, input, message);
    }

    /// The row of a message this runner knows to be in the chat: from its own send, or from the draft that opened the chat.
    /// It reads no page.
    pub(in crate::adapters::browser) fn confirmed_row(&self, config: &Config, id: &str, message: &str) -> Option<Value> {
        let opened = || match config.provider.parse_id(id).ok()? {
            SessionId::Draft(key) => {
                let draft = self.drafts.get(&key).ok()?;
                (draft.state == DraftState::Admitted && draft.first_message.as_deref() == Some(message)).then_some(())
            }
            SessionId::Remote(_) => None,
        };
        (self.accepted.holds(id, message) || opened().is_some())
            .then(|| json!([{"id":message,"nativeMessageId":message,"role":"user","sessionId":id}]))
    }

    /// The first message of a draft whose own first send was this input, from the draft journal. It reads no page.
    pub(in crate::adapters::browser) fn draft_receipt(config: &Config, id: &str, input: &str) -> Option<String> {
        let SessionId::Draft(key) = config.provider.parse_id(id).ok()? else { return None };
        let draft = Self::store(config).get(&key).ok()?;
        (draft.state == DraftState::Admitted && draft.chatgpt_attempt.as_ref().is_some_and(|a| a.input == input))
            .then_some(draft.first_message)
            .flatten()
    }

    pub(in crate::adapters::browser) async fn chatgpt_receipt_messages(
        &mut self,
        config: &Config,
        id: &str,
        input: &str,
    ) -> Result<Value, RpcError> {
        let journaled = || match self.drafts.sent(id, input) {
            Ok(Some(super::super::drafts::SendRecord { state: super::super::drafts::SendState::Accepted, message, .. })) => message,
            _ => None,
        };
        if let Some(message) = self.accepted.message(id, input).map(str::to_owned).or_else(journaled) {
            return Ok(json!([{"id":message,"nativeMessageId":message,"role":"user","sessionId":id,"inputId":input}]));
        }
        let deadline = receipt_read_deadline(Instant::now());
        if let SessionId::Draft(key) = config.provider.parse_id(id)? {
            if self.drafts.get(&key).is_ok_and(|d| foreign_draft::receipt_input_matches(d.chatgpt_attempt.as_ref().map(|a| a.input.as_str()), input)) { self.recover_foreign_on_access(config, &key).await; }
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
                // The page of an open tab may already say which chat this is (no request; at most every 30 s).
                if remote.is_none() && self.retry_binding(config, &key).await
                    && let Ok(bound) = self.drafts.get(&key)
                    && let (Some(message), true) = (bound.first_message.as_deref(), bound.remote_id.is_some())
                {
                    return Ok(json!([{"id":message,"nativeMessageId":message,"role":"user","sessionId":id,"inputId":input}]));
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
                    // It ends by itself at the deadline, so a tab it attached is released, not dropped with its lease.
                    && let Ok(rows) = self.chatgpt_attempt_messages(config, route, id, &attempt, ticket, deadline).await
                    && let Some(mut row) =
                        Self::exact_chatgpt_row(&rows, &attempt.text, &attempt.boundary)
                {
                    let message = row["id"].as_str().ok_or(RpcError::Unavailable)?;
                    self.drafts
                        .bind(&key, route, message, &target)
                        .map_err(stored_error)?;
                    self.restore_confirmed_foreign(config, &key, Some(&attempt.text)).await;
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

    pub(super) fn recovery_attempt<'a>(draft: &'a Draft, input: &str) -> Option<&'a ChatGptAttempt> {
        (draft.state == DraftState::Uncertain)
            .then_some(draft.chatgpt_attempt.as_ref())
            .flatten()
            .filter(|attempt| attempt.input == input)
    }

    pub(super) fn exact_chatgpt_row(rows: &Value, text: &str, boundary: &[String]) -> Option<Value> {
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

    pub(super) fn chatgpt_text_matches(row: &Value, expected: &str) -> bool {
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

    pub(super) async fn chatgpt_attempt_messages(
        &mut self,
        config: &Config,
        remote: &str,
        id: &str,
        attempt: &ChatGptAttempt,
        ticket: &str,
        deadline: Instant,
    ) -> Result<Value, RpcError> {
        let target = attempt.target.as_str();
        if self.anchor.target() == target && self.anchor.on_route(config.provider, remote).await? {
            return Self::confirmed_history(&mut self.anchor, remote, id, attempt, ticket, deadline).await;
        }
        if let Some((route, page)) = self.writer.as_mut()
            && route == remote
            && page.target() == target
            && page.on_route(config.provider, remote).await?
        {
            return Self::confirmed_history(page, remote, id, attempt, ticket, deadline).await;
        }
        let mut page = Page::attach(config, target).await?;
        let result = match page.on_route(config.provider, remote).await {
            Ok(true) => Self::confirmed_history(&mut page, remote, id, attempt, ticket, deadline).await,
            Ok(false) => Err(RpcError::Identity),
            Err(error) => Err(error),
        };
        page.release().await;
        result
    }

    pub(super) async fn confirmed_history(
        page: &mut Page, remote: &str, session: &str, attempt: &ChatGptAttempt, ticket: &str, deadline: Instant,
    ) -> Result<Value, RpcError> {
        let Page::ChatGpt(reader) = page else { return Err(RpcError::Identity) };
        let (_, message) = reader.confirm_submission(None, Some(remote), ticket, &attempt.text, &attempt.boundary, deadline)
            .await.map_err(|_| RpcError::Unavailable)?;
        let mut rows = page.messages(remote, session, 200).await?;
        rows.as_array_mut().ok_or(RpcError::Unavailable)?.retain(|row| row["id"] == message);
        Ok(rows)
    }

    /// A pending draft has no provider conversation. An unsettled draft cannot
    /// be inferred from the current tab, even when it happens to be busy.
    pub(super) fn bound_route(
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

}

/// An unknown activity of a ChatGPT chat is "openable", not "refuse it": see the comment where `get` calls this.
pub(super) fn mark_openable(config: &Config, draft: &Draft, activity: BrowserActivity, row: &mut Value) {
    if draft.remote_id.is_some()
        && activity == BrowserActivity::Unknown
        && config.provider == Provider::ChatGpt
        && config.bezbrowser.is_some()
    {
        row["meta"]["noOpenTab"] = json!(true);
    }
}

/// How long a caller is told to wait before asking again about a stale draft.
pub(super) const STALE_DRAFT_RETRY_MS: u64 = 300_000;
const STALE_DRAFT_AFTER: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// Pure: a draft whose send was never confirmed, that has no chat, and whose record has not changed for a day.
pub(super) fn stale_draft(state: DraftState, remote: Option<&str>, idle: Option<std::time::Duration>) -> bool {
    state == DraftState::Uncertain && remote.is_none() && idle.is_some_and(|idle| idle >= STALE_DRAFT_AFTER)
}

#[test]
fn table_only_an_old_unconfirmed_draft_without_a_chat_is_stale() {
    let day = std::time::Duration::from_secs(24 * 3600);
    for (state, remote, idle, expected) in [
        (DraftState::Uncertain, None, Some(day), true),
        (DraftState::Uncertain, None, Some(day - std::time::Duration::from_secs(1)), false),
        (DraftState::Uncertain, None, None, false),
        (DraftState::Uncertain, Some("chat"), Some(day), false),
        (DraftState::Pending, None, Some(day), false),
        (DraftState::Admitted, None, Some(day), false),
    ] {
        assert_eq!(stale_draft(state, remote, idle), expected, "{state:?} {remote:?} {idle:?}");
    }
}
