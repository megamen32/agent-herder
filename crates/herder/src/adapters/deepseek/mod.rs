//! DeepSeek Web page adapter over the shared bezbrowser/CDP page connection.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::{Duration, sleep};

use super::{
    browser::{BrowserActivity, BrowserSubmitError, page::PageConnection},
    cdp::{
        CdpConnection, CdpCreateError, CdpError, CdpTargetIdentity,
        create_page_target_with_origin_port,
    },
};

const ORIGIN: &str = "https://chat.deepseek.com";
const ACCOUNT: &str = r#"(async()=>{const raw=localStorage.getItem('__appKit_userInfo');if(!raw)return {origin:location.origin};const bytes=await crypto.subtle.digest('SHA-256',new TextEncoder().encode(raw));return {origin:location.origin,scope:[...new Uint8Array(bytes)].map(b=>b.toString(16).padStart(2,'0')).join('')}})()"#;
const LIST: &str = r#"(()=>({origin:location.origin,ids:[...new Set([...document.querySelectorAll('a[href*="/a/chat/s/"]')].map(a=>/^\/a\/chat\/s\/([a-z0-9-]{12,80})$/i.exec(new URL(a.href).pathname)?.[1]).filter(Boolean))]}))()"#;
const CHAT_SNAPSHOT: &str = r#"(()=>{const v=e=>!!e&&e.getClientRects().length>0;const stop=[...document.querySelectorAll('[role="button"],button')].some(e=>v(e)&&/stop/i.test((e.getAttribute('aria-label')||'')+' '+(e.textContent||'')));return {origin:location.origin,path:location.pathname,busy:stop,messages:[...document.querySelectorAll('.ds-message')].map((e,i)=>{const user=!!e.querySelector('.fbb737a4,.ds-collapsible-text');const text=(user?(e.querySelector('.fbb737a4,.ds-collapsible-text')?.innerText):(e.querySelector('.ds-markdown,.ds-markdown--block')?.innerText||e.innerText))||'';return {id:(user?'user-':'assistant-')+i,role:user?'user':'assistant',text:text.trim()}}).filter(x=>x.text)}})()"#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeepSeekReadError {
    Cdp(CdpError),
    TargetCreate(CdpCreateError),
    WrongOrigin,
    AccountMismatch,
    InvalidResponse,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
}

