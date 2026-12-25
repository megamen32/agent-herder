//! DeepSeek Web page adapter over the shared bezbrowser/CDP page connection.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::{Duration, sleep};

use super::{
    browser::{BrowserActivity, BrowserSubmitError, Refusal, page::PageConnection},
    cdp::{
        CdpConnection, CdpCreateError, CdpError, CdpTargetIdentity,
        create_page_target_with_origin_port,
    },
};

const ORIGIN: &str = "https://chat.deepseek.com";
const ACCOUNT: &str = r#"(async()=>{const raw=localStorage.getItem('__appKit_userInfo');if(!raw)return {origin:location.origin};const bytes=await crypto.subtle.digest('SHA-256',new TextEncoder().encode(raw));return {origin:location.origin,scope:[...new Uint8Array(bytes)].map(b=>b.toString(16).padStart(2,'0')).join('')}})()"#;
const LIST: &str = r#"(()=>({origin:location.origin,ids:[...new Set([...document.querySelectorAll('a[href*="/a/chat/s/"]')].map(a=>/^\/a\/chat\/s\/([a-z0-9-]{12,80})$/i.exec(new URL(a.href).pathname)?.[1]).filter(Boolean))]}))()"#;
/// Listens to what the page loads and works its message box; see the head of the file.
const PAGE: &str = include_str!("page.js");
/// How long an opened chat may take to load its history before what the page keeps or draws is read instead.
const LOAD_POLLS: usize = 40;
/// How long a click may take to become a message of the chat (the page first works out the site's proof of work).
const RECEIPT_POLLS: usize = 100;

/// An operation of the page script. The script goes first every time: the page may have been loaded again meanwhile.
fn operation(call: &str) -> String {
    format!("(async()=>{{{PAGE};return globalThis.__herderDeepSeek.{call}}})()")
}

/// What the page script tells of the open chat.
#[derive(Debug, Clone, PartialEq, Deserialize)]
struct Snapshot {
    origin: String,
    path: String,
    /// `live`: heard from the page's own requests; `cache`: kept by the page earlier; `drawn`: read off the screen.
    #[serde(default)]
    source: Option<String>,
    busy: Option<bool>,
    error: Option<String>,
    /// The site itself said no to the last message, so it took nothing.
    #[serde(default)]
    refused: bool,
    messages: Vec<Message>,
}

