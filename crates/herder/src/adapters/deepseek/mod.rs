//! DeepSeek Web page adapter over the shared bezbrowser/CDP page connection.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::{Duration, sleep};

mod heard;
pub mod pace;
pub(crate) mod pause;
mod press;
mod tools;

use heard::Heard;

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
const PAGE: &str = include_str!("../../../assets/deepseek-page.js");
/// How long an opened chat may take to load its history before what the page keeps or draws is read instead.
const LOAD_POLLS: usize = 40;
/// How long a click may take to become a message of the chat (the page first works out the site's proof of work).
const RECEIPT_POLLS: usize = 100;
const STOP_POLLS: usize = 20;

/// An operation of the page script. The script goes first every time: the page may have been loaded again meanwhile.
fn operation(call: &str) -> String {
    format!("(async()=>{{{PAGE};return globalThis.__herderDeepSeek.{call}}})()")
}

/// The open chat, as far as it is known.
#[derive(Debug, Clone, PartialEq)]
struct Snapshot {
    path: String,
    source: Source,
    busy: Option<bool>,
    error: Option<String>,
    refused: bool,
    /// The last request for an answer the page made in this chat.
    turn: u64,
    messages: Vec<Message>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    /// Heard from the page's own requests.
    Live,
    /// Kept by the page earlier.
    Cache,
    /// Read off the screen.
    Drawn,
}

impl From<&Heard> for Snapshot {
    fn from(heard: &Heard) -> Self {
        let chat = heard.chat();
        let told = chat.messages();
        let (source, messages) = match (told.is_empty(), chat.live) {
            (true, _) => (Source::Drawn, heard.drawn().to_vec()),
            (false, true) => (Source::Live, told),
            (false, false) => (Source::Cache, told),
        };
        Self { path: heard.path.clone(), source, busy: heard.busy(&chat), error: chat.error, refused: chat.refused, turn: chat.turn, messages }
    }
}

impl Snapshot {
    fn activity(&self) -> BrowserActivity {
        match self.busy {
            Some(true) => BrowserActivity::Busy,
            Some(false) => BrowserActivity::Idle,
            None => BrowserActivity::Unknown,
        }
    }
    /// The user message a send made: the last one, new since `before`, with the text that was sent. Only what the
    /// page heard from the site proves it: the drawn screen and the page's own store show a message before the site
    /// has taken it (live 29.12: a second message "confirmed" that never reached the chat).
    fn receipt(&self, before: Option<&str>, text: &str) -> Option<&Message> {
        self.last_user().filter(|_| self.source != Source::Drawn).filter(|m| Some(m.id.as_str()) != before && m.text.trim() == text.trim())
    }
    fn last_user(&self) -> Option<&Message> {
        self.messages.iter().rev().find(|m| m.role == Role::User)
    }
    /// The last message somebody asked: the results of tools are user messages of the site too.
    fn last_asked(&self) -> Option<&Message> {
        self.messages.iter().rev().find(|m| m.role == Role::User && !tools::is_result(&m.text))
    }
    fn chat(&self) -> Option<&str> {
        self.path.strip_prefix("/a/chat/s/").filter(|id| valid_id(id))
    }
}

/// Pure: a message goes into an open chat only when the page says it is idle. A busy page is answering, and a page
/// whose state is unknown may be too: the site drops a message typed then, or the button stops the answer.
fn may_send_into(activity: BrowserActivity) -> bool {
    activity != BrowserActivity::Busy
}

/// A message whose send button was pressed, and how the chat stood before.
struct Sent<'a> {
    remote: Option<&'a str>,
    before: Option<&'a str>,
    turn: u64,
    text: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    /// The chat and the message's id.
    Taken(String, String),
    /// What the site said.
    Refused(String),
    Unknown,
    Wait,
}