impl DeepSeekReader {
    pub(crate) fn from_connection(cdp: PageConnection, scope: &str, fresh_blank: bool) -> Self {
        Self {
            cdp,
            account_scope: scope.to_ascii_lowercase(),
            fresh_blank,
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
    pub async fn open_conversation(&mut self, id: &str) -> Result<(), DeepSeekReadError> {
        if !valid_id(id) {
            return Err(DeepSeekReadError::InvalidResponse);
        }
        let route = format!("/a/chat/s/{id}");
        let expression = format!(
            "(()=>{{if(location.origin!=={origin})return false;if(location.pathname!=={route})location.href={route};return true}})()",
            origin = json!(ORIGIN),
            route = json!(route)
        );
        if self
            .cdp
            .evaluate(&expression)
            .await
            .map_err(DeepSeekReadError::Cdp)?
            .as_bool()
            != Some(true)
        {
            return Err(DeepSeekReadError::WrongOrigin);
        }
        for _ in 0..50 {
            if self.on_route(id).await? {
                return Ok(());
            }
            sleep(Duration::from_millis(100)).await;
        }
        Err(DeepSeekReadError::InvalidResponse)
    }
    async fn on_route(&mut self, id: &str) -> Result<bool, DeepSeekReadError> {
        Ok(
            self.cdp.location().await.map_err(DeepSeekReadError::Cdp)?["path"].as_str()
                == Some(&format!("/a/chat/s/{id}")),
        )
    }
    pub async fn session_activity(
        &mut self,
        id: &str,
    ) -> Result<BrowserActivity, DeepSeekReadError> {
        if !self.on_route(id).await? {
            return Ok(BrowserActivity::Unknown);
        }
        let value = self.cdp.evaluate(r#"(()=>{const v=e=>!!e&&e.getClientRects().length>0;const editor=[...document.querySelectorAll('textarea[placeholder="Message DeepSeek"],[contenteditable="true"]')].find(v);const stop=[...document.querySelectorAll('[role="button"],button')].some(e=>v(e)&&/stop/i.test((e.getAttribute('aria-label')||'')+' '+(e.textContent||'')));return {editor:!!editor,stop}})()"#).await.map_err(DeepSeekReadError::Cdp)?;
        Ok(if value["stop"] == true {
            BrowserActivity::Busy
        } else if value["editor"] == true {
            BrowserActivity::Idle
        } else {
            BrowserActivity::Unknown
        })
    }
    pub async fn read_chat(&mut self, id: &str) -> Result<Vec<Message>, DeepSeekReadError> {
        self.read_chat_snapshot(id)
            .await
            .map(|(messages, _)| messages)
    }
    pub async fn read_chat_snapshot(
        &mut self,
        id: &str,
    ) -> Result<(Vec<Message>, BrowserActivity), DeepSeekReadError> {
        if !self.on_route(id).await? {
            self.open_conversation(id).await?;
        }
        for _ in 0..40 {
            let value = self
                .cdp
                .evaluate(CHAT_SNAPSHOT)
                .await
                .map_err(DeepSeekReadError::Cdp)?;
            if value["origin"] != ORIGIN || value["path"] != format!("/a/chat/s/{id}") {
                return Err(DeepSeekReadError::WrongOrigin);
            }
            let rows = value["messages"]
                .as_array()
                .ok_or(DeepSeekReadError::InvalidResponse)?;
            if rows.is_empty() {
                sleep(Duration::from_millis(100)).await;
                continue;
            }
            let messages = rows
                .iter()
                .map(|row| {
                    Ok(Message {
                        id: row["id"]
                            .as_str()
                            .ok_or(DeepSeekReadError::InvalidResponse)?
                            .into(),
                        role: match row["role"].as_str() {
                            Some("user") => Role::User,
                            Some("assistant") => Role::Assistant,
                            _ => return Err(DeepSeekReadError::InvalidResponse),
                        },
                        text: row["text"]
                            .as_str()
                            .ok_or(DeepSeekReadError::InvalidResponse)?
                            .into(),
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            return Ok((
                messages,
                if value["busy"] == true {
                    BrowserActivity::Busy
                } else {
                    BrowserActivity::Idle
                },
            ));
        }
        Err(DeepSeekReadError::InvalidResponse)
    }
    pub async fn submit_message(
        &mut self,
        remote: Option<&str>,
        text: &str,
    ) -> Result<(String, String), BrowserSubmitError> {
        if text.trim().is_empty() || text.len() > 16_000 {
            return Err(BrowserSubmitError::BeforeSend);
        }
        if let Some(id) = remote {
            self.open_conversation(id)
                .await
                .map_err(|_| BrowserSubmitError::BeforeSend)?;
        } else if !self.fresh_blank {
            return Err(BrowserSubmitError::BeforeSend);
        }
        let previous_messages = match remote {
            Some(id) => self
                .read_chat(id)
                .await
                .map_err(|_| BrowserSubmitError::BeforeSend)?
                .into_iter()
                .map(|message| message.id)
                .collect::<std::collections::BTreeSet<_>>(),
            None => std::collections::BTreeSet::new(),
        };
        let ticket = format!(
            "deepseek-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| BrowserSubmitError::BeforeSend)?
                .as_nanos()
        );
        let prepare = format!(
            r#"(()=>{{const text={text};const e=[...document.querySelectorAll('textarea[placeholder="Message DeepSeek"],[contenteditable="true"]')].find(e=>e.getClientRects().length);if(!e)return false;e.focus();const setter=Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype,'value')?.set;if(e instanceof HTMLTextAreaElement&&setter)setter.call(e,text);else e.textContent=text;e.dispatchEvent(new InputEvent('input',{{bubbles:true,inputType:'insertText',data:text}}));globalThis.__herderDeepSeekTicket={ticket};return true}})()"#,
            text = json!(text),
            ticket = json!(ticket)
        );
        let filled = self
            .cdp
            .site("fill", json!({"text":text,"ticket":ticket}), || prepare)
            .await
            .map_err(|_| BrowserSubmitError::Unknown)?;
        if filled.as_bool() != Some(true) {
            return Err(BrowserSubmitError::BeforeSend);
        }
        let clicked = self.cdp.site("click", Value::Null, || "(()=>{if(!document.activeElement?.matches('textarea[placeholder=\"Message DeepSeek\"],[contenteditable=\"true\"]')||!globalThis.__herderDeepSeekTicket)return false;const send=[...document.querySelectorAll('[role=\"button\"],button')].filter(e=>e.getClientRects().length&&!e.classList.contains('ds-button--disabled')).at(-1);if(!send)return false;send.click();return true})()".into()).await.map_err(|_| BrowserSubmitError::Unknown)?;
        if clicked.as_bool() != Some(true) {
            return Err(BrowserSubmitError::BeforeSend);
        }
        for _ in 0..40 {
            let location = self
                .cdp
                .location()
                .await
                .map_err(|_| BrowserSubmitError::Unknown)?;
            if let Some(id) = location["path"]
                .as_str()
                .and_then(|p| p.strip_prefix("/a/chat/s/"))
                .filter(|id| valid_id(id))
                && let Ok(rows) = self.read_chat(id).await
                && let Some(message) = rows.iter().rev().find(|m| {
                    m.role == Role::User
                        && m.text.trim() == text.trim()
                        && !previous_messages.contains(&m.id)
                })
            {
                self.fresh_blank = false;
                return Ok((id.to_owned(), message.id.clone()));
            }
            sleep(Duration::from_millis(250)).await;
        }
        Err(BrowserSubmitError::Unknown)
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
    #[test]
    fn scripts_are_site_bounded() {
        assert!(ACCOUNT.contains("__appKit_userInfo"));
        assert!(LIST.contains("/a/chat/s/"));
        assert!(CHAT_SNAPSHOT.contains("busy:stop,messages:"));
        assert!(valid_id("25b4f23d-5639-4319-8897-638fa4ef495c"));
    }
}
