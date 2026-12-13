use super::extension::ExtensionLink;
use crate::adapters::cdp::{CdpConnection, CdpError, CdpTargetIdentity, CdpTargetInfo};
use crate::application::browser_chat_parent::{BrowserMcp, Lease};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

const TAB_PREFIX: &str = "extension-tab-";
const BEZBROWSER_TAB_PREFIX: &str = "bezbrowser-tab-";
const BEZBROWSER_OWNER: &str = "herder-chatgpt";
const CHATGPT_INPUT: &str = include_str!("../chatgpt/input.js");
const LEASE_TTL: Duration = Duration::from_secs(5 * 60);
const LEASE_RENEWAL_WINDOW: Duration = Duration::from_secs(60);

pub(crate) enum PageConnection {
    Direct(CdpConnection),
    Extension {
        link: ExtensionLink,
        identity: CdpTargetIdentity,
        tab: Option<u64>,
        created: bool,
    },
    Bezbrowser {
        mcp: Arc<dyn BrowserMcp + Send + Sync>,
        browser_id: String,
        session_id: String,
        tab: u64,
        lease: BezbrowserLease,
        created: bool, reusable: bool,
        identity: CdpTargetIdentity,
    },
}

pub(crate) struct BezbrowserLease {
    id: String, owner: String, expires_at: Instant,
}

impl From<CdpConnection> for PageConnection {
    fn from(connection: CdpConnection) -> Self {
        Self::Direct(connection)
    }
}

impl PageConnection {
    pub(super) fn anchor(link: ExtensionLink, identity: CdpTargetIdentity) -> Self {
        Self::Extension {
            link,
            identity,
            tab: None,
            created: false,
        }
    }

    pub(super) async fn claim(
        link: ExtensionLink,
        mut identity: CdpTargetIdentity,
        target: Option<&str>,
    ) -> Result<Self, CdpError> {
        let (tab, created) = match target {
            Some(target) => (
                target
                    .strip_prefix(TAB_PREFIX)
                    .and_then(|tab| tab.parse::<u64>().ok())
                    .ok_or(CdpError::InvalidIdentity)?,
                false,
            ),
            None => {
                let tab = link.call("create", Value::Null).await?;
                (tab.as_u64().ok_or(CdpError::Protocol)?, true)
            }
        };
        identity.target_id = format!("{TAB_PREFIX}{tab}");
        Ok(Self::Extension {
            link,
            identity,
            tab: Some(tab),
            created,
        })
    }

    pub(crate) async fn claim_bezbrowser(
        mcp: Arc<dyn BrowserMcp + Send + Sync>,
        browser_id: String,
        mut identity: CdpTargetIdentity,
        target: Option<&str>,
        origin: &str,
        owner: Option<&str>, expected: Option<Value>,
    ) -> Result<Self, CdpError> {
        let owner = owner.unwrap_or(BEZBROWSER_OWNER).to_owned(); let (tab, lease_value, session_id, created) = match target {
            Some(target) => {
                let tab = parse_bezbrowser_tab(target).ok_or(CdpError::InvalidIdentity)?;
                let mut args = json!({"browserId": browser_id, "tabId": tab, "owner": owner, "ttlMs": LEASE_TTL.as_millis()}); if let Some(expected) = expected { args["expectedRoute"] = expected; } let result = call_mcp(
                    mcp.clone(),
                    "browser_tab_claim",
                    args,
                )
                .await?;
                let session_id = session_id(&result);
                (tab, result, session_id, false)
            }
            None => {
                let result = call_mcp(
                    mcp.clone(),
                    "browser_tabs",
                    json!({"action": "create", "browserId": browser_id, "url": format!("{origin}/"),
                           "active": false, "owner": owner, "ttlMs": LEASE_TTL.as_millis()}),
                )
                .await?;
                let tab = tab_id(&result).ok_or(CdpError::Protocol)?;
                let session_id = session_id(&result);
                (tab, result, session_id, true)
            }
        };
        let lease_id = lease_id(&lease_value).ok_or(CdpError::Protocol)?;
        identity.browser_context_id = browser_id.clone();
        identity.target_id = format!("{BEZBROWSER_TAB_PREFIX}{tab}");
        let mut connection = Self::Bezbrowser {
            mcp,
            browser_id,
            session_id,
            tab,
            lease: BezbrowserLease {
                id: lease_id, owner,
                expires_at: Instant::now() + LEASE_TTL,
            },
            created, reusable: false,
            identity,
        };
        let ready = if created {
            connection.wait_for_origin(origin).await
        } else {
            Ok(true)
        };
        match ready {
            Ok(true) => match connection.prepare_background_tab().await {
                Ok(()) => Ok(connection),
                Err(error) => {
                    if created {
                        connection.close_created_target().await;
                    } else {
                        connection.close().await;
                    }
                    Err(error)
                }
            },
            Ok(false) => {
                if created {
                    connection.close_created_target().await;
                } else {
                    connection.close().await;
                }
                Err(CdpError::InvalidIdentity)
            }
            Err(error) => {
                if created {
                    connection.close_created_target().await;
                } else {
                    connection.close().await;
                }
                Err(error)
            }
        }
    }

