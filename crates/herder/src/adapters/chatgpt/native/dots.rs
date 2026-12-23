//! The Dot side of the ChatGPT page (effects only): run one `dots.js` operation, list the account's
//! Dots, read a room, and send into the Dot page that is open in the tab. Decisions live in
//! `chatgpt/dots.rs`.
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::{Instant, sleep};

use super::super::{ChatGptReadError, ChatGptReader, NormalizedMessage, dots, passive::ConversationSnapshot, throttle};
use super::{NATIVE, ORIGIN, native_id, rendered};
use std::collections::HashSet;
use crate::adapters::browser::{BrowserActivity, BrowserSubmitError, Refusal};

const DOTS: &str = super::dots_page::PAGE;
/// How long a clicked message may take to show up in the room before the send is unknown.
const RECEIPT_WINDOW: Duration = Duration::from_secs(20);
const RECEIPT_POLL: Duration = Duration::from_millis(500);
/// The Dot page mounts its composer a while after the URL is already the Dot's (1-3 s live).
const COMPOSER_WINDOW: Duration = Duration::from_secs(15);
const COMPOSER_POLL: Duration = Duration::from_millis(250);
/// How long a tab reuses the account's Dot list before it asks again.
const DOT_LIST_REUSE_MS: u64 = 600_000;

/// Provider requests go through the profile's gate: `None` means "no gate here" (go on), an `Err`
/// that the profile is cooling down. Room reads and the Dot list only respect a 429 cooldown: the
/// 15 s gap guards conversation fetches, and the autopilot's chat reads keep it taken most of the
/// time, so a gapped Dot read would miss about every second try (pro100, 20.12).
async fn gate(reader: &ChatGptReader) -> Result<Option<std::fs::File>, ChatGptReadError> {
    if !reader.cdp.is_bezbrowser() {
        return Ok(None);
    }
    match throttle::admission(&reader.cdp.identity().browser_context_id).await {
        Some(Some(file)) => Ok(Some(file)),
        Some(None) => Err(ChatGptReadError::ProviderStatus(429)),
        None => Ok(None),
    }
}

impl ChatGptReader {
    async fn dots_op(&mut self, op: &str, mut args: Value, file: Option<std::fs::File>) -> Result<Value, ChatGptReadError> {
        args["op"] = json!(op);
        args["scope"] = json!(self.account_scope);
        // The page's own account pin stands in for a session request.
        args["cachePolicy"] = json!({"maxAge": 30_000, "reuse": 15_000});
        let expression = || format!("/* herder.chatgpt.{op} */\n({NATIVE})({DOTS},\n{args})");
        let mut result = self.cdp.site(op, args.clone(), expression).await.map_err(ChatGptReadError::Cdp)?;
        rendered::validate(&result, &self.account_scope)?;
        match (result["error"].as_str(), file) {
            (None, Some(file)) if result["network"] == true => {
                let _ = throttle::success(file);
            }
            (Some("provider"), Some(file)) if result["status"] == 429 => {
                let _ = throttle::block(file, result["retryAfter"].as_str(), op);
            }
            _ => {}
        }
        match result["error"].as_str() {
            None => result.get_mut("value").map(Value::take).ok_or(ChatGptReadError::InvalidResponse),
            Some("provider") => Err(ChatGptReadError::ProviderStatus(
                result["status"].as_u64().and_then(|s| u16::try_from(s).ok()).unwrap_or(0),
            )),
            Some("preflight") => Err(ChatGptReadError::ComposerPreflight(Refusal::composer(result["blocker"].as_str()))),
            Some(_) => Err(ChatGptReadError::InvalidResponse),
        }
    }

    /// The account's chats (`/c/<id>`) and Dots, Dots first.
    pub async fn list_native_ids(&mut self, limit: usize) -> Result<Vec<String>, ChatGptReadError> {
        let limit = limit.min(1000);
        let chats = self.native("list", json!({"limit": limit})).await.and_then(|value| {
            let ids: Vec<String> = serde_json::from_value(value).map_err(|_| ChatGptReadError::InvalidResponse)?;
            let mut seen = HashSet::new();
            if ids.len() > limit || ids.iter().any(|id| !native_id(id) || !seen.insert(id)) {
                return Err(ChatGptReadError::InvalidResponse);
            }
            Ok(ids)
        });
        // The account's Dots lead the list (fail open: none when they cannot be listed now).
        let dots = if self.cdp.is_extension() { Vec::new() } else { self.dot_sessions().await };
        dots::listing(dots, chats, limit)
    }

    /// The account's Dots as sessions. Fail open: a Dot that cannot be listed now is left out.
    pub(in crate::adapters::chatgpt) async fn dot_sessions(&mut self) -> Vec<String> {
        let (file, denied) = match gate(self).await {
            Ok(file) => (file, false),
            Err(_) => (None, true),
        };
        match self.dots_op("dotList", json!({"gateDenied": denied, "reuseMs": DOT_LIST_REUSE_MS}), file).await {
            Ok(list) => dots::sessions(&list),
            Err(error) => {
                crate::qlog!("warning: chatgpt Dots not listed: {error:?}");
                Vec::new()
            }
        }
    }

