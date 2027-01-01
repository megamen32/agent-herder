use super::*;
pub struct CodexReader {
    pub(in crate::adapters::codex) connection: CodexConnection,
    pub(super) instance: CodexInstance,
    pub(super) timeout: Duration,
    pub(super) refresh_before_first_message_read: bool,
    pub(super) receipt_cursors: HashMap<(String, String, String), ReceiptCursor>,
}

/// Independent read-only connection. Telemetry cannot hold a submit, receipt or health lock.
#[derive(Clone)]
pub struct QuotaConfigReader {
    pub(super) instance: CodexInstance,
    pub(super) connection: std::sync::Arc<tokio::sync::Mutex<Option<CodexConnection>>>,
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

    /// Re-read all native skills, including those installed by a plugin or bundled with Codex.
    pub fn skills(&mut self, project: Option<&str>) -> Result<Value, CodexReadError> {
        let cwd = project.map(PathBuf::from).unwrap_or_else(|| self.instance.cwd.clone());
        Ok(self.connection.request(
            "skills/list", json!({"cwds":[cwd],"forceReload":true}), self.timeout,
        )?)
    }

    /// Read native approval and ownership metadata for this instance's configured directory.
    pub fn hooks(&mut self) -> Result<Value, CodexReadError> {
        Ok(self.connection.request(
            "hooks/list",
            json!({"cwds":[self.instance.cwd]}),
            self.timeout,
        )?)
    }

    #[cfg(test)] pub(crate) fn set_test_timeout(&mut self, timeout: Duration) { self.timeout = timeout; }
    pub fn reopen(&mut self) -> Result<(), CodexReadError> {
        self.reopen_with_deadline(None)
    }

    /// True when a shared-server proxy is gone; the next read must reopen.
    pub fn connection_unavailable(&mut self) -> bool {
        self.shared_connection_closed()
    }
    pub(super) fn shared_connection_closed(&mut self) -> bool {
        self.instance.socket_path.is_some() && self.connection.unavailable()
    }

    pub(super) fn reopen_with_deadline(&mut self, deadline: Option<Instant>) -> Result<(), CodexReadError> {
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

    pub(super) fn read_receipt_before(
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

    pub fn observe_workflow_turn(
        &mut self,
        thread_id: &str,
        turn_id: Option<&str>,
        last_message_id: Option<&str>,
    ) -> crate::workflows::AskObservation {
        use crate::workflows::{AskObservation, codex_ask_observation, workflow_read_error};
        match self.read_workflow_turn(thread_id, turn_id) {
            Ok(thread) => codex_ask_observation(&thread, turn_id, last_message_id),
            Err(error) => AskObservation {
                read_error: Some(workflow_read_error(error)),
                ..AskObservation::default()
            },
        }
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

    pub(super) fn read_workflow_turn_before(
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
