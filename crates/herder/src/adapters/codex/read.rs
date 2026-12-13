//! Read thread addresses from one explicitly selected Codex app-server profile.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};

use serde::Serialize;
use serde_json::{Value, json};

use super::connection::{CodexConnection, CodexInstance, OpenError, RpcError};
use crate::domain::adapter::{NativeReceipt, Observation};

#[derive(Debug)]
pub enum CodexReadError {
    Open(OpenError),
    Rpc(RpcError),
    ProfilePath(std::io::Error),
    ProfileMismatch { expected: PathBuf, observed: String },
    InvalidThreadList(String),
    InvalidReceipt(&'static str),
    ReceiptDeadline,
}

impl std::fmt::Display for CodexReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Open(error) => write!(f, "could not open Codex profile: {error}"),
            Self::Rpc(error) => write!(f, "Codex app-server read failed: {error}"),
            Self::ProfilePath(error) => write!(f, "could not resolve Codex profile path: {error}"),
            Self::ProfileMismatch { expected, observed } => write!(
                f,
                "Codex app-server opened a different profile: expected {}, observed {observed}",
                expected.display()
            ),
            Self::InvalidThreadList(message) => {
                write!(f, "invalid Codex thread/list response: {message}")
            }
            Self::InvalidReceipt(message) => f.write_str(message),
            Self::ReceiptDeadline => f.write_str("Codex receipt deadline elapsed"),
        }
    }
}

impl std::error::Error for CodexReadError {}

impl From<OpenError> for CodexReadError {
    fn from(value: OpenError) -> Self {
        Self::Open(value)
    }
}

