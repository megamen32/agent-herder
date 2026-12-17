//! Typed, read-only session listing from one explicitly selected OpenCode instance.

use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};

use crate::{
    application::recent::{RecentMessages, SourceMessage, normalize_recent},
    domain::{
        adapter::ReadError,
        address::{InstanceRef, SessionAddress},
    },
};

use super::connection::{OpenCodeConnection, OpenCodeConnectionError};
mod message_serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OpenCodeSessionTime {
    pub created: f64,
    pub updated: f64,
    pub busy: Option<f64>,
    pub idle: Option<f64>,
    pub archived: Option<f64>,
}

impl OpenCodeSessionTime {
    /// OpenCode keeps both transition timestamps after a turn completes. A
    /// session that never ran a turn has neither, and is idle: otherwise a
    /// freshly created session could never receive its first prompt.
    pub fn is_busy(&self) -> Option<bool> {
        match (self.busy, self.idle) {
            (Some(busy), Some(idle)) => Some(busy > idle),
            (Some(_), None) => Some(true),
            (None, Some(_)) | (None, None) => Some(false),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OpenCodeSession {
    pub address: SessionAddress,
    pub title: Option<String>,
    pub parent_session_id: Option<String>,
    pub project_id: String,
    pub outcome: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs_permission: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub time: OpenCodeSessionTime,
    pub directory: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OpenCodeSessionPage {
    pub sessions: Vec<OpenCodeSession>,
    pub previous: Option<String>,
    pub next: Option<String>,
}

#[derive(Deserialize)]
struct SessionListWire {
    data: Vec<SessionWire>,
    cursor: SessionCursorWire,
}

#[derive(Deserialize)]
struct SessionCursorWire {
    previous: Option<String>,
    next: Option<String>,
}

#[derive(Deserialize)]
struct SessionWire {
    id: String,
    title: Option<String>,
    #[serde(rename = "parentID")]
    parent_id: Option<String>,
    #[serde(rename = "projectID")]
    project_id: String,
    outcome: Option<String>,
    #[serde(rename = "needsPermission")]
    needs_permission: Option<bool>,
    model: Option<SessionModelWire>,
    time: SessionTimeWire,
    location: SessionLocationWire,
}

#[derive(Deserialize)]
struct SessionModelWire {
    #[serde(rename = "providerID")]
    provider: String,
    id: String,
}

impl SessionModelWire {
    fn qualified_id(self) -> Option<String> {
        let valid = |value: &str| !value.is_empty() && !value.chars().any(char::is_whitespace);
        if !valid(&self.provider) || self.provider.contains('/') || !valid(&self.id) {
            return None;
        }
        Some(format!("{}/{}", self.provider, self.id))
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SessionResponseWire {
    Direct(SessionWire),
    Wrapped { data: SessionWire },
}

#[derive(Deserialize)]
struct SessionTimeWire {
    created: f64,
    updated: f64,
    busy: Option<f64>,
    idle: Option<f64>,
    archived: Option<f64>,
}

#[derive(Deserialize)]
struct SessionLocationWire {
    directory: String,
}

#[derive(Deserialize)]
struct MessageListWire {
    data: Vec<MessageWire>,
    #[serde(default)]
    cursor: Option<SessionCursorWire>,
}

fn parse_message_list(
    value: serde_json::Value,
    session_id: &str,
) -> Result<MessageListWire, ReadError> {
    let rows = value["data"]
        .as_array()
        .ok_or_else(|| ReadError("missing native messages".into()))?;
    if rows.iter().any(|row| {
        ["sessionID", "sessionId"].iter().any(|field| {
            row.get(*field)
                .is_some_and(|value| value.as_str() != Some(session_id))
        })
    }) {
        return Err(ReadError(
            "OpenCode returned another session's history".into(),
        ));
    }
    serde_json::from_value(value).map_err(|error| ReadError(error.to_string()))
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum MessageWire {
    #[serde(rename = "user")]
    User {
        id: String,
        time: MessageTimeWire,
        text: String,
    },
    #[serde(rename = "assistant")]
    Assistant {
        id: String,
        #[serde(rename = "parentID")]
        parent_id: Option<String>,
        #[serde(rename = "inputMessageIDs")]
        input_message_ids: Option<Vec<String>>,
        #[serde(rename = "executionTurnID")]
        execution_turn_id: Option<String>,
        time: AssistantTimeWire,
        #[serde(default)]
        content: Vec<AssistantContentWire>,
        finish: Option<String>,
        error: Option<serde_json::Value>,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct MessageTimeWire {
    created: f64,
}

#[derive(Deserialize)]
struct AssistantTimeWire {
    created: f64,
    streamed: Option<f64>,
    completed: Option<f64>,
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum AssistantContentWire {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "tool")]
    Tool {
        state: ToolStateWire,
        time: Option<PartTimeWire>,
    },
    #[serde(rename = "reasoning")]
    Reasoning { time: Option<PartTimeWire> },
    #[serde(other)]
    Other,
}
#[derive(Deserialize)]
struct ToolStateWire {
    status: String,
}
#[derive(Deserialize)]
struct PartTimeWire {
    created: f64,
    ran: Option<f64>,
    completed: Option<f64>,
}
impl PartTimeWire {
    fn latest(&self) -> f64 {
        self.completed.or(self.ran).unwrap_or(self.created)
    }
}

/// One native OpenCode message projected without inventing turn links.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenCodeMessage {
    pub id: String,
    pub parent_id: Option<String>,
    pub input_message_ids: Option<Vec<String>>,
    pub execution_turn_id: Option<String>,
    pub role: String,
    pub text: String,
    pub created: f64,
    pub completed: Option<f64>,
    pub partial: Option<bool>,
    pub phase: Option<&'static str>,
    pub running_tool: bool,
    pub activity: f64,
    pub error: Option<serde_json::Value>,
}

/// A bounded page returned by the native message-history route.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OpenCodeSessionMessages {
    pub session_id: String,
    pub messages: Vec<OpenCodeMessage>,
    pub previous: Option<String>,
    pub next: Option<String>,
}

/// A reader whose identity and endpoint are fixed by its OpenCode connection.
#[derive(Debug, Clone)]
pub struct OpenCodeSessionReader {
    connection: OpenCodeConnection,
}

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

    /// Read the native first page (OpenCode defaults to newest 50 sessions).
    /// Any returned cursor remains opaque and is passed through unchanged.
    pub async fn list_sessions(
        &self,
        request_id: impl Into<String>,
    ) -> Result<OpenCodeSessionPage, ReadError> {
        self.session_page(request_id, "/api/session").await
    }

    pub async fn list_recent_sessions(
        &self,
        request_id: impl Into<String>,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<OpenCodeSessionPage, ReadError> {
        let mut url = self.connection.endpoint().clone();
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("limit", &limit.to_string());
            if let Some(cursor) = cursor {
                query.append_pair("cursor", cursor);
            } else {
                query
                    .append_pair("order", "desc")
                    .append_pair("archived", "false");
            }
        }
        let path = format!("/api/session?{}", url.query().unwrap_or_default());
        self.session_page(request_id, &path).await
    }

    async fn session_page(
        &self,
        request_id: impl Into<String>,
        path: &str,
    ) -> Result<OpenCodeSessionPage, ReadError> {
        let request = self
            .connection
            .request(request_id, Method::GET, path)
            .map_err(map_connection_error)?;
        // HTTP errors (especially 401) must never qualify for stale fallback.
        let response = request.send().await.map_err(|_| ReadError("session_list_transport".into()))?;
        if response.status() == StatusCode::UNAUTHORIZED {
            return Err(ReadError(
                "OpenCode session list rejected the configured identity".into(),
            ));
        }
        if !response.status().is_success() {
            return Err(ReadError(format!(
                "OpenCode session list returned HTTP {}",
                response.status().as_u16()
            )));
        }
        let bytes = response.bytes().await.map_err(|_| ReadError("session_list_transport".into()))?;
        let wire: SessionListWire = serde_json::from_slice(&bytes).map_err(|e| ReadError(e.to_string()))?;
        let mut sessions = Vec::with_capacity(wire.data.len());
        for session in wire.data {
            sessions.push(self.project_session(session)?);
        }
        Ok(OpenCodeSessionPage {
            sessions,
            previous: wire.cursor.previous,
            next: wire.cursor.next,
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
    pub async fn snapshot_messages(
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

    async fn message_page(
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
        let wire = parse_message_list(value, &address.native_session_id)?;
        Ok(OpenCodeSessionMessages {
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

    fn validate_address(&self, address: &SessionAddress) -> Result<(), ReadError> {
        if address.instance != *self.connection.instance()
            || !valid_native_session_id(&address.native_session_id)
        {
            return Err(ReadError(
                "OpenCode session address does not belong to this instance".into(),
            ));
        }
        Ok(())
    }

    fn project_session(&self, session: SessionWire) -> Result<OpenCodeSession, ReadError> {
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

fn project_message(message: MessageWire) -> Option<OpenCodeMessage> {
    match message {
        MessageWire::User { id, time, text } => Some(OpenCodeMessage {
            id,
            parent_id: None,
            input_message_ids: None,
            execution_turn_id: None,
            role: "user".into(),
            text,
            created: time.created,
            completed: None,
            partial: None,
            phase: None,
            running_tool: false,
            activity: time.created,
            error: None,
        }),
        MessageWire::Assistant {
            id,
            parent_id,
            input_message_ids,
            execution_turn_id,
            time,
            content,
            finish,
            error,
        } => {
            let mut activity = time.completed.or(time.streamed).unwrap_or(time.created);
            let mut running_tool = false;
            let mut text = String::new();
            for part in content {
                match part {
                    AssistantContentWire::Text { text: part } => text.push_str(&part),
                    AssistantContentWire::Tool { state, time } => {
                        running_tool |= matches!(state.status.as_str(), "streaming" | "running");
                        if let Some(time) = time {
                            activity = activity.max(time.latest());
                        }
                    }
                    AssistantContentWire::Reasoning { time } => {
                        if let Some(time) = time {
                            activity = activity.max(time.latest());
                        }
                    }
                    AssistantContentWire::Other => {}
                }
            }
            Some(OpenCodeMessage {
                id,
                parent_id,
                input_message_ids,
                execution_turn_id,
                role: "assistant".into(),
                text,
                created: time.created,
                completed: time.completed,
                partial: time.completed.map(|_| false),
                phase: (finish.as_deref() == Some("stop")
                    && !running_tool
                    && error.is_none()
                    && time
                        .completed
                        .is_some_and(|completed| completed >= time.created))
                .then_some("stop"),
                running_tool,
                activity,
                error,
            })
        }
        MessageWire::Other => None,
    }
}

fn valid_native_session_id(value: &str) -> bool {
    !value.is_empty()
        && value.starts_with("ses")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn map_connection_error(error: OpenCodeConnectionError) -> ReadError {
    ReadError(format!("OpenCode native read: {error}"))
}

#[test]
fn latest_opencode_transition_determines_activity() {
    let busy = Some(1795883278363.0);
    let idle = Some(1795883281932.0);
    for (busy, idle, expected) in [
        (busy, idle, Some(false)),
        (idle, busy, Some(true)),
        (idle, idle, Some(false)),
        (busy, None, Some(true)),
        (None, idle, Some(false)),
        (None, None, Some(false)),
    ] {
        let time = OpenCodeSessionTime {
            created: 0.0,
            updated: 0.0,
            busy,
            idle,
            archived: None,
        };
        assert_eq!(time.is_busy(), expected);
    }
}