    pub(crate) fn identity(&self) -> &CdpTargetIdentity {
        match self {
            Self::Direct(connection) => connection.identity(),
            Self::Extension { identity, .. } => identity,
            Self::Bezbrowser { identity, .. } => identity,
        }
    }

    pub(crate) fn owns_target(&self) -> bool {
        match self {
            Self::Direct(connection) => connection.owns_target(),
            Self::Extension { created, .. } => *created,
            Self::Bezbrowser { created, .. } => *created,
        }
    }
    pub(super) fn mark_reusable(&mut self) { if let Self::Bezbrowser { reusable, .. } = self { *reusable = true; } } pub(super) fn reusable(&self) -> bool { matches!(self, Self::Bezbrowser { reusable: true, .. }) }
    /// Only expose an existing lease for a tab this connection created. This
    /// read never claims a borrowed tab or renews a lease for an optional hint.
    pub(crate) fn owned_hint_lease(&self, now: Instant) -> Option<Lease> {
        let Self::Bezbrowser {
            browser_id,
            tab,
            lease,
            created,
            ..
        } = self
        else {
            return None;
        };
        let remaining = lease.expires_at.saturating_duration_since(now).as_millis();
        crate::adapters::chatgpt::answer_ready::owned_hint_allowed(
            *created,
            u64::try_from(remaining).unwrap_or(u64::MAX),
        )
        .then(|| Lease {
            browser_id: browser_id.clone(),
            tab_id: *tab,
            lease_id: lease.id.clone(),
        })
    }

    pub(crate) fn is_extension(&self) -> bool {
        matches!(self, Self::Extension { .. })
    }

    pub(crate) fn is_bezbrowser(&self) -> bool {
        matches!(self, Self::Bezbrowser { .. })
    }

    pub(crate) async fn site(
        &mut self,
        operation: &str,
        params: Value,
        direct_expression: impl FnOnce() -> String,
    ) -> Result<Value, CdpError> {
        match self {
            Self::Direct(connection) => connection.evaluate(&direct_expression()).await,
            Self::Extension { link, tab, .. } => {
                link.call("site", json!({"tab":tab,"op":operation,"params":params}))
                    .await
            }
            Self::Bezbrowser { .. } => {
                let cdp_input = operation == "fill" && params["cdpInput"] == true;
                let cdp_click = operation == "click" && params["cdpClick"] == true;
                if cdp_input || cdp_click {
                    self.prepare_background_tab().await?;
                }
                if cdp_input {
                    let text = params["text"].as_str().ok_or(CdpError::Protocol)?;
                    let ticket = params["ticket"].as_str().ok_or(CdpError::Protocol)?;
                    let guard = if params["cdpUploadGuard"] == true {
                        json!({"id":params["id"],"scope":params["scope"]})
                    } else {
                        Value::Null
                    };
                    self.insert_text(ticket, text, guard).await?;
                }
                let result = self.evaluate(&direct_expression()).await?;
                Ok(result)
            }
        }
    }

    async fn prepare_background_tab(&mut self) -> Result<(), CdpError> {
        self.command(
            "Emulation.setFocusEmulationEnabled",
            json!({"enabled": true}),
        )
        .await?;
        self.command("Page.setWebLifecycleState", json!({"state": "active"}))
            .await?;
        self.command(
            "Emulation.setIdleOverride",
            json!({"isUserActive": true, "isScreenUnlocked": true}),
        )
        .await
        .map(|_| ())
    }

    async fn insert_text(
        &mut self,
        ticket: &str,
        text: &str,
        guard: Value,
    ) -> Result<(), CdpError> {
        let ticket = serde_json::to_string(ticket).map_err(|_| CdpError::Protocol)?;
        let focused = self
            .command(
                "Runtime.evaluate",
                json!({
                        "expression": format!("({CHATGPT_INPUT})({ticket},{guard})"),
                    "awaitPromise": true,
                    "returnByValue": true,
                    "userGesture": false,
                }),
            )
            .await?;
        if focused == "unknown" {
            return Err(CdpError::OutcomeUnknown { request_id: 0 });
        }
        if focused.as_bool() != Some(true) {
            return Err(CdpError::Protocol);
        }
        if text.is_empty() {
            return Ok(());
        }
        self.command("Input.insertText", json!({"text": text}))
            .await
            .map(|_| ())
    }

