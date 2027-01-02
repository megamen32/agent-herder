//! Browser RPC runner: per-connection state and method dispatch.

use super::super::{BrowserSubmitError, Config, drafts::SendState, Provider, RecoveryInput, sessions::{CloseProgress, Sessions, site_archive, tasks}};
use super::capabilities::*;
use super::options::*;
use super::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;

pub(super) struct Runner {
    pub(super) config: Config,
    pub(super) initialized: bool,
    pub(super) ready: bool,
    pub(super) sessions: Option<Sessions>,
    /// Next autonomous open and previous pause in seconds, only while a chat needs a browser.
    pub(super) reopen: Option<(tokio::time::Instant, u64)>,
    pub(super) closing: CloseProgress,
}

fn reopen_pause(previous: u64) -> u64 {
    previous.saturating_mul(2).clamp(30, 300)
}

/// Whether the runner holds one tab of its own for every call. ChatGPT's calls choose their tab themselves.
fn keeps_own_anchor(provider: Provider, bezbrowser: bool) -> bool {
    bezbrowser && provider != Provider::ChatGpt
}

/// A browser or a tab that is gone may be back at the next call; a page of another account is a refusal.
fn may_come_back(error: &RpcError) -> bool {
    matches!(error, RpcError::Unavailable | RpcError::Missing)
}

/// What a call answers when the runner has no tab for it.
#[derive(Debug, PartialEq, Eq)]
enum NoAnchor {
    /// Nothing was sent, whatever the reason: said so, or the owner holds the send as an unknown outcome.
    NotSent,
    /// The list has a form without a browser: the chats that herder itself keeps.
    ListKept,
    Fail,
}

fn without_anchor(method: &str, error: &RpcError) -> NoAnchor {
    match method {
        "sendMessage" => NoAnchor::NotSent,
        "listSessions" if may_come_back(error) => NoAnchor::ListKept,
        _ => NoAnchor::Fail,
    }
}

pub(super) fn account_sync(config: &Config, params: &Value) -> Result<Value, RpcError> {
    if !config.has_session_waits() { return Err(RpcError::Unsupported); }
    if let Some(limits) = params.get("limits") {
        crate::adapters::deepseek::pace::configure(&config.scope, limits).map_err(|_| RpcError::Protocol)?;
    }
    Ok(json!({"wait":config.session_wait(""),"hostId":config.identity.node_id}))
}

impl Runner {
    pub(super) fn resume_kept(&mut self) {
        self.reopen = Sessions::kept_text_runs(&self.config).then(|| (tokio::time::Instant::now(), 0));
    }

    pub(super) async fn reopen_kept(&mut self) {
        let Some((due, _)) = self.reopen else { return };
        if tokio::time::Instant::now() < due { return; }
        if !Sessions::kept_text_runs(&self.config) {
            self.reopen = None;
            return;
        }
        // hold_anchor schedules the next attempt on failure, including after a caller lost the tab.
        let _ = Box::pin(self.hold_anchor()).await;
    }

    /// Opens the runner's tab, or a new one when Chrome was restarted or somebody closed it.
    async fn hold_anchor(&mut self) -> Result<(), RpcError> {
        if let Some(sessions) = &mut self.sessions {
            let result = sessions.verify_anchor(&self.config).await;
            return match result {
                Ok(()) => Ok(()),
                Err(error) => Box::pin(self.recover_anchor(error)).await,
            };
        }
        Box::pin(self.replace_anchor()).await
    }

    /// The caller already verified the anchor. Keep account and permission failures intact.
    pub(super) async fn recover_anchor(&mut self, error: RpcError) -> Result<(), RpcError> {
        if !may_come_back(&error) { return Err(error); }
        Box::pin(self.replace_anchor()).await
    }