impl Sent<'_> {
    fn outcome(&self, now: &Snapshot) -> Outcome {
        let Some(chat) = now.chat().filter(|id| self.remote.is_none_or(|remote| remote == *id)) else {
            return Outcome::Wait;
        };
        if let Some(message) = now.receipt(self.before, self.text) {
            return Outcome::Taken(chat.to_owned(), message.id.clone());
        }
        // An error of an earlier turn says nothing of this message.
        match now.error.as_ref().filter(|_| now.turn > self.turn) {
            Some(error) if now.refused => Outcome::Refused(error.chars().take(160).collect()),
            Some(_) => Outcome::Unknown,
            None => Outcome::Wait,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeepSeekReadError {
    Paused(&'static str, u64),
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
    /// Set while the model may ask for calls, which herder presses.
    tools: Option<press::Watch>,
    retry: Option<pause::Retry>,
    route: String,
    returning: Option<(String, u64)>,
}

impl DeepSeekReader {
    pub(crate) fn from_connection(cdp: PageConnection, scope: &str, fresh_blank: bool) -> Self {
        Self {
            cdp,
            account_scope: scope.to_ascii_lowercase(),
            fresh_blank,
            armed: false,
            tools: None,
            retry: None,
            route: String::new(),
            returning: None,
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
        self.wait_screen().await?;
        self.check_scope().await
    }
    async fn check_scope(&mut self) -> Result<(), DeepSeekReadError> {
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
        self.wait_screen().await?;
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
                if snapshot.source == Source::Live {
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
        let heard: Heard = serde_json::from_value(value).map_err(|_| DeepSeekReadError::InvalidResponse)?;
        if heard.origin != ORIGIN {
            return Err(DeepSeekReadError::WrongOrigin);
        }
        let snapshot = Snapshot::from(&heard);
        if heard.tools && self.tools.is_none() {
            // The tab did not answer for a while (see `Step::Lost`), and the model still works with its tools.
            self.tools = press::Watch::of(1);
        }
        if let (Some(turn), Some(id)) = (heard.settled(), snapshot.chat()) {
            // Only a saving: the raw streams stay when it fails.
            let _ = self.cdp.evaluate(&operation(&format!("keep({},{turn},{})", json!(id), json!(heard.chat())))).await;
        }
        Ok(snapshot)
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
    /// Stops the answer to the question `input` while it runs.
    pub async fn cancel_turn(&mut self, id: &str, input: &str) -> Result<bool, DeepSeekReadError> {
        if !self.on_route(id).await? {
            return Ok(false);
        }
        let now = self.snapshot().await?;
        if now.busy != Some(true) || now.last_asked().is_none_or(|asked| asked.id != input) {
            return Ok(false);
        }
        if self.cdp.evaluate(&operation("stop()")).await.map_err(DeepSeekReadError::Cdp)?.as_bool() != Some(true) {
            return Ok(false);
        }
        for _ in 0..STOP_POLLS {
            if self.snapshot().await?.busy == Some(false) {
                return Ok(true);
            }
            sleep(Duration::from_millis(250)).await;
        }
        Ok(false)
    }
    pub async fn submit_message(
        &mut self,
        remote: Option<&str>,
        text: &str,
    ) -> Result<(String, String), BrowserSubmitError> {
        let (text, rounds) = (&*tools::with_instructions(text), tools::rounds(text));
        if text.trim().is_empty() || text.encode_utf16().count() > crate::domain::attachment::UNMEASURED_MESSAGE_UNITS {
            return Err(BrowserSubmitError::BeforeSend);
        }
        let (before, turn) = match remote {
            Some(id) => {
                self.open_conversation(id).await.map_err(|_| BrowserSubmitError::BeforeSend)?;
                let snapshot = self.snapshot().await.map_err(|_| BrowserSubmitError::BeforeSend)?;
                if !may_send_into(snapshot.activity()) {
                    return Err(BrowserSubmitError::BeforeSend);
                }
                (snapshot.last_user().map(|m| m.id.clone()), snapshot.turn)
            }
            None if self.fresh_blank => (None, 0),
            None => return Err(BrowserSubmitError::BeforeSend),
        };
        tokio::time::timeout(Duration::from_secs(18), async {
            loop {
                self.wait_screen().await.map_err(|_| BrowserSubmitError::Refused(Refusal::Site))?;
                if self.reserve().map_err(|_| BrowserSubmitError::BeforeSend)? { return Ok(()); }
                sleep(Duration::from_millis(500)).await;
            }
        }).await.map_err(|_| BrowserSubmitError::BeforeSend)??;
        self.fill(text).await?;
        self.tools = press::Watch::of(rounds);
        let clicked = self.cdp.site("click", Value::Null, || operation(&format!("click({rounds})"))).await.map_err(|_| BrowserSubmitError::Unknown)?;
        if clicked.as_bool() != Some(true) {
            return Err(BrowserSubmitError::Refused(Refusal::Click));
        }
        let sent = Sent { remote, before: before.as_deref(), turn, text };
        for _ in 0..RECEIPT_POLLS {
            if !self.ready_screen().await.map_err(|_| BrowserSubmitError::Unknown)? {
                // A click already happened. Keep this page on the tick; never invite another send.
                self.tools = press::Watch::of(1);
                return Err(BrowserSubmitError::Unknown);
            }
            if let Ok(snapshot) = self.snapshot().await {
                match sent.outcome(&snapshot) {
                    Outcome::Taken(chat, message) => {
                        self.fresh_blank = false;
                        return Ok((chat, message));
                    }
                    Outcome::Refused(said) => {
                        crate::adapters::chatgpt::diag_emit(&format!("deepseek refused the message: {said}"));
                        return Err(BrowserSubmitError::Refused(Refusal::Site));
                    }
                    Outcome::Unknown => return Err(BrowserSubmitError::Unknown),
                    Outcome::Wait => {}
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

    pub(crate) async fn close_checked(self) -> Result<(), CdpError> {
        self.cdp.close_checked().await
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
        let role = |id: &str| if id.starts_with("user") { Role::User } else { Role::Assistant };
        let messages = rows.iter().map(|(id, text)| Message { id: (*id).into(), role: role(id), text: (*text).into() }).collect();
        Snapshot { path: path.into(), source: Source::Live, busy, error: None, refused: false, turn: 0, messages }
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
        for source in [Source::Drawn, Source::Cache] {
            let unheard = Snapshot { source, ..snapshot("/", None, &rows) };
            assert_eq!(unheard.receipt(Some("user-1"), "да"), None, "{source:?}");
        }
    }

    #[test]
    fn table_a_message_goes_only_into_an_idle_chat() {
        for (activity, expected) in [(BrowserActivity::Idle, true), (BrowserActivity::Busy, false), (BrowserActivity::Unknown, false)] {
            assert_eq!(may_send_into(activity), expected, "{activity:?}");
        }
    }

    #[test]
    fn table_what_the_page_tells_after_a_send() {
        let id = "25b4f23d-5639-4319-8897-638fa4ef495c";
        let path = format!("/a/chat/s/{id}");
        let sent = Sent { remote: Some(id), before: Some("user-1"), turn: 1, text: "да" };
        let old = snapshot(&path, None, &[("user-1", "да")]);
        let failed = |turn, refused| Snapshot { turn, refused, error: Some("Лимит".into()), ..old.clone() };
        for (now, expected) in [
            (snapshot(&path, None, &[("user-1", "да"), ("user-3", "да")]), Outcome::Taken(id.into(), "user-3".into())),
            (old.clone(), Outcome::Wait),
            (snapshot("/", None, &[("user-3", "да")]), Outcome::Wait),
            (failed(2, true), Outcome::Refused("Лимит".into())),
            (failed(2, false), Outcome::Unknown),
            (failed(1, true), Outcome::Wait),
        ] {
            assert_eq!(sent.outcome(&now), expected, "{now:?}");
        }
    }

    #[test]
    fn only_the_page_of_a_chat_names_a_chat() {
        let id = "25b4f23d-5639-4319-8897-638fa4ef495c";
        assert_eq!(snapshot(&format!("/a/chat/s/{id}"), None, &[]).chat(), Some(id));
        assert_eq!(snapshot("/", None, &[]).chat(), None);
    }
}