    pub(crate) async fn location(&mut self) -> Result<Value, CdpError> {
        match self {
            Self::Direct(connection) => {
                connection
                    .evaluate(
                        "({origin:location.origin,path:location.pathname,href:location.href})",
                    )
                    .await
            }
            Self::Extension { link, tab, .. } => link.call("location", json!({"tab":tab})).await,
            Self::Bezbrowser { .. } => self.command("Runtime.evaluate", json!({
                "expression": "({origin:location.origin,path:location.pathname,href:location.href})",
                "awaitPromise": true,
                "returnByValue": true,
                "userGesture": false,
            })).await,
        }
    }

    pub(crate) async fn href(&mut self) -> Result<Value, CdpError> {
        match self {
            Self::Direct(connection) => connection.evaluate("location.href").await,
            _ => Ok(self.location().await?["href"].clone()),
        }
    }

    pub(crate) async fn wait_for_origin(&mut self, origin: &str) -> Result<bool, CdpError> {
        match self {
            Self::Direct(connection) => connection.wait_for_origin(origin).await,
            Self::Extension { .. } => Ok(self.location().await?["origin"] == origin),
            Self::Bezbrowser { .. } => {
                let deadline = Instant::now() + Duration::from_secs(12);
                while Instant::now() < deadline {
                    match self.location().await {
                        Ok(value) if value["origin"].as_str() == Some(origin) => return Ok(true),
                        Ok(_) | Err(CdpError::Protocol) => {
                            tokio::time::sleep(Duration::from_millis(200)).await
                        }
                        Err(error) => return Err(error),
                    }
                }
                Ok(false)
            }
        }
    }

    pub(super) async fn list_targets(&mut self) -> Result<Vec<CdpTargetInfo>, CdpError> {
        match self {
            Self::Direct(connection) => connection.list_targets().await,
            Self::Extension { link, identity, .. } => {
                let tabs = link.call("list", Value::Null).await?;
                tabs.as_array()
                    .ok_or(CdpError::Protocol)?
                    .iter()
                    .map(|tab| {
                        let id = tab["id"].as_u64().ok_or(CdpError::Protocol)?;
                        let url = tab["url"].as_str().ok_or(CdpError::Protocol)?;
                        Ok(CdpTargetInfo {
                            target_id: format!("{TAB_PREFIX}{id}"),
                            browser_context_id: Some(identity.browser_context_id.clone()),
                            target_type: "page".into(),
                            url: url.into(),
                        })
                    })
                    .collect()
            }
            Self::Bezbrowser {
                mcp,
                browser_id,
                session_id,
                tab,
                lease,
                ..
            } => {
                // A tab listing is a browser command too, so renew the lease
                // before asking bezbrowser for its current targets.
                let session_id = session_id.clone();
                let tab = *tab;
                renew_lease(mcp, browser_id, &session_id, tab, lease).await?;
                let tabs = call_mcp(
                    mcp.clone(),
                    "browser_tabs",
                    json!({"action": "list", "browserId": browser_id}),
                )
                .await?;
                let tabs = tabs
                    .as_array()
                    .or_else(|| tabs["tabs"].as_array())
                    .or_else(|| tabs["items"].as_array())
                    .ok_or(CdpError::Protocol)?;
                tabs.iter()
                    .map(|tab| {
                        let id = tab_id(tab).ok_or(CdpError::Protocol)?;
                        Ok(CdpTargetInfo {
                            target_id: format!("{BEZBROWSER_TAB_PREFIX}{id}"),
                            browser_context_id: Some(browser_id.clone()),
                            target_type: "page".into(),
                            url: tab["url"].as_str().unwrap_or_default().into(),
                        })
                    })
                    .collect()
            }
        }
    }

    pub(crate) async fn evaluate(&mut self, expression: &str) -> Result<Value, CdpError> {
        match self {
            Self::Direct(connection) => connection.evaluate(expression).await,
            Self::Extension { .. } => Err(CdpError::Protocol),
            Self::Bezbrowser { .. } => {
                self.command(
                    "Runtime.evaluate",
                    json!({
                        "expression": expression,
                        "awaitPromise": true,
                        "returnByValue": true,
                        "userGesture": false,
                    }),
                )
                .await
            }
        }
    }

    pub(crate) async fn upload_files(
        &mut self,
        selector: &str,
        files: &[crate::adapters::browser::BrowserAttachment],
    ) -> Result<(), CdpError> {
        let Self::Bezbrowser {
            mcp,
            browser_id,
            session_id,
            tab,
            lease,
            ..
        } = self
        else {
            return Err(CdpError::Protocol);
        };
        renew_lease(mcp, browser_id, session_id, *tab, lease).await?;
        let files = files
            .iter()
            .map(|file| {
                json!({
                    "name": file.name,
                    "mimeType": file.mime_type,
                    "data": file.data_base64,
                })
            })
            .collect::<Vec<_>>();
        call_mcp(
            mcp.clone(),
            "browser_files_upload",
            json!({
                "browserId": browser_id,
                "tabId": tab,
                "leaseId": lease.id,
                "selector": selector,
                "files": files,
            }),
        )
        .await
        .map(|_| ())
    }