impl From<RpcError> for CodexReadError {
    fn from(value: RpcError) -> Self {
        Self::Rpc(value)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NativeThread {
    /// Codex's stable native thread/session address.
    pub id: String,
    pub cwd: Option<String>,
    pub status: Option<Value>,
    /// Native last-activity time in Unix seconds.
    #[serde(skip)]
    pub updated_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NativeThreadPage {
    pub data: Vec<NativeThread>,
    pub next_cursor: Option<String>,
    pub backwards_cursor: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum NativeMessageRole {
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NativeMessage {
    pub id: String,
    pub role: NativeMessageRole,
    pub text: Option<String>,
    /// Native turn containing this item, as returned by `thread/items/list`.
    pub turn_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NativeMessagePage {
    pub data: Vec<NativeMessage>,
    pub next_cursor: Option<String>,
    pub backwards_cursor: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, serde::Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ItemSortDirection {
    #[default]
    Asc,
    Desc,
}

// Only pagination progress survives a receipt deadline. The next attempt reads
// the native head and the exact receipt page again before observing any items.
pub(super) struct ReceiptCursor {
    pub(super) head_page: Value,
    pub(super) next: String,
    pub(super) seen_cursors: HashSet<String>,
    pub(super) seen_turns: HashSet<String>,
}

#[path = "inventory_runtime.rs"]
mod inventory_runtime;

#[path = "models.rs"]
mod models;

pub struct CodexReader {
    pub(super) connection: CodexConnection,
    instance: CodexInstance,
    timeout: Duration,
    refresh_before_first_message_read: bool,
    receipt_cursors: HashMap<(String, String, String), ReceiptCursor>,
}

/// Independent read-only connection. Telemetry cannot hold a submit, receipt or health lock.
#[derive(Clone)]
pub struct QuotaConfigReader {
    instance: CodexInstance,
    connection: std::sync::Arc<tokio::sync::Mutex<Option<CodexConnection>>>,
}
impl QuotaConfigReader {
    pub fn new(instance: CodexInstance) -> Self {
        Self {
            instance,
            connection: Default::default(),
        }
    }
    pub async fn route(
        &self,
        pinned: Option<String>,
        cwd: PathBuf,
    ) -> Option<(String, Option<String>)> {
        let instance = self.instance.clone();
        let deadline = Instant::now() + Duration::from_millis(650);
        let mut slot = tokio::time::timeout(
            Duration::from_millis(650),
            self.connection.clone().lock_owned(),
        )
        .await
        .ok()?;
        tokio::task::spawn_blocking(move || {
            if slot.is_none() {
                *slot =
                    open_connection(&instance, receipt_time_left(deadline).ok()?, Some(deadline))
                        .ok();
            }
            let response = slot.as_mut()?.request(
                "config/read",
                json!({"cwd":cwd,"includeLayers":false}),
                receipt_time_left(deadline).ok()?,
            );
            let Ok(reply) = response else {
                *slot = None;
                return None;
            };
            let config = &reply["config"];
            let provider = pinned
                .as_deref()
                .or_else(|| config["model_provider"].as_str())?;
            let url = config["model_providers"][provider]["base_url"].as_str();
            let origin = match url {
                None => None,
                Some(s) => Some(reqwest::Url::parse(s).ok()?.origin().ascii_serialization()),
            };
            Some((provider.to_owned(), origin))
        })
        .await
        .ok()
        .flatten()
    }
}
impl CodexReader {
    pub fn open(instance: CodexInstance, timeout: Duration) -> Result<Self, CodexReadError> {
        let connection = open_connection(&instance, timeout, None)?;
        Ok(Self {
            connection,
            instance,
            timeout,
            refresh_before_first_message_read: true,
            receipt_cursors: HashMap::new(),
        })
    }

    #[cfg(test)] pub(crate) fn set_test_timeout(&mut self, timeout: Duration) { self.timeout = timeout; }
    pub fn reopen(&mut self) -> Result<(), CodexReadError> {
        self.reopen_with_deadline(None)
    }

    /// True when a shared-server proxy is gone; the next read must reopen.
    pub fn connection_unavailable(&mut self) -> bool {
        self.shared_connection_closed()
    }
    fn shared_connection_closed(&mut self) -> bool {
        self.instance.socket_path.is_some() && self.connection.unavailable()
    }

    fn reopen_with_deadline(&mut self, deadline: Option<Instant>) -> Result<(), CodexReadError> {
        self.receipt_cursors.clear();
        self.connection = open_connection(&self.instance, self.timeout, deadline)?;
        Ok(())
    }

    pub fn observe_admitted_recovery(
        &mut self,
        receipt: &NativeReceipt,
        key: &str,
    ) -> Result<Observation, CodexReadError> {
        if receipt.target.instance.instance_id != self.instance_id()
            || receipt.target.native_session_id.is_empty()
            || receipt.native_id.is_empty()
            || key.is_empty()
        {
            return Err(CodexReadError::InvalidReceipt(
                "invalid Codex receipt binding",
            ));
        }
        let deadline =
            Instant::now()
                .checked_add(self.timeout)
                .ok_or(CodexReadError::InvalidReceipt(
                    "invalid Codex receipt timeout",
                ))?;
        if self.shared_connection_closed() {
            self.reopen_with_deadline(Some(deadline))?;
        }
        let result = self.read_receipt_before(receipt, key, deadline);
        if matches!(&result, Err(CodexReadError::Rpc(error)) if is_stale_history_lineage(error))
            || (result.is_err() && self.shared_connection_closed())
        {
            // Restart pagination from the head on the verified replacement reader.
            self.reopen_with_deadline(Some(deadline))?;
            return self.read_receipt_before(receipt, key, deadline);
        }
        result
    }

    fn read_receipt_before(
        &mut self,
        receipt: &NativeReceipt,
        key: &str,
        deadline: Instant,
    ) -> Result<Observation, CodexReadError> {
        let binding = (
            receipt.target.native_session_id.clone(),
            receipt.native_id.clone(),
            key.to_owned(),
        );
        let mut cursor = self.receipt_cursors.remove(&binding);
        let result = self
            .connection
            .read_admitted_receipt(receipt, key, &mut cursor, deadline);
        if matches!(
            &result,
            Err(CodexReadError::ReceiptDeadline | CodexReadError::Rpc(RpcError::Timeout { .. }))
        ) && let Some(cursor) = cursor
        {
            self.receipt_cursors.insert(binding, cursor);
        }
        result
    }

    /// Bounded workflow read. Summary turns omit item progress and can omit
    /// the item following commentary, so read the bound turn's actual tail.
    pub fn read_workflow_turn(
        &mut self,
        thread_id: &str,
        expected_turn: Option<&str>,
    ) -> Result<Value, CodexReadError> {
        let deadline = Instant::now()
            .checked_add(self.timeout)
            .ok_or(CodexReadError::ReceiptDeadline)?;
        if self.connection.unavailable() {
            self.reopen_with_deadline(Some(deadline))?;
        }
        let result = self.read_workflow_turn_before(thread_id, expected_turn, deadline);
        if matches!(&result, Err(CodexReadError::Rpc(error)) if matches!(error, RpcError::NotRunning) || is_stale_history_lineage(error))
            || (result.is_err() && self.connection.unavailable())
        {
            self.reopen_with_deadline(Some(deadline))?;
            return self.read_workflow_turn_before(thread_id, expected_turn, deadline);
        }
        result
    }

    fn read_workflow_turn_before(
        &mut self,
        thread_id: &str,
        expected_turn: Option<&str>,
        deadline: Instant,
    ) -> Result<Value, CodexReadError> {
        let mut request = |method, params| {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(CodexReadError::ReceiptDeadline);
            }
            self.connection
                .request(method, params, remaining)
                .map_err(CodexReadError::from)
        };
        let mut seen = HashSet::new();
        let mut cursor = None;
        let limit = if expected_turn.is_some() { 100 } else { 1 };
        let mut turn = loop {
            let page = request(
                "thread/turns/list",
                json!({
                    "threadId": thread_id, "limit": limit, "cursor": cursor,
                    "sortDirection": "desc", "itemsView": "notLoaded"
                }),
            )?;
            let rows = page["data"].as_array().ok_or_else(|| {
                CodexReadError::InvalidThreadList("workflow turn list omitted data".into())
            })?;
            if let Some(turn) = rows
                .iter()
                .find(|row| expected_turn.is_none_or(|id| row["id"] == id))
            {
                break turn.clone();
            }
            let Some(next) = page["nextCursor"]
                .as_str()
                .filter(|_| expected_turn.is_some())
            else {
                return Ok(json!({"turns":[]}));
            };
            if !seen.insert(next.to_owned()) {
                return Err(CodexReadError::InvalidThreadList(
                    "workflow turn list repeated a cursor".into(),
                ));
            }
            cursor = Some(next.to_owned());
        };
        let turn_id = turn["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| CodexReadError::InvalidThreadList("workflow turn has no id".into()))?;
        let page = request(
            "thread/items/list",
            json!({"threadId":thread_id,"turnId":turn_id,"limit":32,"sortDirection":"desc"}),
        )?;
        let rows = page["data"].as_array().ok_or_else(|| {
            CodexReadError::InvalidThreadList("workflow turn omitted items".into())
        })?;
        let items = rows
            .iter()
            .rev()
            .map(|row| {
                row.get("item")
                    .filter(|_| row["turnId"] == turn_id)
                    .cloned()
                    .ok_or_else(|| {
                        CodexReadError::InvalidThreadList(
                            "workflow item missing or belongs to another turn".into(),
                        )
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        turn["items"] = json!(items);
        Ok(json!({"turns":[turn]}))
    }

    pub fn read_thread_status(&mut self, thread_id: &str) -> Result<Value, CodexReadError> {
        if self.shared_connection_closed() {
            self.reopen()?;
        }
        let params = json!({"threadId": thread_id, "includeTurns": false});
        let response = match self
            .connection
            .request("thread/read", params.clone(), self.timeout)
        {
            Ok(response) => response,
            Err(error) if self.shared_connection_closed() || is_stale_history_lineage(&error) => {
                // A shared server can disconnect between the health check and
                // this read. Only repeat the read on a newly verified connection.
                self.reopen()?;
                self.connection
                    .request("thread/read", params, self.timeout)?
            }
            Err(error) => return Err(error.into()),
        };
        response
            .get("thread")
            .filter(|thread| thread["id"] == thread_id)
            .cloned()
            .ok_or_else(|| CodexReadError::InvalidThreadList("missing bound thread".into()))
    }

    pub fn read_thread_with_turns(&mut self, thread_id: &str) -> Result<Value, CodexReadError> {
        let mut thread = self.read_thread_status(thread_id)?;
        // The newest 100 turns with their summary items: callers read each
        // turn's final answer, and they walk turns oldest first.
        let turns = self.connection.request(
            "thread/turns/list",
            json!({"threadId": thread_id, "cursor": null, "limit": 100, "sortDirection": "desc", "itemsView": "summary"}),
            self.timeout,
        )?;
        let data = turns.get("data").and_then(Value::as_array).ok_or_else(|| {
            CodexReadError::InvalidThreadList("thread/turns/list omitted data".into())
        })?;
        thread["turns"] = Value::Array(oldest_first(data));
        Ok(thread)
    }

    /// Optional index evidence gets one bounded RPC on the existing connection.
    /// Reopen, status reads and retries belong to mandatory reads, not enrichment.
    pub fn read_index_observation_before(
        &mut self,
        thread_id: &str,
        deadline: Instant,
    ) -> Result<Value, CodexReadError> {
        if self.shared_connection_closed() {
            return Err(CodexReadError::Rpc(RpcError::NotRunning));
        }
        let timeout = self.timeout;
        index_turn_summary(
            thread_id,
            deadline,
            Instant::now,
            |method, params, remaining| {
                self.connection
                    .request(method, params, remaining.min(timeout))
                    .map_err(CodexReadError::from)
            },
        )
    }
}

fn index_turn_summary(
    thread_id: &str,
    deadline: Instant,
    mut now: impl FnMut() -> Instant,
    mut request: impl FnMut(&str, Value, Duration) -> Result<Value, CodexReadError>,
) -> Result<Value, CodexReadError> {
    let remaining = deadline
        .checked_duration_since(now())
        .filter(|value| !value.is_zero())
        .ok_or(CodexReadError::ReceiptDeadline)?;
    let turns = request(
        "thread/turns/list",
        json!({
            "threadId":thread_id,"cursor":null,"limit":100,"sortDirection":"desc","itemsView":"summary"
        }),
        remaining,
    )?;
    if now() >= deadline {
        return Err(CodexReadError::ReceiptDeadline);
    }
    let data = turns["data"].as_array().ok_or_else(|| {
        CodexReadError::InvalidThreadList("thread/turns/list omitted data".into())
    })?;
    Ok(json!({"id":thread_id,"turns":oldest_first(data)}))
}

/// `thread/turns/list` pages newest first; a thread reads oldest first.
pub fn oldest_first(newest_first: &[Value]) -> Vec<Value> {
    newest_first.iter().rev().cloned().collect()
}

pub(super) fn receipt_time_left(deadline: Instant) -> Result<Duration, CodexReadError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|time| !time.is_zero())
        .ok_or(CodexReadError::ReceiptDeadline)
}

fn open_connection(
    instance: &CodexInstance,
    timeout: Duration,
    deadline: Option<Instant>,
) -> Result<CodexConnection, CodexReadError> {
    if let Some(deadline) = deadline {
        receipt_time_left(deadline)?;
    }
    let expected_profile =
        fs::canonicalize(&instance.code_home).map_err(CodexReadError::ProfilePath)?;
    let mut connection = CodexConnection::open_with_deadline(instance.clone(), deadline)?;
    let initialized = connection.request(
        "initialize",
        json!({
            "clientInfo": {
                "name": "agent-herder-native",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "capabilities": {"experimentalApi": true},
        }),
        match deadline {
            Some(deadline) => receipt_time_left(deadline)?,
            None => timeout,
        },
    )?;
    let observed = initialized
        .get("codexHome")
        .and_then(Value::as_str)
        .ok_or_else(|| CodexReadError::InvalidThreadList("initialize omitted codexHome".into()))?;
    if *observed != expected_profile {
        return Err(CodexReadError::ProfileMismatch {
            expected: expected_profile,
            observed: observed.to_owned(),
        });
    }
    connection.notify_with_deadline("initialized", json!({}), deadline)?;
    Ok(connection)
}

fn is_stale_history_lineage(error: &RpcError) -> bool {
    matches!(
        error,
        RpcError::Remote { message, .. }
            if message.contains("invalid paginated history lineage")
    )
}

impl CodexReader {
    pub fn instance_id(&self) -> &str {
        self.connection.instance_id()
    }

    pub fn list_threads(
        &mut self,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<NativeThreadPage, CodexReadError> {
        self.thread_page(json!({"cursor": cursor, "limit": limit}), limit)
    }

    pub fn list_recent_threads(
        &mut self,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<NativeThreadPage, CodexReadError> {
        self.thread_page(
            json!({
                "cursor": cursor, "limit": limit, "archived": false,
                "sortKey": "updated_at", "sortDirection": "desc", "modelProviders": [],
                "sourceKinds": ["cli", "vscode", "appServer", "exec", "subAgentThreadSpawn"],
                "useStateDbOnly": true,
            }),
            limit,
        )
    }

    fn thread_page(
        &mut self,
        params: Value,
        limit: u32,
    ) -> Result<NativeThreadPage, CodexReadError> {
        if limit == 0 {
            return Err(CodexReadError::InvalidThreadList(
                "limit must be positive".into(),
            ));
        }
        if self.shared_connection_closed() {
            self.reopen()?;
        }
        let result = self
            .connection
            .request("thread/list", params, self.timeout)?;
        let rows = result
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(|| CodexReadError::InvalidThreadList("missing data array".into()))?;
        let mut data = Vec::with_capacity(rows.len());
        for row in rows {
            let id = row
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| CodexReadError::InvalidThreadList("thread has no stable id".into()))?
                .to_owned();
            data.push(NativeThread {
                id,
                cwd: row.get("cwd").and_then(Value::as_str).map(str::to_owned),
                status: row.get("status").cloned(),
                updated_at: row.get("updatedAt").and_then(Value::as_u64),
            });
        }
        Ok(NativeThreadPage {
            data,
            next_cursor: optional_cursor(&result, "nextCursor")?,
            backwards_cursor: optional_cursor(&result, "backwardsCursor")?,
        })
    }

    /// Read one paginated page of user and assistant messages with native turn refs.
    /// Other Codex item kinds are intentionally omitted from this normalized view.
    pub fn list_messages(
        &mut self,
        thread_id: &str,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<NativeMessagePage, CodexReadError> {
        self.list_messages_in_order(thread_id, cursor, limit, ItemSortDirection::Asc)
    }

    pub fn list_messages_in_order(
        &mut self,
        thread_id: &str,
        cursor: Option<&str>,
        limit: u32,
        direction: ItemSortDirection,
    ) -> Result<NativeMessagePage, CodexReadError> {
        if thread_id.is_empty() || limit == 0 {
            return Err(CodexReadError::InvalidThreadList(
                "thread_id and limit must be non-empty/positive".into(),
            ));
        }
        if self.refresh_before_first_message_read || self.shared_connection_closed() {
            self.reopen()?;
            self.refresh_before_first_message_read = false;
        }
        let params = json!({
            "threadId": thread_id,
            "cursor": cursor,
            "limit": limit,
            "sortDirection": direction,
        });
        let result =
            match self
                .connection
                .request("thread/items/list", params.clone(), self.timeout)
            {
                Ok(result) => result,
                Err(error) if is_stale_history_lineage(&error) => {
                    // A reader opened before a new thread can retain a stale
                    // app-server history index. Refresh only this read connection;
                    // never replay a native mutation after an uncertain outcome.
                    self.reopen()?;
                    self.connection
                        .request("thread/items/list", params, self.timeout)?
                }
                Err(error) => return Err(error.into()),
            };
        let rows = result
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(|| CodexReadError::InvalidThreadList("missing item data array".into()))?;
        let mut data = Vec::new();
        for row in rows {
            let turn_id = row
                .get("turnId")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| CodexReadError::InvalidThreadList("item has no turn id".into()))?
                .to_owned();
            let item = row.get("item").ok_or_else(|| {
                CodexReadError::InvalidThreadList("item entry has no item".into())
            })?;
            let item_type = item.get("type").and_then(Value::as_str).unwrap_or_default();
            let role_and_text = match item_type {
                "userMessage" => {
                    let content =
                        item.get("content")
                            .and_then(Value::as_array)
                            .ok_or_else(|| {
                                CodexReadError::InvalidThreadList(
                                    "user item has no content array".into(),
                                )
                            })?;
                    let text = content
                        .iter()
                        .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
                        .filter_map(|part| part.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>();
                    (
                        NativeMessageRole::User,
                        (!text.is_empty()).then(|| text.join("")),
                    )
                }
                "agentMessage" => (
                    NativeMessageRole::Assistant,
                    Some(
                        item.get("text")
                            .and_then(Value::as_str)
                            .ok_or_else(|| {
                                CodexReadError::InvalidThreadList(
                                    "assistant item has no text".into(),
                                )
                            })?
                            .to_owned(),
                    ),
                ),
                _ => continue,
            };
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| {
                    CodexReadError::InvalidThreadList("message has no stable id".into())
                })?
                .to_owned();
            data.push(NativeMessage {
                id,
                role: role_and_text.0,
                text: role_and_text.1,
                turn_id,
            });
        }
        Ok(NativeMessagePage {
            data,
            next_cursor: optional_cursor(&result, "nextCursor")?,
            backwards_cursor: optional_cursor(&result, "backwardsCursor")?,
        })
    }
}

fn optional_cursor(result: &Value, name: &str) -> Result<Option<String>, CodexReadError> {
    match result.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(cursor)) => Ok(Some(cursor.clone())),
        Some(_) => Err(CodexReadError::InvalidThreadList(format!(
            "{name} must be a string or null"
        ))),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn workflow_status_read_needs_only_thread_read() {
        use std::fs;
        let directory = tempfile::tempdir().unwrap();
        // Keep the fixture as data; execute the stable interpreter, as create.rs does.
        let script = directory.path().join("app-server");
        fs::write(&script, "#!/usr/bin/python3\nimport json, os, sys\nfor line in sys.stdin:\n r=json.loads(line)\n if 'id' not in r: continue\n m=r['method']; p=r['params']\n if m == 'initialize': result={'codexHome':os.path.realpath(os.environ['CODEX_HOME'])}\n elif m == 'thread/read': result={'thread':{'id':p['threadId'],'status':{'type':'idle'}}}\n else: raise Exception(m)\n print(json.dumps({'id':r['id'],'result':result}), flush=True)\n").unwrap();
        let mut reader = CodexReader::open(
            CodexInstance {
                instance_id: "test".into(),
                executable: PathBuf::from("/usr/bin/python3"),
                code_home: directory.path().to_owned(),
                cwd: directory.path().to_owned(),
                socket_path: None,
            },
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(
            reader.read_thread_status("child").unwrap()["status"]["type"],
            "idle"
        );
    }

    #[test]
    fn workflow_read_reopens_exited_stdio_reader() {
        let home = tempfile::tempdir().unwrap();
        let script = home.path().join("app-server");
        fs::write(
            &script,
            r#"#!/usr/bin/python3
import json, os, sys
home = os.path.realpath(os.environ['CODEX_HOME'])
for line in sys.stdin:
    req = json.loads(line)
    if 'id' not in req: continue
    if req['method'] == 'fixture/exit': break
    if req['method'] == 'initialize': result = {'codexHome': home}
    elif req['method'] == 'thread/turns/list':
        result = {'data': [{'id': 'turn', 'status': 'inProgress'}], 'nextCursor': None}
    elif req['method'] == 'thread/items/list': result = {'data': [], 'nextCursor': None}
    else: raise AssertionError(req)
    print(json.dumps({'id': req['id'], 'result': result}), flush=True)
"#,
        )
        .unwrap();
        let mut reader = CodexReader::open(
            CodexInstance {
                instance_id: "fixture".into(),
                executable: PathBuf::from("/usr/bin/python3"),
                code_home: home.path().into(),
                cwd: home.path().into(),
                socket_path: None,
            },
            Duration::from_secs(2),
        )
        .unwrap();
        assert!(
            reader
                .connection
                .request("fixture/exit", json!({}), Duration::from_secs(2))
                .is_err()
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        while reader.connection.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            reader.read_workflow_turn("thread", Some("turn")).unwrap()["turns"][0]["id"],
            "turn"
        );
    }

    #[test]
    fn a_turn_page_is_read_oldest_first() {
        let page = [
            json!({"id":"new"}),
            json!({"id":"mid"}),
            json!({"id":"old"}),
        ];
        let ids: Vec<_> = oldest_first(&page)
            .iter()
            .map(|turn| turn["id"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(ids, ["old", "mid", "new"]);
    }

    #[test]
    fn optional_index_summary_is_one_rpc_with_an_absolute_budget_and_no_late_result() {
        let start = Instant::now();
        let deadline = start + Duration::from_millis(250);
        let clock = std::cell::Cell::new(start);
        let calls = std::cell::Cell::new(0);
        let result = index_turn_summary(
            "thread",
            deadline,
            || clock.get(),
            |method, params, timeout| {
                calls.set(calls.get() + 1);
                assert_eq!(method, "thread/turns/list");
                assert_eq!(params["threadId"], "thread");
                assert_eq!(params["itemsView"], "summary");
                assert_eq!(timeout, Duration::from_millis(250));
                clock.set(start + Duration::from_millis(249));
                Ok(json!({"data":[{"id":"new"},{"id":"old"}]}))
            },
        )
        .unwrap();
        assert_eq!(calls.get(), 1);
        assert_eq!(result["turns"], json!([{"id":"old"},{"id":"new"}]));
        assert!(matches!(
            index_turn_summary(
                "thread",
                deadline,
                || deadline,
                |_, _, _| panic!("expired observation cannot issue RPC")
            ),
            Err(CodexReadError::ReceiptDeadline)
        ));
        clock.set(start);
        let late = index_turn_summary(
            "thread",
            deadline,
            || clock.get(),
            |_, _, _| {
                clock.set(deadline);
                Ok(json!({"data":[]}))
            },
        );
        assert!(matches!(late, Err(CodexReadError::ReceiptDeadline)));
        let failed_calls = std::cell::Cell::new(0);
        let failed = index_turn_summary(
            "thread",
            deadline,
            || start,
            |_, _, _| {
                failed_calls.set(failed_calls.get() + 1);
                Err(CodexReadError::Rpc(RpcError::NotRunning))
            },
        );
        assert!(failed.is_err());
        assert_eq!(failed_calls.get(), 1, "optional metadata is never retried");
    }

    use super::*;

    #[test]
    fn refreshes_only_stale_paginated_history_errors() {
        let stale = RpcError::Remote {
            request_id: 1,
            code: Some(-32600),
            message: "invalid paginated history lineage for thread: missing source rollout".into(),
        };
        assert!(is_stale_history_lineage(&stale));
        let other = RpcError::Remote {
            request_id: 1,
            code: Some(-32600),
            message: "invalid request".into(),
        };
        assert!(!is_stale_history_lineage(&other));
    }
}