    pub(in crate::adapters::chatgpt) async fn dot_snapshot(&mut self, remote: &str) -> Result<ConversationSnapshot, ChatGptReadError> {
        let tbo = dots::tbo_id(remote).ok_or(ChatGptReadError::InvalidResponse)?;
        let file = match gate(self).await {
            Ok(file) => file,
            // No request now: the Dot page open in this tab still shows the room.
            Err(error) => {
                let rows = self.dots_op("dotRows", json!({"tbo": tbo}), None).await.map_err(|_| error)?;
                return Ok(ConversationSnapshot { messages: dots::rendered(&rows["rows"]), omitted: Some(true), contiguous_tail_start: None });
            }
        };
        let value = self.dots_op("dotRead", json!({"tbo": tbo}), file).await?;
        let own = dots::owner(&value["tbo"]).ok_or(ChatGptReadError::InvalidResponse)?;
        let messages: Vec<NormalizedMessage> = dots::messages(&value["page"], own);
        Ok(ConversationSnapshot {
            omitted: Some(dots::more_before(&value["page"])),
            contiguous_tail_start: None,
            messages,
        })
    }

    /// A messaging room takes a message at any time.
    pub(in crate::adapters::chatgpt) fn dot_activity() -> BrowserActivity {
        BrowserActivity::Idle
    }

    /// Type `text` into the Dot page open in this tab, press Send, and wait for the room to show it.
    /// Before the click every failure is `BeforeSend`/`Refused`; after it, only a receipt proves the
    /// send and its absence is `Unknown` (never retried here).
    pub(in crate::adapters::chatgpt) async fn submit_dot(&mut self, remote: &str, text: &str) -> Result<(String, String), BrowserSubmitError> {
        use BrowserSubmitError::{BeforeSend, Refused};
        let tbo = dots::tbo_id(remote).ok_or(BeforeSend)?;
        let page = format!("{ORIGIN}{}", dots::path(remote));
        if self.cdp.href().await.ok().as_ref().and_then(Value::as_str) != Some(page.as_str()) {
            return Err(BeforeSend);
        }
        let before = self.mounted_composer(&tbo).await.map_err(|_| BeforeSend)?;
        let draft = match dots::composer_plan(&before) {
            dots::ComposerPlan::Ready => None,
            dots::ComposerPlan::Unavailable => return Err(Refused(Refusal::Editor)),
            dots::ComposerPlan::SaveDraft(draft) => {
                // Somebody's draft: take it out (only that exact text), send ours, then put it back.
                let cleared = self.dots_op("dotClear", json!({"tbo": tbo, "text": draft}), None).await;
                if !cleared.is_ok_and(|v| v["cleared"] == true) {
                    return Err(Refused(Refusal::ForeignDraftSaveFailed));
                }
                crate::qlog!("warning: chatgpt Dot draft saved for the send; it is put back afterwards");
                Some(draft)
            }
        };
        let outcome = self.type_and_send_dot(&tbo, text, &before["rows"]).await;
        if let Some(draft) = draft
            && !self.restore_dot_draft(&tbo, &draft).await
        {
            crate::qlog!("warning: chatgpt Dot draft was not put back: {} chars", draft.chars().count());
        }
        outcome.map(|id| (remote.to_owned(), id))
    }

    /// The composer state once the page has mounted it, or the last state seen after the window.
    async fn mounted_composer(&mut self, tbo: &str) -> Result<Value, ChatGptReadError> {
        let deadline = Instant::now() + COMPOSER_WINDOW;
        loop {
            let state = self.dots_op("dotComposer", json!({"tbo": tbo}), None).await?;
            if dots::composer_plan(&state) != dots::ComposerPlan::Unavailable || Instant::now() >= deadline {
                return Ok(state);
            }
            sleep(COMPOSER_POLL).await;
        }
    }

    async fn type_dot(&mut self, tbo: &str, text: &str, ticket: &str) -> Result<(), ChatGptReadError> {
        if !self.cdp.is_bezbrowser() {
            return self.dots_op("dotFill", json!({"tbo": tbo, "text": text}), None).await.map(|_| ());
        }
        let args = json!({"op": "dotComposer", "tbo": tbo, "scope": self.account_scope, "cdpInput": true,
            "text": text, "ticket": ticket, "cachePolicy": {"maxAge": 30_000, "reuse": 15_000}});
        let fill = format!("/* herder.chatgpt.dotFill */\n({NATIVE})({DOTS},\n{args})");
        self.cdp.site("fill", args, || fill).await.map(|_| ()).map_err(ChatGptReadError::Cdp)
    }

    async fn type_and_send_dot(&mut self, tbo: &str, text: &str, before: &Value) -> Result<String, BrowserSubmitError> {
        use BrowserSubmitError::{BeforeSend, Refused, Unknown};
        let ticket = format!("dot-{}", before.as_array().map_or(0, Vec::len));
        self.type_dot(tbo, text, &ticket).await.map_err(|_| BeforeSend)?;
        let click = self.dots_op("dotClick", json!({"tbo": tbo, "text": text}), None).await.map_err(|error| match error {
            ChatGptReadError::ComposerPreflight(reason) => Refused(reason),
            _ => Unknown,
        })?;
        if click["clicked"] != true {
            crate::qlog!("warning: chatgpt Dot send not clicked: {}", click["reason"]);
            return Err(BeforeSend);
        }
        let deadline = Instant::now() + RECEIPT_WINDOW;
        while Instant::now() < deadline {
            sleep(RECEIPT_POLL).await;
            if let Ok(rows) = self.dots_op("dotRows", json!({"tbo": tbo}), None).await
                && let Some(id) = dots::receipt(before, &rows["rows"], text)
            {
                return Ok(id);
            }
        }
        Err(Unknown)
    }

    /// Put a saved draft back into the Dot composer, only while it is empty (best effort).
    async fn restore_dot_draft(&mut self, tbo: &str, draft: &str) -> bool {
        let Ok(state) = self.dots_op("dotComposer", json!({"tbo": tbo}), None).await else { return false };
        dots::composer_plan(&state) == dots::ComposerPlan::Ready && self.type_dot(tbo, draft, "dot-draft").await.is_ok()
    }
}