    pub(crate) async fn close(self) {
        match self {
            Self::Direct(connection) => connection.close().await,
            Self::Bezbrowser {
                mcp,
                browser_id,
                session_id,
                tab,
                mut lease,
                ..
            } => {
                if renew_lease(&mcp, &browser_id, &session_id, tab, &mut lease)
                    .await
                    .is_ok()
                {
                    let _ = call_mcp_blocking(
                        mcp,
                        "browser_tab_release",
                        json!({
                            "browserId": browser_id, "tabId": tab, "leaseId": lease.id,
                        }),
                    )
                    .await;
                }
            }
            Self::Extension { .. } => {}
        }
    }

    pub(crate) async fn close_created_target(self) {
        match self {
            Self::Direct(connection) => connection.close_created_target().await,
            Self::Extension {
                link,
                tab: Some(tab),
                created: true,
                ..
            } => {
                let _ = link.call("close", json!({"tab":tab})).await;
            }
            Self::Extension { .. } => {}
            Self::Bezbrowser {
                mcp,
                browser_id,
                session_id,
                tab,
                mut lease,
                created: true,
                ..
            } => {
                if renew_lease(&mcp, &browser_id, &session_id, tab, &mut lease)
                    .await
                    .is_ok()
                {
                    let _ = call_mcp_blocking(mcp, "browser_tabs", json!({
                        "action": "close", "browserId": browser_id, "tabId": tab, "leaseId": lease.id,
                    })).await;
                }
            }
            Self::Bezbrowser { .. } => {}
        }
    }

    async fn command(&mut self, method: &str, params: Value) -> Result<Value, CdpError> {
        let Self::Bezbrowser {
            mcp,
            browser_id,
            session_id: lease_session_id,
            tab,
            lease,
            ..
        } = self
        else {
            return Err(CdpError::Protocol);
        };
        renew_lease(mcp, browser_id, lease_session_id, *tab, lease).await?;
        let args = json!({
            "browserId": browser_id,
            "tabId": tab,
            "leaseId": lease.id,
            "method": method,
            "params": params,
        });
        let result = call_mcp(mcp.clone(), "browser_cdp", args).await?;
        cdp_value(result)
    }
}

pub(super) async fn call_mcp(
    mcp: Arc<dyn BrowserMcp + Send + Sync>,
    tool: &'static str,
    args: Value,
) -> Result<Value, CdpError> {
    tokio::task::spawn_blocking(move || mcp.call(tool, args))
        .await
        .map_err(|_| CdpError::Closed)?
        .map_err(map_mcp_error)
}

async fn call_mcp_blocking(
    mcp: Arc<dyn BrowserMcp + Send + Sync>,
    tool: &'static str,
    args: Value,
) -> Result<Value, CdpError> {
    call_mcp(mcp, tool, args).await
}

fn map_mcp_error(error: crate::application::completion::ParentSinkError) -> CdpError {
    if error.code == "browser_chat_tool_error" && error.message == "TAB_NOT_FOUND" { return CdpError::TabNotFound; }
    if error.code == "browser_chat_tool_error" && error.message == "ROUTE_MISMATCH" { return CdpError::InvalidIdentity; }
    match error.code {
        "browser_chat_transport_unknown" | "browser_chat_timeout" => {
            CdpError::OutcomeUnknown { request_id: 0 }
        }
        "browser_chat_unreachable" => CdpError::Connect,
        _ => CdpError::Protocol,
    }
}

async fn renew_lease(
    mcp: &Arc<dyn BrowserMcp + Send + Sync>,
    browser_id: &str,
    session_id: &str,
    tab: u64,
    lease: &mut BezbrowserLease,
) -> Result<(), CdpError> {
    if lease.expires_at.saturating_duration_since(Instant::now()) > LEASE_RENEWAL_WINDOW {
        return Ok(());
    }
    let mut args = json!({
        "browserId": browser_id,
        "tabId": tab,
        "leaseId": lease.id,
        "owner": lease.owner,
        "ttlMs": LEASE_TTL.as_millis(),
    });
    if !session_id.is_empty() {
        args["sessionId"] = json!(session_id);
    }
    let result = call_mcp(mcp.clone(), "browser_tab_claim", args).await?;
    if let Some(id) = lease_id(&result) {
        lease.id = id;
    }
    lease.expires_at = Instant::now() + LEASE_TTL;
    Ok(())
}

pub(crate) fn cdp_value(value: Value) -> Result<Value, CdpError> {
    if value.get("exceptionDetails").is_some() {
        return Err(CdpError::Protocol);
    }
    if let Some(result) = value.get("result") {
        if result.get("exceptionDetails").is_some() {
            return Err(CdpError::Protocol);
        }
        if let Some(value) = result.get("value") {
            return Ok(value.clone());
        }
    }
    Ok(value)
}