    async fn replace_anchor(&mut self) -> Result<(), RpcError> {
        if let Some(gone) = self.sessions.take() {
            gone.close().await;
            self.resume_kept();
        }
        let opened = Sessions::open(&self.config).await;
        if opened.is_err() && let Some((_, previous)) = self.reopen {
            let pause = reopen_pause(previous);
            self.reopen = Some((tokio::time::Instant::now() + std::time::Duration::from_secs(pause), pause));
        }
        self.sessions = Some(opened?);
        self.reopen = None;
        Ok(())
    }

    pub(super) async fn dispatch_once(
        &mut self,
        method: &str,
        params: &Value,
    ) -> Result<Value, RpcError> {
        let config = &self.config;
        if method == "initialize" {
            if self.initialized
                || params["ahapVersion"] != "0.1"
                || params["harness"] != config.provider.name()
            {
                return Err(RpcError::Protocol);
            }
            self.initialized = true;
            // Browser owners defer `init` until the first request, which may never come.
            self.resume_kept();
            return Ok(capabilities(&self.config));
        }
        if !self.initialized {
            return Err(RpcError::Protocol);
        }
        if method == "accountSync" { return account_sync(config, params); }
        if method == "shutdown" {
            self.closing.shutdown(&mut self.sessions).await?;
            return Ok(Value::Null);
        }
        if !methods::available(config.provider, config.bezbrowser.is_some()).contains(&method) {
            return Err(RpcError::Unsupported);
        }
        if method == "init" {
            if self.ready {
                return Err(RpcError::Protocol);
            }
            // Through bezbrowser the browser may be closed now and open later: the first call that needs it opens the tab.
            // A failure here would end the runner, and its owner starts no other one.
            if config.bezbrowser.is_none() && self.sessions.is_none() {
                self.sessions = Some(Sessions::open(config).await?);
            }
            self.ready = true;
            return Ok(Value::Null);
        }
        if !self.ready {
            return Err(RpcError::Protocol);
        }
        let confirmation = if method == "getSessionMessages" {
            params.get("confirmMessageId").map(|value| {
                value.as_str().filter(|id| {
                    !id.trim().is_empty() && id.trim() == *id && id.len() <= 4096
                        && !id.chars().any(char::is_control)
                }).ok_or(RpcError::Invalid)
            }).transpose()?
        } else {
            None
        };
        if method == "getMessageAdmission" {
            return super::admission::lookup(config, params).await;
        }
        // A send of an input the journal holds is answered before any tab: it is never clicked twice.
        if method == "sendMessage" && let Some(answer) = super::admission::journaled(config, params).await {
            return Ok(answer);
        }
        if method == "getSession" && params.pointer("/options/attachmentDeliveryOnly") == Some(&Value::Bool(true)) {
            return super::super::sessions::attachment_metadata(config, session_id(params)?);
        }
        if config.provider == Provider::ChatGpt && matches!(method, "archiveSession" | "unarchiveSession") {
            return site_archive::want(config, session_id(params)?, method == "archiveSession");
        }
        if matches!(method, "listExtensions" | "applyExtension") {
            return super::super::extensions::dispatch(config, method, params).await;
        }
        if method == "watchdogObserve" {
            return watchdog::observe(config, params, self.sessions.as_mut()).await;
        }
        if method == "getArchiveObservation" {
            let id = session_id(params)?;
            let remote = Sessions::cached_route(config, id)?;
            // Reuse captured, confirmed stream events, never open, navigate, or claim a tab.
            let rows = super::super::stream_rows::of(config, &remote, id, 2).await
                .unwrap_or_else(|| json!([]));
            return message_response(rows, true);
        }
        if method == "getSession" && config.has_session_waits() {
            let id = session_id(params)?;
            if let Some(row) = Sessions::listed_row(config, id).or_else(|| Sessions::local_row(config, id).ok())
                && row["meta"]["wait"].is_object() { return Ok(row); }
        }
        if let Some(wait) = config.session_wait("") && wait["readsPaused"] == true {
            if method == "getRawTranscript" {
                return Err(RpcError::Unavailable);
            }
            if method == "listSessions" {
                return super::serve::busy_read(config, method, params).unwrap_or(Err(RpcError::Unavailable));
            }
            if method == "getSessionMessages" && params.get("recoverInputId").is_none() && params.get("confirmMessageId").is_none() {
                Sessions::cached_route(config, session_id(params)?)?;
                return Ok(json!({"messages":[],"index_observations":[],"wait":wait}));
            }
        }
        if method == "getRawTranscript" {
            super::super::sessions::dot_room_id(config.provider, session_id(params)?)?;
        }
        if keeps_own_anchor(config.provider, config.bezbrowser.is_some())
            || (method == "getSessionMessages" && self.sessions.as_ref().is_some_and(Sessions::text_runs_wait)) {
            if let Err(error) = self.hold_anchor().await {
                if matches!(error, RpcError::Paused(..)) {
                    if method == "listSessions" {
                        return super::serve::busy_read(&self.config, method, params).unwrap_or(Err(error));
                    }
                    return Err(error);
                }
                match without_anchor(method, &error) {
                    NoAnchor::NotSent => return methods::cold_refusal(self.config.provider, params),
                    NoAnchor::ListKept => (),
                    NoAnchor::Fail => return Err(error),
                }
            }
        }
        let config = &self.config;
        if method == "listSessions" {
            let options = params.get("options");
            if options.is_some_and(|v| !v.is_object()) {
                return Err(RpcError::Invalid);
            }
            if let Some(cwd) = options.and_then(|o| o.get("cwd")) {
                let path = Path::new(cwd.as_str().ok_or(RpcError::Invalid)?);
                if !path.is_absolute() {
                    return Err(RpcError::Invalid);
                }
                if path != config.cwd {
                    return Ok(json!([]));
                }
            }
            if options.is_some_and(|o| o["inventory"] == true) {
                return Ok(Sessions::inventory(config).await);
            }
            let limit = limit(options.and_then(|v| v.get("limit")), 100, super::methods::LISTED)?;
            if config.provider == Provider::ChatGpt && config.bezbrowser.is_some() {
                // Pick up sidebar titles already observed by the browser; this makes no site request.
                super::super::seen_chats::refresh(config).await;
            }
            if self.sessions.is_none() {
                match Sessions::open_read_only(config).await {
                    Ok(sessions) => self.sessions = Some(sessions),
                    Err(RpcError::Unavailable | RpcError::Missing) => {
                        return Sessions::listing(config, limit, Vec::new());
                    }
                    Err(error) => return Err(error),
                }
            }
            return self
                .sessions
                .as_mut()
                .ok_or(RpcError::Protocol)?
                .list(config, limit)
                .await;
        }
        if method == "getSession" && let Some(row) = Sessions::untouched_row(config, session_id(params)?).await {
            return Ok(row);
        }
        if method != "createSession" && method != "getSession" && tasks::refuses(config, session_id(params)?, method) {
            return Err(RpcError::Unsupported);
        }
        if method == "sendMessage" {
            site_archive::before_send(config, self.sessions.as_mut(), session_id(params)?).await;
        }
        if self.sessions.is_none() && method != "createSession" {
            self.sessions = Some(
                match Sessions::for_request(config, &tasks::tab_of(config, session_id(params)?), method == "sendMessage")
                    .await
                {
                    Err(RpcError::Missing) if method == "getSession" => return Ok(Value::Null),
                    Err(RpcError::Missing | RpcError::Unavailable | RpcError::Identity)
                        if method == "sendMessage" =>
                    {
                        return methods::cold_refusal(config.provider, params);
                    }
                    result => result?,
                },
            );
        }
        if method == "createSession" {
            let options = &params["options"];
            let title = options["name"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or(RpcError::Invalid)?;
            if !options["cwd"]
                .as_str()
                .is_some_and(|s| Path::new(s).is_absolute())
            {
                return Err(RpcError::Invalid);
            }
            if self.sessions.is_none() {
                self.sessions = Some(Sessions::open(config).await?);
            }
            let sessions = self.sessions.as_mut().ok_or(RpcError::Protocol)?;
            if options.get("parent").is_some() {
                return sessions.create_reply(config, options, title).await;
            }
            return sessions.create(config, title).await;
        }
        let sessions = self.sessions.as_mut().ok_or(RpcError::Protocol)?;
        match method {
            "chatgptBinding" => sessions.binding(config, session_id(params)?, params).await,
            "archiveSession" => sessions.archive(config, session_id(params)?).await,
            "getSession" => match sessions.get(config, session_id(params)?).await {
                Err(RpcError::Missing) => Ok(Value::Null),
                result => result,
            },
            "getRawTranscript" => sessions.export_dot(config, session_id(params)?).await,
            "getSessionMessages" => {
                let include_observation = match params.get("includeIndexObservation") {
                    None => false,
                    Some(value) => value.as_bool().ok_or(RpcError::Invalid)?,
                };
                if params
                    .get("limit")
                    .and_then(Value::as_u64)
                    .is_some_and(|n| n > 200)
                {
                    return Err(RpcError::Invalid);
                }
                let size = limit(params.get("limit"), 100, 200)?;
                if let Some(key) = params.get("recoverInputId") {
                    let key = key
                        .as_str()
                        .filter(|s| !s.is_empty() && s.len() <= 4096)
                        .ok_or(RpcError::Invalid)?;
                    let id = session_id(params)?;
                    let messages = match config.provider {
                        Provider::Zai => sessions.zai_receipt_messages(config, id, key, size).await,
                        Provider::DeepSeek => Ok(json!([])),
                        Provider::ChatGpt => {
                            sessions.chatgpt_receipt_messages(config, id, key).await
                        }
                    }?;
                    return message_response(messages, include_observation);
                }
                let id = session_id(params)?;
                if let Some(message) = confirmation
                    && let Some(rows) = sessions.confirmed_row(config, id, message)
                {
                    return message_response(rows, include_observation);
                }
                let mut messages = match sessions.messages(config, id, size).await {
                    // The reads of a running turn are kept off its tab: a turn whose end was lost must not hide the chat.
                    Err(RpcError::Unavailable) if super::stuck_turn::over_after_look(config, params, sessions).await => {
                        sessions.messages(config, id, size).await?
                    }
                    read => read?,
                };
                if let Some(message) = confirmation {
                    // A missing local receipt is not a negative result. Confirm
                    // only the requested user message in the selected history.
                    let rows = messages.as_array_mut().ok_or(RpcError::Unavailable)?;
                    rows.retain(|row| row["id"] == message && row["nativeMessageId"] == message
                        && row["sessionId"] == id && row["role"] == "user");
                    if rows.len() != 1 {
                        return Err(RpcError::Invalid);
                    }
                }
                message_response(messages, include_observation)
            }
            "getRecoveryBoundary" => {
                sessions
                    .recovery_boundary(config, session_id(params)?)
                    .await
            }
            "cancelTurn" => {
                let id = session_id(params)?;
                let input = native_id(params, "inputMessageId")?;
                let cancelled = sessions.cancel(config, id, input).await?;
                Ok(json!({"sessionId":id,"inputMessageId":input,"cancelled":cancelled}))
            }
            "getMessageAttachment" => {
                let id = session_id(params)?;
                let message = native_id(params, "messageId")?;
                let file = native_id(params, "attachmentId")?;
                let data = sessions.attachment(config, id, message, file).await?;
                data.validate().map_err(|_| RpcError::Unavailable)?;
                Ok(
                    json!({"sessionId":id,"messageId":message,"attachmentId":file,
                    "name":data.name,"mime_type":data.mime_type,"data_base64":data.data_base64}),
                )
            }
            "sendMessage" => {
                let id = session_id(params)?;
                let (text, key, files) = match send_options(config.provider, &params["options"]) {
                    Ok(parsed) => parsed,
                    // Nothing was sent: said so, instead of an error that the owner holds as an unknown outcome.
                    Err(RpcError::Invalid) => return Ok(methods::refused_options(config.provider, id, &params["options"])),
                    Err(error) => return Err(error),
                };
                let recovery = params
                    .get("expectedRecovery")
                    .map(|value| RecoveryInput::deserialize(value).map_err(|_| RpcError::Invalid))
                    .transpose()?;
                if recovery
                    .as_ref()
                    .is_some_and(|input| !input.valid() || !files.is_empty())
                {
                    return Err(RpcError::Invalid);
                }
                let mut result =
                    json!({"inputId":key,"sessionId":id,"harness":config.provider.name()});
                let journal = super::admission::Journal::start(config, id, key, text, &files);
                let admission = match sessions
                    .send_armed(
                        config,
                        id,
                        key,
                        text,
                        &files,
                        recovery.as_ref(),
                        model::send_model(&params["options"])?,
                        Some(&journal),
                    )
                    .await
                {
                    Ok(native) => {
                        journal.settle(config, SendState::Accepted, Some(&native));
                        sessions.keep_accepted(id, key, &native);
                        result["nativeInputMessageId"] = Value::String(native);
                        result["ok"] = Value::Bool(true);
                        result["admitted"] = Value::Bool(true);
                        "accepted"
                    }
                    Err(
                        error @ (BrowserSubmitError::BeforeSend | BrowserSubmitError::Refused(_)),
                    ) => {
                        journal.settle(config, SendState::NotSubmitted, None);
                        if config.has_session_waits() {
                            let chat = Sessions::cached_route(config, id).unwrap_or_default();
                            if let Some((code, ms)) = config.retry_delay(&chat) {
                                return Err(RpcError::NotSubmitted(code, ms));
                            }
                        }
                        result["reason"] = json!(error.refusal_reason());
                        result["ok"] = Value::Bool(false);
                        result["notSubmitted"] = Value::Bool(true);
                        "not_submitted"
                    }
                    Err(BrowserSubmitError::Unknown) => {
                        result["ok"] = Value::Bool(false);
                        result["admissionUnknown"] = Value::Bool(true);
                        result["retryable"] = Value::Bool(false);
                        "unknown"
                    }
                };
                result["admission"] = json!(admission);
                if let Some(warning) = sessions.take_foreign_warning() {
                    result["warning"] = warning;
                }
                Ok(result)
            }
            _ => super::super::sessions::handoff::dispatch(sessions, config, method, params).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_reopen_pause_grows_and_stops_at_five_minutes() {
        for (previous, next) in [(0, 30), (30, 60), (60, 120), (120, 240), (240, 300), (300, 300)] {
            assert_eq!(reopen_pause(previous), next);
        }
    }

    #[test]
    fn table_who_holds_one_tab_for_every_call() {
        for (provider, bezbrowser, holds) in [
            (Provider::DeepSeek, true, true),
            (Provider::Zai, true, true),
            (Provider::ChatGpt, true, false),
            (Provider::DeepSeek, false, false),
        ] {
            assert_eq!(keeps_own_anchor(provider, bezbrowser), holds);
        }
    }

    #[test]
    fn table_what_a_call_answers_without_a_tab() {
        for (method, error, answer) in [
            ("sendMessage", RpcError::Unavailable, NoAnchor::NotSent),
            ("sendMessage", RpcError::Identity, NoAnchor::NotSent),
            ("listSessions", RpcError::Missing, NoAnchor::ListKept),
            ("listSessions", RpcError::Identity, NoAnchor::Fail),
            ("getSessionMessages", RpcError::Unavailable, NoAnchor::Fail),
            ("createSession", RpcError::Unavailable, NoAnchor::Fail),
        ] {
            assert_eq!(without_anchor(method, &error), answer, "{method} {error:?}");
        }
    }

    #[test]
    fn another_account_is_not_a_browser_that_may_come_back() {
        for (error, back) in [(RpcError::Unavailable, true), (RpcError::Missing, true), (RpcError::Identity, false)] {
            assert_eq!(may_come_back(&error), back);
        }
    }
}
