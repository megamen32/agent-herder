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

/// Provider requests go through the profile's gate: `None` means "no gate here" (go on), an `Err`
/// that the profile is cooling down. A room read is also spaced like a conversation read; the Dot
/// list (one request per tab per ten minutes) only respects the cooldown.
async fn gate(reader: &ChatGptReader, op: &str) -> Result<Option<std::fs::File>, ChatGptReadError> {
    if !reader.cdp.is_bezbrowser() {
        return Ok(None);
    }
    let profile = &reader.cdp.identity().browser_context_id;
    let admission = if op == "read" { throttle::read_admission(profile, op).await } else { throttle::admission(profile).await };
    match admission {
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
        let (file, denied) = match gate(self, "list").await {
            Ok(file) => (file, false),
            Err(_) => (None, true),
        };
        match self.dots_op("dotList", json!({"gateDenied": denied}), file).await {
            Ok(list) => dots::sessions(&list),
            Err(error) => {
                eprintln!("warning: chatgpt Dots not listed: {error:?}");
                Vec::new()
            }
        }
    }

    pub(in crate::adapters::chatgpt) async fn dot_snapshot(&mut self, remote: &str) -> Result<ConversationSnapshot, ChatGptReadError> {
        let tbo = dots::tbo_id(remote).ok_or(ChatGptReadError::InvalidResponse)?;
        let file = match gate(self, "read").await {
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
        use BrowserSubmitError::{BeforeSend, Refused, Unknown};
        let tbo = dots::tbo_id(remote).ok_or(BeforeSend)?;
        let page = format!("{ORIGIN}{}", dots::path(remote));
        if self.cdp.href().await.ok().as_ref().and_then(Value::as_str) != Some(page.as_str()) {
            return Err(BeforeSend);
        }
        let before = self.dots_op("dotComposer", json!({"tbo": tbo}), None).await.map_err(|_| BeforeSend)?;
        if let Some(blocker) = dots::composer_blocker(&before) {
            return Err(Refused(Refusal::composer(Some(blocker))));
        }
        let ticket = format!("dot-{}", before["rows"].as_array().map_or(0, Vec::len));
        let args = json!({"op": "dotComposer", "tbo": tbo, "scope": self.account_scope, "cdpInput": true,
            "text": text, "ticket": ticket, "cachePolicy": {"maxAge": 30_000, "reuse": 15_000}});
        let fill = format!("/* herder.chatgpt.dotFill */\n({NATIVE})({DOTS},\n{args})");
        self.cdp.site("fill", args, || fill).await.map_err(|_| BeforeSend)?;
        let click = self.dots_op("dotClick", json!({"tbo": tbo, "text": text}), None).await.map_err(|error| match error {
            ChatGptReadError::ComposerPreflight(reason) => Refused(reason),
            _ => Unknown,
        })?;
        if click["clicked"] != true {
            eprintln!("warning: chatgpt Dot send not clicked: {}", click["reason"]);
            return Err(BeforeSend);
        }
        let deadline = Instant::now() + RECEIPT_WINDOW;
        while Instant::now() < deadline {
            sleep(RECEIPT_POLL).await;
            if let Ok(rows) = self.dots_op("dotRows", json!({"tbo": tbo}), None).await
                && let Some(id) = dots::receipt(&before["rows"], &rows["rows"], text)
            {
                return Ok((remote.to_owned(), id));
            }
        }
        Err(Unknown)
    }
}