fn tab_id(value: &Value) -> Option<u64> {
    value["tab"]
        .get("tabId")
        .and_then(Value::as_u64)
        .or_else(|| value["tab"].get("id").and_then(Value::as_u64))
        .or_else(|| value["tabId"].as_u64())
        .or_else(|| value["id"].as_u64())
}

fn parse_bezbrowser_tab(target: &str) -> Option<u64> {
    target
        .strip_prefix(BEZBROWSER_TAB_PREFIX)
        .or_else(|| target.strip_prefix("extension-tab-"))
        .or_else(|| target.strip_prefix("tab-"))
        .or(Some(target))
        .and_then(|value| value.parse().ok())
}

fn lease_id(value: &Value) -> Option<String> {
    value["lease"]["leaseId"]
        .as_str()
        .or_else(|| value["leaseId"].as_str())
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

fn session_id(value: &Value) -> String {
    value["sessionId"]
        .as_str()
        .or_else(|| value["session_id"].as_str())
        .unwrap_or_default()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError};
    use base64::{Engine, engine::general_purpose::STANDARD};
    use futures_util::{SinkExt, StreamExt};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };
    use tokio::net::TcpListener;
    use tokio_tungstenite::{
        accept_async, connect_async,
        tungstenite::{Message, client::IntoClientRequest},
    };

    #[derive(Default)]
    struct FakeMcp {
        calls: Mutex<Vec<(String, Value)>>,
        drop_cdp: AtomicBool,
        fail_claim: bool,
        false_click: bool,
        drop_upload: bool,
        guard_unknown: bool,
    }

    impl BrowserMcp for FakeMcp {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            self.calls.lock().unwrap().push((tool.into(), args.clone()));
            if tool == "browser_tab_claim" && self.fail_claim {
                return Err(ParentSinkError::unknown("browser_chat_tool_error"));
            }
            if tool == "browser_cdp" && self.drop_cdp.load(Ordering::Relaxed) {
                return Err(ParentSinkError::unknown("browser_chat_transport_unknown"));
            }
            if tool == "browser_files_upload" && self.drop_upload {
                return Err(ParentSinkError::unknown("browser_chat_transport_unknown"));
            }
            match tool {
                "browser_tabs" if args["action"] == "create" => Ok(json!({
                    "tab": {"tabId": 41}, "lease": {"leaseId": "lease-1"}, "sessionId": "session-1"
                })),
                "browser_tabs" if args["action"] == "list" => Ok(json!({
                    "browserId": "browser",
                    "tabs": [{"tabId": 41, "url": "https://chatgpt.com/"}],
                    "leases": []
                })),
                "browser_tab_claim" => Ok(json!({
                    "lease": {"leaseId": "lease-renewed"}, "sessionId": "session-1"
                })),
                "browser_cdp" if args.get("sessionId").is_some() => {
                    Err(ParentSinkError::unknown("browser_chat_tool_error"))
                }
                "browser_cdp"
                    if args["method"] == "Runtime.evaluate"
                        && args["params"]["expression"]
                            .as_str()
                            .is_some_and(|expression| {
                                expression.contains("__herderCdpInsertTextTicket")
                            }) =>
                {
                    Ok(
                        json!({"result": {"value": if self.guard_unknown { json!("unknown") } else { json!(true) }}}),
                    )
                }
                "browser_cdp"
                    if args["method"] == "Runtime.evaluate"
                        && args["params"]["expression"] == "click" =>
                {
                    Ok(json!({"result": {"value": !self.false_click}}))
                }
                "browser_cdp" => Ok(json!({"result": {"value": {
                    "origin": "https://chatgpt.com", "path": "/", "href": "https://chatgpt.com/"
                }}})),
                "browser_files_upload" => Ok(json!({"uploaded": 1})),
                "browser_tab_release" | "browser_tabs" => Ok(Value::Null),
                _ => Err(ParentSinkError::unknown("browser_chat_tool_error")),
            }
        }
    }

    fn identity() -> CdpTargetIdentity {
        CdpTargetIdentity {
            node_id: "node".into(),
            instance_id: "instance".into(),
            browser_context_id: String::new(),
            target_id: String::new(),
        }
    }

    #[tokio::test]
    async fn bezbrowser_claim_evaluate_and_list_are_identity_bound() {
        let fake = Arc::new(FakeMcp::default());
        let mut page = PageConnection::claim_bezbrowser(
            fake.clone(),
            "browser".into(),
            identity(),
            None,
            "https://chatgpt.com", None, None,
        )
        .await
        .unwrap();
        assert!(page.owns_target());
        assert_eq!(page.identity().target_id, "bezbrowser-tab-41");
        assert_eq!(
            page.location().await.unwrap()["origin"],
            "https://chatgpt.com"
        );
        assert_eq!(
            page.evaluate("location.origin").await.unwrap()["origin"],
            "https://chatgpt.com"
        );
        assert_eq!(page.list_targets().await.unwrap().len(), 1);
        let calls = fake.calls.lock().unwrap();
        assert_eq!(calls[0].0, "browser_tabs");
        assert_eq!(calls[0].1["active"], false);
        assert_eq!(
            calls
                .iter()
                .filter(|(tool, _)| tool == "browser_cdp")
                .count(),
            6
        );
        assert!(
            calls
                .iter()
                .filter(|(tool, _)| tool == "browser_cdp")
                .all(|(_, args)| args.get("sessionId").is_none())
        );
    }

    #[tokio::test]
    async fn bezbrowser_uploads_inline_files_to_the_selected_remote_input() {
        let fake = Arc::new(FakeMcp::default());
        let bytes: Vec<u8> = (0..10 * 1024).map(|i| (i % 256) as u8).collect();
        let mut page = PageConnection::claim_bezbrowser(
            fake.clone(),
            "browser".into(),
            identity(),
            None,
            "https://chatgpt.com", None, None,
        )
        .await
        .unwrap();
        page.upload_files(
            "[data-herder-upload=\"ticket\"]",
            &[crate::domain::attachment::InlineAttachment {
                name: "proof-10k.txt".into(),
                mime_type: "text/plain".into(),
                data_base64: STANDARD.encode(&bytes),
            }],
        )
        .await
        .unwrap();
        let calls = fake.calls.lock().unwrap();
        let (_, args) = calls
            .iter()
            .find(|(tool, _)| tool == "browser_files_upload")
            .unwrap();
        assert_eq!(args["selector"], "[data-herder-upload=\"ticket\"]");
        assert_eq!(args["browserId"], "browser");
        assert_eq!(args["tabId"], 41);
        assert_eq!(args["leaseId"], "lease-1");
        assert_eq!(args["files"][0]["name"], "proof-10k.txt");
        assert_eq!(args["files"][0]["mimeType"], "text/plain");
        assert_eq!(
            STANDARD
                .decode(args["files"][0]["data"].as_str().unwrap())
                .unwrap(),
            bytes
        );
        assert_eq!(
            calls
                .iter()
                .filter(|(tool, _)| tool == "browser_files_upload")
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn bezbrowser_upload_outcome_unknown_is_not_repeated() {
        let fake = Arc::new(FakeMcp {
            drop_upload: true,
            ..Default::default()
        });
        let mut page = PageConnection::claim_bezbrowser(
            fake.clone(),
            "browser".into(),
            identity(),
            None,
            "https://chatgpt.com", None, None,
        )
        .await
        .unwrap();
        let result = page
            .upload_files(
                "[data-herder-upload=\"ticket\"]",
                &[crate::domain::attachment::InlineAttachment {
                    name: "proof.txt".into(),
                    mime_type: "text/plain".into(),
                    data_base64: STANDARD.encode(b"proof"),
                }],
            )
            .await;
        assert!(matches!(result, Err(CdpError::OutcomeUnknown { .. })));
        assert_eq!(
            fake.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(tool, _)| tool == "browser_files_upload")
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn bezbrowser_upload_guard_blocks_text_when_submit_is_unknown() {
        let fake = Arc::new(FakeMcp {
            guard_unknown: true,
            ..Default::default()
        });
        let mut page = PageConnection::claim_bezbrowser(
            fake.clone(),
            "browser".into(),
            identity(),
            None,
            "https://chatgpt.com", None, None,
        )
        .await
        .unwrap();
        let result = page
            .site(
                "fill",
                json!({"cdpInput":true,"cdpUploadGuard":true,
            "id":null,"scope":"scope","ticket":"ticket","text":"must not be inserted"}),
                || "fill".into(),
            )
            .await;
        assert!(matches!(result, Err(CdpError::OutcomeUnknown { .. })));
        assert!(
            !fake
                .calls
                .lock()
                .unwrap()
                .iter()
                .any(|(tool, args)| tool == "browser_cdp" && args["method"] == "Input.insertText")
        );
    }

    #[tokio::test]
    async fn bezbrowser_fill_uses_focused_cdp_input_without_lease_session() {
        let fake = Arc::new(FakeMcp::default());
        let mut page = PageConnection::claim_bezbrowser(
            fake.clone(),
            "browser".into(),
            identity(),
            None,
            "https://chatgpt.com", None, None,
        )
        .await
        .unwrap();

        page.site(
            "fill",
            json!({"cdpInput": true, "text": "PONG", "ticket": "ticket-1"}),
            || "fill".into(),
        )
        .await
        .unwrap();

        let calls = fake.calls.lock().unwrap();
        assert!(calls.iter().any(|(tool, args)| {
            tool == "browser_cdp"
                && args["method"] == "Input.insertText"
                && args["params"]["text"] == "PONG"
        }));
        assert!(calls.iter().any(|(tool, args)| {
            tool == "browser_cdp"
                && args["method"] == "Runtime.evaluate"
                && args["params"]["expression"]
                    .as_str()
                    .is_some_and(|expression| expression.contains("__herderCdpInsertTextTicket"))
        }));
    }

    #[tokio::test]
    async fn bezbrowser_click_uses_the_provider_submit_control() {
        let fake = Arc::new(FakeMcp::default());
        let mut page = PageConnection::claim_bezbrowser(
            fake.clone(),
            "browser".into(),
            identity(),
            None,
            "https://chatgpt.com", None, None,
        )
        .await
        .unwrap();

        page.site("click", json!({"cdpClick": true}), || "click".into())
            .await
            .unwrap();

        let calls = fake.calls.lock().unwrap();
        assert!(calls.iter().any(|(tool, args)| {
            tool == "browser_cdp"
                && args["method"] == "Runtime.evaluate"
                && args["params"]["expression"] == "click"
        }));
        assert!(!calls.iter().any(|(tool, args)| {
            tool == "browser_cdp" && args["method"] == "Input.dispatchKeyEvent"
        }));
    }

    #[tokio::test]
    async fn bezbrowser_click_does_not_dispatch_enter_when_composer_rejects() {
        let fake = Arc::new(FakeMcp {
            false_click: true,
            ..Default::default()
        });
        let mut page = PageConnection::claim_bezbrowser(
            fake.clone(),
            "browser".into(),
            identity(),
            None,
            "https://chatgpt.com", None, None,
        )
        .await
        .unwrap();

        page.site("click", json!({"cdpClick": true}), || "click".into())
            .await
            .unwrap();

        assert!(!fake.calls.lock().unwrap().iter().any(|(tool, args)| {
            tool == "browser_cdp" && args["method"] == "Input.dispatchKeyEvent"
        }));
    }

    #[tokio::test]
    async fn direct_and_extension_sites_never_issue_bezbrowser_cdp_commands() {
        let direct_methods = Arc::new(Mutex::new(Vec::new()));
        let direct_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let direct_address = direct_listener.local_addr().unwrap();
        let direct_methods_for_server = Arc::clone(&direct_methods);
        let direct_server = tokio::spawn(async move {
            let (stream, _) = direct_listener.accept().await.unwrap();
            let mut socket = accept_async(stream).await.unwrap();
            for _ in 0..3 {
                let Some(Ok(Message::Text(frame))) = socket.next().await else {
                    return;
                };
                let request: Value = serde_json::from_str(&frame).unwrap();
                direct_methods_for_server
                    .lock()
                    .unwrap()
                    .push(request["method"].as_str().unwrap().to_owned());
                let result = if request["method"] == "Target.getTargetInfo" {
                    json!({"targetInfo":{"targetId":"target","browserContextId":"context"}})
                } else {
                    json!({"result":{"value":true}})
                };
                socket
                    .send(Message::Text(
                        json!({"id":request["id"],"result":result})
                            .to_string()
                            .into(),
                    ))
                    .await
                    .unwrap();
            }
        });
        let direct_identity = CdpTargetIdentity {
            node_id: "node".into(),
            instance_id: "instance".into(),
            browser_context_id: "context".into(),
            target_id: "target".into(),
        };
        let direct = CdpConnection::connect_page_with_timeout(
            &format!("ws://{direct_address}/devtools/page/target"),
            direct_identity,
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        let mut direct = PageConnection::from(direct);
        direct
            .site("fill", json!({"cdpInput":true}), || "fill".into())
            .await
            .unwrap();
        direct
            .site("click", json!({"cdpClick":true}), || "click".into())
            .await
            .unwrap();
        direct.close().await;
        direct_server.await.unwrap();
        assert_eq!(
            direct_methods.lock().unwrap().as_slice(),
            [
                "Target.getTargetInfo",
                "Runtime.evaluate",
                "Runtime.evaluate"
            ]
        );
        assert!(direct_methods.lock().unwrap().iter().all(|method| {
            !method.starts_with("Input.")
                && !matches!(
                    method.as_str(),
                    "Emulation.setFocusEmulationEnabled"
                        | "Page.setWebLifecycleState"
                        | "Emulation.setIdleOverride"
                )
        }));

        let token = "a".repeat(32);
        let token_path =
            std::env::temp_dir().join(format!("herder-extension-token-{}", std::process::id()));
        let _ = std::fs::remove_file(&token_path);
        use std::{
            io::Write,
            os::unix::fs::{OpenOptionsExt, PermissionsExt},
        };
        let mut token_file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&token_path)
            .unwrap();
        token_file.write_all(token.as_bytes()).unwrap();
        assert_eq!(
            std::fs::metadata(&token_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let extension_address = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap()
            .local_addr()
            .unwrap();
        let link = ExtensionLink::bind(extension_address, &token_path, "chatgpt")
            .await
            .unwrap();
        let mut request = format!("ws://{extension_address}/browser-extension")
            .into_client_request()
            .unwrap();
        request.headers_mut().insert(
            "Origin",
            "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                .parse()
                .unwrap(),
        );
        let (mut socket, _) = connect_async(request).await.unwrap();
        socket
            .send(Message::Text(
                json!({"type":"hello","version":1,"provider":"chatgpt","token":token})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        assert!(socket.next().await.is_some());
        let extension_calls = Arc::new(Mutex::new(Vec::new()));
        let extension_calls_for_client = Arc::clone(&extension_calls);
        let client = tokio::spawn(async move {
            for _ in 0..2 {
                let Some(Ok(Message::Text(frame))) = socket.next().await else {
                    return;
                };
                let request: Value = serde_json::from_str(&frame).unwrap();
                extension_calls_for_client
                    .lock()
                    .unwrap()
                    .push(request["operation"].clone());
                socket
                    .send(Message::Text(
                        json!({"id":request["id"],"ok":true,"result":true})
                            .to_string()
                            .into(),
                    ))
                    .await
                    .unwrap();
            }
        });
        let mut extension = PageConnection::anchor(link, identity());
        extension
            .site("fill", json!({"cdpInput":true}), || "fill".into())
            .await
            .unwrap();
        extension
            .site("click", json!({"cdpClick":true}), || "click".into())
            .await
            .unwrap();
        client.await.unwrap();
        let _ = std::fs::remove_file(token_path);
        assert_eq!(extension_calls.lock().unwrap().as_slice(), ["site", "site"]);
        assert!(extension_calls.lock().unwrap().iter().all(|operation| {
            !matches!(
                operation.as_str(),
                Some("Input.insertText")
                    | Some("Input.dispatchKeyEvent")
                    | Some("Emulation.setFocusEmulationEnabled")
                    | Some("Page.setWebLifecycleState")
                    | Some("Emulation.setIdleOverride")
            )
        }));
    }

    #[tokio::test]
    async fn lease_renews_before_a_near_expiry_command() {
        let fake = Arc::new(FakeMcp::default());
        let mut page = PageConnection::claim_bezbrowser(
            fake.clone(),
            "browser".into(),
            identity(),
            None,
            "https://chatgpt.com", None, None,
        )
        .await
        .unwrap();
        if let PageConnection::Bezbrowser { lease, .. } = &mut page {
            lease.expires_at = Instant::now();
        }
        page.href().await.unwrap();
        assert_eq!(
            fake.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(tool, _)| tool == "browser_tab_claim")
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn transport_drop_is_unknown_and_attached_tabs_are_never_closed() {
        let fake = Arc::new(FakeMcp {
            drop_cdp: AtomicBool::new(false),
            ..Default::default()
        });
        let mut page = PageConnection::claim_bezbrowser(
            fake.clone(),
            "browser".into(),
            identity(),
            Some("bezbrowser-tab-41"),
            "https://chatgpt.com", None, None,
        )
        .await
        .unwrap();
        assert!(!page.owns_target());
        fake.drop_cdp.store(true, Ordering::Relaxed);
        assert!(matches!(
            page.site("send", Value::Null, || "drop".into()).await,
            Err(CdpError::OutcomeUnknown { .. })
        ));
        page.close_created_target().await;
        assert!(
            !fake
                .calls
                .lock()
                .unwrap()
                .iter()
                .any(|(tool, args)| tool == "browser_tabs" && args["action"] == "close")
        );
    }

    #[tokio::test]
    async fn lost_renewal_never_releases_or_closes_without_current_ownership() {
        let fake = Arc::new(FakeMcp {
            fail_claim: true,
            ..Default::default()
        });
        let mut page = PageConnection::claim_bezbrowser(
            fake.clone(),
            "browser".into(),
            identity(),
            None,
            "https://chatgpt.com", None, None,
        )
        .await
        .unwrap();
        if let PageConnection::Bezbrowser { lease, .. } = &mut page {
            lease.expires_at = Instant::now();
        }
        page.close().await;
        assert!(
            !fake
                .calls
                .lock()
                .unwrap()
                .iter()
                .any(|(tool, args)| { tool == "browser_tab_release" || args["action"] == "close" })
        );

        let mut page = PageConnection::claim_bezbrowser(
            fake.clone(),
            "browser".into(),
            identity(),
            None,
            "https://chatgpt.com", None, None,
        )
        .await
        .unwrap();
        if let PageConnection::Bezbrowser { lease, .. } = &mut page {
            lease.expires_at = Instant::now();
        }
        page.close_created_target().await;
        assert!(
            !fake
                .calls
                .lock()
                .unwrap()
                .iter()
                .any(|(tool, args)| { tool == "browser_tabs" && args["action"] == "close" })
        );
    }
}