impl Snapshot {
    fn activity(&self) -> BrowserActivity {
        match self.busy {
            Some(true) => BrowserActivity::Busy,
            Some(false) => BrowserActivity::Idle,
            None => BrowserActivity::Unknown,
        }
    }
    /// The user message a send made: the last one, new since `before`, with the text that was sent. What is only drawn
    /// proves nothing: the page draws a message before the site has taken it.
    fn receipt(&self, before: Option<&str>, text: &str) -> Option<&Message> {
        self.last_user().filter(|_| self.source.as_deref() != Some("drawn")).filter(|m| Some(m.id.as_str()) != before && m.text.trim() == text.trim())
    }
    fn last_user(&self) -> Option<&Message> {
        self.messages.iter().rev().find(|m| m.role == Role::User)
    }
    fn chat(&self) -> Option<&str> {
        self.path.strip_prefix("/a/chat/s/").filter(|id| valid_id(id))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeepSeekReadError {
    Cdp(CdpError),
    TargetCreate(CdpCreateError),
    WrongOrigin,
    AccountMismatch,
    InvalidResponse,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub role: Role,
    pub text: String,
}

pub struct DeepSeekReader {
    cdp: PageConnection,
    account_scope: String,
    fresh_blank: bool,
    /// The page script is set to run in the documents this tab loads.
    armed: bool,
}

impl DeepSeekReader {
    pub(crate) fn from_connection(cdp: PageConnection, scope: &str, fresh_blank: bool) -> Self {
        Self {
            cdp,
            account_scope: scope.to_ascii_lowercase(),
            fresh_blank,
            armed: false,
        }
    }
    pub(crate) fn connection_mut(&mut self) -> &mut PageConnection {
        &mut self.cdp
    }
    pub fn identity(&self) -> &CdpTargetIdentity {
        self.cdp.identity()
    }

    pub async fn create_new_chat(
        endpoint: &str,
        node: &str,
        instance: &str,
        context: &str,
        scope: &str,
        port: Option<u16>,
    ) -> Result<Self, DeepSeekReadError> {
        valid_scope(scope)?;
        let cdp =
            create_page_target_with_origin_port(endpoint, ORIGIN, node, instance, context, port)
                .await
                .map_err(DeepSeekReadError::TargetCreate)?;
        let mut reader = Self::from_connection(cdp.into(), scope, true);
        if !reader
            .cdp
            .wait_for_origin(ORIGIN)
            .await
            .map_err(DeepSeekReadError::Cdp)?
        {
            return Err(DeepSeekReadError::WrongOrigin);
        }
        reader.verify_account().await?;
        Ok(reader)
    }
    pub async fn attach_via_browser(
        endpoint: &str,
        identity: CdpTargetIdentity,
        scope: &str,
        port: Option<u16>,
    ) -> Result<Self, DeepSeekReadError> {
        valid_scope(scope)?;
        let mut cdp = match port {
            Some(port) => {
                CdpConnection::connect_browser_with_origin_port(
                    endpoint,
                    &identity.node_id,
                    &identity.instance_id,
                    port,
                )
                .await
            }
            None => {
                CdpConnection::connect_browser(endpoint, &identity.node_id, &identity.instance_id)
                    .await
            }
        }
        .map_err(DeepSeekReadError::Cdp)?;
        cdp.attach_target(&identity.target_id, &identity.browser_context_id)
            .await
            .map_err(DeepSeekReadError::Cdp)?;
        let mut reader = Self::from_connection(cdp.into(), scope, false);
        reader.verify_account().await?;
        Ok(reader)
    }
    pub async fn verify_account(&mut self) -> Result<(), DeepSeekReadError> {
        let value = self
            .cdp
            .site("account", Value::Null, || ACCOUNT.into())
            .await
            .map_err(DeepSeekReadError::Cdp)?;
        if value["origin"] != ORIGIN {
            return Err(DeepSeekReadError::WrongOrigin);
        }
        if value["scope"].as_str() != Some(&self.account_scope) {
            return Err(DeepSeekReadError::AccountMismatch);
        }
        Ok(())
    }
    pub async fn list_native_ids(
        &mut self,
        limit: usize,
    ) -> Result<Vec<String>, DeepSeekReadError> {
        self.verify_account().await?;
        let value = self
            .cdp
            .site("list", json!({"limit":limit}), || LIST.into())
            .await
            .map_err(DeepSeekReadError::Cdp)?;
        if value["origin"] != ORIGIN {
            return Err(DeepSeekReadError::WrongOrigin);
        }
        value["ids"]
            .as_array()
            .ok_or(DeepSeekReadError::InvalidResponse)?
            .iter()
            .take(limit)
            .map(|id| {
                id.as_str()
                    .filter(|id| valid_id(id))
                    .map(str::to_owned)
                    .ok_or(DeepSeekReadError::InvalidResponse)
            })
            .collect()
    }
    /// Opens the chat and waits until its history is in. The page script is in the page before the page asks for it.
    pub async fn open_conversation(&mut self, id: &str) -> Result<(), DeepSeekReadError> {
        if !valid_id(id) {
            return Err(DeepSeekReadError::InvalidResponse);
        }
        if self.on_route(id).await? {
            return Ok(());
        }
        if !self.armed {
            self.armed = self.cdp.before_every_document(PAGE).await.is_ok();
        }
        let route = format!("/a/chat/s/{id}");
        let expression = format!(
            "(()=>{{if(location.origin!=={origin})return false;location.href={route};return true}})()",
            origin = json!(ORIGIN),
            route = json!(route)
        );
        if self.cdp.evaluate(&expression).await.map_err(DeepSeekReadError::Cdp)?.as_bool() != Some(true) {
            return Err(DeepSeekReadError::WrongOrigin);
        }
        self.fresh_blank = false;
        let mut shown = None;
        for _ in 0..LOAD_POLLS {
            // A document that is just going away refuses an evaluation: asked again.
            if let Ok(snapshot) = self.snapshot().await
                && snapshot.chat() == Some(id)
                && !snapshot.messages.is_empty()
            {
                if snapshot.source.as_deref() == Some("live") {
                    return Ok(());
                }
                shown = Some(());
            }
            sleep(Duration::from_millis(250)).await;
        }
        shown.ok_or(DeepSeekReadError::InvalidResponse)
    }
    async fn on_route(&mut self, id: &str) -> Result<bool, DeepSeekReadError> {
        Ok(
            self.cdp.location().await.map_err(DeepSeekReadError::Cdp)?["path"].as_str()
                == Some(&format!("/a/chat/s/{id}")),
        )
    }
    async fn snapshot(&mut self) -> Result<Snapshot, DeepSeekReadError> {
        let value = self.cdp.evaluate(&operation("snapshot()")).await.map_err(DeepSeekReadError::Cdp)?;
        let snapshot: Snapshot = serde_json::from_value(value).map_err(|_| DeepSeekReadError::InvalidResponse)?;
        (snapshot.origin == ORIGIN).then_some(snapshot).ok_or(DeepSeekReadError::WrongOrigin)
    }
    pub async fn session_activity(
        &mut self,
        id: &str,
    ) -> Result<BrowserActivity, DeepSeekReadError> {
        if !self.on_route(id).await? {
            return Ok(BrowserActivity::Unknown);
        }
        Ok(self.snapshot().await?.activity())
    }
    pub async fn read_chat_snapshot(
        &mut self,
        id: &str,
    ) -> Result<(Vec<Message>, BrowserActivity), DeepSeekReadError> {
        self.open_conversation(id).await?;
        for _ in 0..LOAD_POLLS {
            let snapshot = self.snapshot().await?;
            if snapshot.chat() != Some(id) {
                return Err(DeepSeekReadError::WrongOrigin);
            }
            if !snapshot.messages.is_empty() {
                let activity = snapshot.activity();
                return Ok((snapshot.messages, activity));
            }
            sleep(Duration::from_millis(100)).await;
        }
        Err(DeepSeekReadError::InvalidResponse)
    }
    pub async fn cancel_turn(&mut self, id: &str, input: &str) -> Result<bool, DeepSeekReadError> {
        if !self.on_route(id).await? {
            return Ok(false);
        }
        let call = operation(&format!("stop({})", json!(input)));
        Ok(self.cdp.evaluate(&call).await.map_err(DeepSeekReadError::Cdp)?.as_bool() == Some(true))
    }
    pub async fn submit_message(
        &mut self,
        remote: Option<&str>,
        text: &str,
    ) -> Result<(String, String), BrowserSubmitError> {
        if text.trim().is_empty() || !crate::domain::attachment::browser_message_fits(text) {
            return Err(BrowserSubmitError::BeforeSend);
        }
        let before = match remote {
            Some(id) => {
                self.open_conversation(id).await.map_err(|_| BrowserSubmitError::BeforeSend)?;
                let snapshot = self.snapshot().await.map_err(|_| BrowserSubmitError::BeforeSend)?;
                if snapshot.activity() == BrowserActivity::Busy {
                    return Err(BrowserSubmitError::BeforeSend);
                }
                snapshot.last_user().map(|m| m.id.clone())
            }
            None if self.fresh_blank => None,
            None => return Err(BrowserSubmitError::BeforeSend),
        };
        self.fill(text).await?;
        let clicked = self.cdp.site("click", Value::Null, || operation("click()")).await.map_err(|_| BrowserSubmitError::Unknown)?;
        if clicked.as_bool() != Some(true) {
            return Err(BrowserSubmitError::Refused(Refusal::Click));
        }
        for _ in 0..RECEIPT_POLLS {
            if let Ok(snapshot) = self.snapshot().await
                && let Some(id) = snapshot.chat()
                && remote.is_none_or(|remote| remote == id)
            {
                if let Some(message) = snapshot.receipt(before.as_deref(), text) {
                    self.fresh_blank = false;
                    return Ok((id.to_owned(), message.id.clone()));
                }
                if let Some(error) = &snapshot.error {
                    crate::adapters::chatgpt::diag_emit(&format!("deepseek refused the message: {}", error.chars().take(160).collect::<String>()));
                    return Err(if snapshot.refused { BrowserSubmitError::Refused(Refusal::Site) } else { BrowserSubmitError::Unknown });
                }
            }
            sleep(Duration::from_millis(250)).await;
        }
        Err(BrowserSubmitError::Unknown)
    }
    /// The box of a tab that was just opened is not there at once.
    async fn fill(&mut self, text: &str) -> Result<(), BrowserSubmitError> {
        for _ in 0..LOAD_POLLS {
            let call = operation(&format!("fill({})", json!(text)));
            let filled = self.cdp.site("fill", json!({"text":text}), || call).await.map_err(|_| BrowserSubmitError::BeforeSend)?;
            match filled.as_str() {
                Some("ready") => return Ok(()),
                Some("no_composer") => sleep(Duration::from_millis(250)).await,
                _ => return Err(BrowserSubmitError::BeforeSend),
            }
        }
        Err(BrowserSubmitError::Refused(Refusal::Editor))
    }
    pub async fn close(self) {
        self.cdp.close().await;
    }
    pub async fn close_created_chat(self) {
        self.cdp.close_created_target().await;
    }
}

fn valid_scope(value: &str) -> Result<(), DeepSeekReadError> {
    (value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()))
        .then_some(())
        .ok_or(DeepSeekReadError::AccountMismatch)
}
fn valid_id(value: &str) -> bool {
    value.len() >= 12
        && value.len() <= 80
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(path: &str, busy: Option<bool>, rows: &[(&str, &str)]) -> Snapshot {
        let messages: Vec<Value> = rows.iter().map(|(id, text)| json!({"id":id,"role":id.split('-').next(),"text":text})).collect();
        serde_json::from_value(json!({"origin":ORIGIN,"path":path,"source":"live","busy":busy,"error":null,"messages":messages})).unwrap()
    }

    #[test]
    fn scripts_are_site_bounded() {
        assert!(ACCOUNT.contains("__appKit_userInfo"));
        assert!(LIST.contains("/a/chat/s/"));
        assert!(valid_id("25b4f23d-5639-4319-8897-638fa4ef495c"));
    }

    #[test]
    fn table_an_unknown_page_state_is_not_called_idle() {
        for (busy, expected) in [(Some(true), BrowserActivity::Busy), (Some(false), BrowserActivity::Idle), (None, BrowserActivity::Unknown)] {
            assert_eq!(snapshot("/", busy, &[]).activity(), expected);
        }
    }

    #[test]
    fn table_a_receipt_is_the_new_last_question_with_the_sent_text() {
        let rows = [("user-1", "да"), ("assistant-2", "ок"), ("user-3", "да ")];
        for (before, text, expected) in [(Some("user-1"), "да", Some("user-3")), (Some("user-3"), "да", None), (None, "нет", None)] {
            assert_eq!(snapshot("/", None, &rows).receipt(before, text).map(|m| m.id.as_str()), expected, "{before:?} {text}");
        }
        let drawn = Snapshot { source: Some("drawn".into()), ..snapshot("/", None, &rows) };
        assert_eq!(drawn.receipt(Some("user-1"), "да"), None);
    }

    #[test]
    fn only_the_page_of_a_chat_names_a_chat() {
        let id = "25b4f23d-5639-4319-8897-638fa4ef495c";
        assert_eq!(snapshot(&format!("/a/chat/s/{id}"), None, &[]).chat(), Some(id));
        assert_eq!(snapshot("/", None, &[]).chat(), None);
    }
}
