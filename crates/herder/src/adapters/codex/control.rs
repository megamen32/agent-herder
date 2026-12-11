//! Native Codex turn submission and read-only recovery lookup.
//!
//! `clientUserMessageId` carries the caller's request key as correlation only;
//! Codex does not promise to deduplicate it. A missing lookup result is UNKNOWN,
//! never permission to submit the same request again.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use crate::domain::{
    adapter::{
        Admission, DispatchPlan, NativeReceipt, NativeSessionControl, RequestKey, SendMode,
        SubmitError,
    },
    address::{InstanceRef, SessionAddress},
};

use super::connection::{CodexConnection, CodexInstance, OpenError, RpcError};

#[path = "settings.rs"]
mod settings;

#[path = "recovery.rs"]
mod recovery;
pub(crate) use recovery::autopilot::{SemanticBaseline, SemanticTurn};
#[cfg(test)]
#[path = "control_catalog_tests.rs"]
mod catalog_tests;

fn check_listed_model(
    connection: &mut CodexConnection,
    model: &str,
    timeout: Duration,
) -> Result<(), SubmitError> {
    match connection.listed_model(model, || timeout) {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err(SubmitError::DefinitelyNotSent {
            reason: format!("unsupported_model: {model:?} is not in the instance catalog"),
        }),
        Err(error) => Err(SubmitError::DefinitelyNotSent {
            reason: format!(
                "model_catalog_unavailable: {model:?} was not checked against the instance catalog ({error})"
            ),
        }),
    }
}

const LOOKUP_PAGE_LIMIT: u32 = 200;
const LOOKUP_MAX_PAGES: usize = 128;
const LOOKUP_RETRY_LIMIT: usize = 20;
const LOOKUP_RETRY_DELAY: Duration = Duration::from_millis(100);

#[derive(Debug)]
pub enum CodexControlOpenError {
    Open(OpenError),
    Rpc(RpcError),
    ProfilePath(std::io::Error),
    ProfileMismatch { expected: PathBuf, observed: String },
    InstanceMismatch,
    InvalidTimeout,
}

impl std::fmt::Display for CodexControlOpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Open(error) => write!(f, "could not open Codex profile: {error}"),
            Self::Rpc(error) => write!(f, "Codex app-server initialization failed: {error}"),
            Self::ProfilePath(error) => write!(f, "could not resolve Codex profile path: {error}"),
            Self::ProfileMismatch { expected, observed } => write!(
                f,
                "Codex app-server opened a different profile: expected {}, observed {observed}",
                expected.display()
            ),
            Self::InstanceMismatch => {
                f.write_str("Codex process and configured instance identity do not match")
            }
            Self::InvalidTimeout => f.write_str("Codex request timeout must be positive"),
        }
    }
}

impl std::error::Error for CodexControlOpenError {}

impl From<OpenError> for CodexControlOpenError {
    fn from(value: OpenError) -> Self {
        Self::Open(value)
    }
}

impl From<RpcError> for CodexControlOpenError {
    fn from(value: RpcError) -> Self {
        Self::Rpc(value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestReceiptLookup {
    Found(NativeReceipt),
    /// No matching `clientId` was visible. This is not evidence that no submit occurred.
    NotFound,
    /// More than one native turn used this correlation value; no turn is guessed.
    Ambiguous,
}

/// Result of one exact native Codex turn interrupt attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InterruptOutcome {
    /// Codex acknowledged the interrupt, or an uncertain attempt was confirmed
    /// as interrupted by a subsequent read-only lookup of the same turn.
    Interrupted,
    /// The exact turn was not active before any interrupt request was sent.
    DefinitelyNotSent { reason: String },
    /// The interrupt may have been applied, but exact-turn readback did not
    /// prove that it completed. Never retry this operation automatically.
    OutcomeUnknown { reason: String },
}

#[derive(Debug)]
pub enum RequestLookupError {
    Rpc(RpcError),
    InvalidTarget,
    InvalidRequestKey,
    InvalidResponse(String),
    PaginationLimit,
}

impl std::fmt::Display for RequestLookupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rpc(error) => write!(f, "Codex receipt lookup failed: {error}"),
            Self::InvalidTarget => f.write_str("Codex receipt lookup target is not this instance"),
            Self::InvalidRequestKey => f.write_str("Codex request key is empty or too long"),
            Self::InvalidResponse(reason) => {
                write!(f, "invalid Codex receipt lookup response: {reason}")
            }
            Self::PaginationLimit => {
                f.write_str("Codex receipt lookup did not finish within its page limit")
            }
        }
    }
}

impl std::error::Error for RequestLookupError {}

struct ControlState {
    connection: CodexConnection,
    /// Only threads created by this control object may receive an ordinary turn/start.
    /// This is a local scope check, not a native concurrency fence.
    owned_threads: HashSet<String>,
    initial_settings: HashMap<String, crate::domain::turn_settings::TurnSettings>,
    recovery_subscriptions: HashSet<String>,
}

/// A single native Codex app-server connection bound to one configured instance.
pub struct CodexControl {
    instance: InstanceRef,
    process: CodexInstance,
    timeout: Duration,
    state: Mutex<ControlState>,
}

impl CodexControl {
    pub fn open(
        process: CodexInstance,
        instance: InstanceRef,
        timeout: Duration,
    ) -> Result<Self, CodexControlOpenError> {
        if timeout.is_zero() {
            return Err(CodexControlOpenError::InvalidTimeout);
        }
        if process.instance_id != instance.instance_id {
            return Err(CodexControlOpenError::InstanceMismatch);
        }
        let connection = Self::connect(&process, timeout)?;
        Ok(Self {
            instance,
            process,
            timeout,
            state: Mutex::new(ControlState {
                connection,
                owned_threads: HashSet::new(),
                initial_settings: HashMap::new(),
                recovery_subscriptions: HashSet::new(),
            }),
        })
    }

    fn connect(
        process: &CodexInstance,
        timeout: Duration,
    ) -> Result<CodexConnection, CodexControlOpenError> {
        let expected_profile =
            fs::canonicalize(&process.code_home).map_err(CodexControlOpenError::ProfilePath)?;
        let mut connection = CodexConnection::open(process.clone())?;
        let initialized = connection.request(
            "initialize",
            json!({
                "clientInfo": {
                    "name": "agent-herder-native",
                    "version": env!("CARGO_PKG_VERSION"),
                },
                // Required by this app-server version to expose experimentalApi
                // methods such as thread/items/list used for read-only receipt lookup.
                "capabilities": {"experimentalApi": true},
            }),
            timeout,
        )?;
        let observed = initialized
            .get("codexHome")
            .and_then(Value::as_str)
            .ok_or_else(|| CodexControlOpenError::ProfileMismatch {
                expected: expected_profile.clone(),
                observed: "initialize omitted codexHome".into(),
            })?;
        if *observed != expected_profile {
            return Err(CodexControlOpenError::ProfileMismatch {
                expected: expected_profile,
                observed: observed.to_owned(),
            });
        }
        connection.notify("initialized", json!({}))?;
        Ok(connection)
    }

    pub fn instance(&self) -> &InstanceRef {
        &self.instance
    }

    /// The Codex data home this control was opened for.
    pub fn code_home(&self) -> &std::path::Path {
        &self.process.code_home
    }

    /// Whether the instance catalog lists `model`; `Err` when it cannot be read.
    pub fn model_in_catalog(&self, model: &str) -> Result<bool, String> {
        let mut state = self
            .state
            .try_lock()
            .map_err(|_| "Codex control connection is busy or unavailable".to_owned())?;
        state
            .connection
            .listed_model(model, || self.timeout)
            .map(|listed| listed.is_some())
            .map_err(|error| error.to_string())
    }

    /// Create one empty native thread. `thread/start` has no request-key field;
    /// any uncertain result must remain UNKNOWN and must not be replayed.
    pub fn start_thread(&self, cwd: &str) -> Result<SessionAddress, SubmitError> {
        self.start_thread_with_options(cwd, &Default::default())
    }

    pub(super) fn start_thread_with_options(
        &self,
        cwd: &str,
        options: &crate::application::scoped_stop::CodexCreateOptions,
    ) -> Result<SessionAddress, SubmitError> {
        if cwd.trim().is_empty() {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "Codex thread cwd is empty".into(),
            });
        }
        let mut state = self
            .state
            .try_lock()
            .map_err(|_| SubmitError::DefinitelyNotSent {
                reason: "Codex control connection is busy or unavailable".into(),
            })?;
        let mut params = json!({"cwd": cwd});
        if let Some(model) = &options.model {
            // An id outside the instance catalog must not reach codex: the
            // native start would fall back or fail without a usable reason.
            check_listed_model(&mut state.connection, model, self.timeout)?;
            params["model"] = json!(model);
        }
        if let Some(effort) = &options.reasoning_effort {
            params["config"] = json!({"model_reasoning_effort":effort});
        }
        if let Some(tier) = &options.service_tier {
            params["serviceTier"] = json!(if tier == "normal" {
                "default"
            } else {
                tier.as_str()
            });
        }
        let result = state
            .connection
            .request("thread/start", params, self.timeout);
        let result = match result {
            Ok(result) => result,
            Err(error) => return Err(map_rpc_error(error)),
        };
        let thread_id = result
            .get("thread")
            .and_then(|thread| thread.get("id"))
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty());
        let Some(thread_id) = thread_id else {
            return Err(SubmitError::OutcomeUnknown {
                receipt: None,
                reason: "Codex thread/start response omitted the native thread ID".into(),
            });
        };
        let thread_id = thread_id.to_owned();
        if let Some(name) = &options.name {
            state
                .connection
                .request(
                    "thread/name/set",
                    json!({"threadId":thread_id,"name":name}),
                    self.timeout,
                )
                .map_err(|_| SubmitError::OutcomeUnknown {
                    receipt: None,
                    reason: "thread name not confirmed".into(),
                })?;
        }
        // Before the first turn Codex may not have persisted a rollout to resume.
        // Its thread/start response already contains the effective initial settings.
        let initial = crate::domain::turn_settings::TurnSettings {
            model: result["model"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| options.model.clone()),
            reasoning_effort: result["reasoningEffort"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| options.reasoning_effort.clone()),
            service_tier: match result.get("serviceTier") {
                Some(v) if v.is_null() || v == "default" || v == "normal" => Some("normal".into()),
                Some(v) if v == "priority" || v == "fast" => Some("fast".into()),
                _ => options.service_tier.clone(),
            },
            output_schema: None,
        };
        state.initial_settings.insert(thread_id.clone(), initial);
        state.owned_threads.insert(thread_id.clone());
        Ok(SessionAddress {
            instance: self.instance.clone(),
            native_session_id: thread_id,
        })
    }

    pub fn set_thread_archived(&self, native_id: &str, archived: bool) -> Result<Value, ()> {
        let mut state = self.state.lock().map_err(|_| ())?;
        state
            .connection
            .request(
                if archived {
                    "thread/archive"
                } else {
                    "thread/unarchive"
                },
                json!({"threadId":native_id}),
                self.timeout,
            )
            .map_err(|_| ())?;
        Ok(json!({"ok":true,"sessionId":native_id}))
    }

    /// Rename one existing native thread in place. Codex exposes this as
    /// `thread/name/set`; read it back so callers never mistake an ACK for the
    /// applied title.
    pub fn rename_thread(&self, native_id: &str, name: &str) -> Result<Value, String> {
        let name = name.trim();
        if native_id.trim().is_empty() || name.is_empty() {
            return Err("thread id and name must be non-empty".into());
        }
        let mut state = self
            .state
            .lock()
            .map_err(|_| "Codex control connection lock poisoned".to_owned())?;
        let before = state
            .connection
            .request(
                "thread/read",
                json!({"threadId":native_id,"includeTurns":false}),
                self.timeout,
            )
            .map_err(|error| error.to_string())?;
        let previous = before
            .get("thread")
            .filter(|thread| thread.get("id").and_then(Value::as_str) == Some(native_id))
            .and_then(|thread| thread.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if before
            .get("thread")
            .and_then(|thread| thread.get("id"))
            .and_then(Value::as_str)
            != Some(native_id)
        {
            return Err(format!("Codex thread {native_id} was not found"));
        }
        state
            .connection
            .request(
                "thread/name/set",
                json!({"threadId":native_id,"name":name}),
                self.timeout,
            )
            .map_err(|error| error.to_string())?;
        let after = state
            .connection
            .request(
                "thread/read",
                json!({"threadId":native_id,"includeTurns":false}),
                self.timeout,
            )
            .map_err(|error| error.to_string())?;
        let applied = after
            .get("thread")
            .filter(|thread| thread.get("id").and_then(Value::as_str) == Some(native_id))
            .and_then(|thread| thread.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if applied != name {
            return Err(format!(
                "Codex kept the title {applied:?} instead of {name:?}"
            ));
        }
        Ok(json!({"ok":true,"sessionId":native_id,"previousTitle":previous,"title":applied}))
    }

    /// Read the exact thread on this control connection. Fresh Codex threads
    /// may not yet be visible to a different app-server process.
    pub fn read_snapshot_thread(
        &self,
        target: &SessionAddress,
    ) -> Result<Value, crate::domain::adapter::ReadError> {
        self.read_thread_snapshot(target, false)
    }

    pub fn read_delivery_snapshot(
        &self,
        target: &SessionAddress,
    ) -> Result<Value, crate::domain::adapter::ReadError> {
        let mut thread = self.read_snapshot_thread(target)?;
        match thread["status"]["type"].as_str() {
            Some("active") => self.read_thread_snapshot(target, true),
            Some("idle") if thread["turns"].is_null() => {
                thread["turns"] = json!([]);
                Ok(thread)
            }
            _ => Ok(thread),
        }
    }

    fn read_thread_snapshot(
        &self,
        target: &SessionAddress,
        include_turns: bool,
    ) -> Result<Value, crate::domain::adapter::ReadError> {
        use crate::domain::adapter::ReadError;
        if target.instance != self.instance || target.native_session_id.is_empty() {
            return Err(ReadError("wrong Codex instance or empty thread".into()));
        }
        let mut state = self
            .state
            .lock()
            .map_err(|_| ReadError("Codex control lock poisoned".into()))?;
        let response = state
            .connection
            .request(
                "thread/read",
                json!({"threadId": target.native_session_id, "includeTurns": include_turns}),
                self.timeout,
            )
            .map_err(|e| ReadError(e.to_string()))?;
        let thread = response
            .get("thread")
            .filter(|t| {
                t.get("id").and_then(Value::as_str) == Some(target.native_session_id.as_str())
            })
            .ok_or_else(|| ReadError("thread identity mismatch".into()))?;
        Ok(thread.clone())
    }

    /// Hold a Herder-side queued delivery until Codex reports no running turn.
    /// The durable intent is prepared before this method is called.
    pub fn wait_for_idle(&self, target: &SessionAddress) -> Result<(), SubmitError> {
        let deadline = Instant::now() + Duration::from_secs(300);
        loop {
            self.read_snapshot_thread(target)
                .map_err(|error| SubmitError::DefinitelyNotSent { reason: error.0 })?;
            let mut state = self
                .state
                .lock()
                .map_err(|_| SubmitError::DefinitelyNotSent {
                    reason: "Codex control lock poisoned".into(),
                })?;
            let response = state
                .connection
                .request(
                    "thread/turns/list",
                    json!({
                        "threadId": target.native_session_id,
                        "cursor": null,
                        "limit": LOOKUP_PAGE_LIMIT,
                        "sortDirection": "desc",
                        "itemsView": "notLoaded"
                    }),
                    self.timeout,
                )
                .map_err(|error| SubmitError::DefinitelyNotSent {
                    reason: error.to_string(),
                })?;
            let busy = response
                .get("data")
                .and_then(Value::as_array)
                .ok_or_else(|| SubmitError::DefinitelyNotSent {
                    reason: "thread/turns/list response omitted data array".into(),
                })?
                .iter()
                .any(|turn| turn.get("status").and_then(Value::as_str) == Some("inProgress"));
            drop(state);
            if !busy {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(SubmitError::DefinitelyNotSent {
                    reason: "Codex turn remained busy while queued delivery waited".into(),
                });
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Search only native `userMessage.clientId` values. A miss or ambiguity
    /// never authorizes another submit. The caller may persist a unique Found receipt.
    pub fn lookup_request(
        &self,
        target: &SessionAddress,
        key: &RequestKey,
    ) -> Result<RequestReceiptLookup, RequestLookupError> {
        if target.instance != self.instance || target.native_session_id.is_empty() {
            return Err(RequestLookupError::InvalidTarget);
        }
        if key.0.is_empty() || key.0.len() > 4096 {
            return Err(RequestLookupError::InvalidRequestKey);
        }
        let mut state = self.state.lock().map_err(|_| {
            RequestLookupError::InvalidResponse("connection lock is poisoned".into())
        })?;
        if self.process.socket_path.is_some() && state.connection.unavailable() {
            // A lost submit ACK may close the proxy. Reconnect only to read the
            // original clientUserMessageId from the same verified native profile.
            state.connection = Self::connect(&self.process, self.timeout).map_err(|_| {
                RequestLookupError::InvalidResponse("Codex receipt connection unavailable".into())
            })?;
        }
        let mut cursor: Option<String> = None;
        let mut seen_cursors = HashSet::new();
        let mut matched_turn: Option<String> = None;
        for _ in 0..LOOKUP_MAX_PAGES {
            let mut transient_retries = 0;
            let response = loop {
                let result = state.connection.request(
                    "thread/items/list",
                    json!({
                        "threadId": target.native_session_id,
                        "cursor": cursor,
                        "limit": LOOKUP_PAGE_LIMIT,
                        "sortDirection": "desc",
                    }),
                    self.timeout,
                );
                match result {
                    Ok(response) => break response,
                    Err(
                        error @ RpcError::Remote {
                            code: Some(-32601), ..
                        },
                    ) if matches!(
                        &error,
                        RpcError::Remote { message, .. }
                            if message == "thread/items/list is not supported yet"
                    ) =>
                    {
                        if transient_retries >= LOOKUP_RETRY_LIMIT {
                            return Err(RequestLookupError::Rpc(error));
                        }
                        transient_retries += 1;
                        std::thread::sleep(LOOKUP_RETRY_DELAY);
                    }
                    Err(error) => return Err(RequestLookupError::Rpc(error)),
                }
            };
            let rows = response
                .get("data")
                .and_then(Value::as_array)
                .ok_or_else(|| RequestLookupError::InvalidResponse("missing data array".into()))?;
            for row in rows {
                let item = row.get("item").ok_or_else(|| {
                    RequestLookupError::InvalidResponse("item row omitted item".into())
                })?;
                if item.get("type").and_then(Value::as_str) != Some("userMessage")
                    || item.get("clientId").and_then(Value::as_str) != Some(key.0.as_str())
                {
                    continue;
                }
                let turn_id = row
                    .get("turnId")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .ok_or_else(|| {
                        RequestLookupError::InvalidResponse(
                            "matching user message omitted turnId".into(),
                        )
                    })?
                    .to_owned();
                if matched_turn.as_ref().is_some_and(|prior| prior != &turn_id) {
                    return Ok(RequestReceiptLookup::Ambiguous);
                }
                matched_turn = Some(turn_id);
            }
            let next = response
                .get("nextCursor")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_owned);
            match next {
                None => {
                    return Ok(match matched_turn {
                        Some(native_id) => RequestReceiptLookup::Found(NativeReceipt {
                            target: target.clone(),
                            native_id,
                        }),
                        None => RequestReceiptLookup::NotFound,
                    });
                }
                Some(next) if !seen_cursors.insert(next.clone()) => {
                    return Err(RequestLookupError::InvalidResponse(
                        "repeated pagination cursor".into(),
                    ));
                }
                Some(next) => cursor = Some(next),
            }
        }
        Err(RequestLookupError::PaginationLimit)
    }

    /// Release a write fence only on a terminal turn correlated to this exact request.
    pub fn request_finished(&self, target: &SessionAddress, key: &RequestKey) -> bool {
        let Ok(RequestReceiptLookup::Found(receipt)) = self.lookup_request(target, key) else {
            return false;
        };
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        matches!(
            read_turn_status(
                &mut state.connection,
                &target.native_session_id,
                &receipt.native_id,
                Instant::now() + self.timeout,
            )
            .ok()
            .flatten()
            .as_deref(),
            Some("completed" | "interrupted" | "failed")
        )
    }

    /// Interrupt exactly the caller-supplied native turn. This never chooses
    /// a different active turn and never retries a possibly-sent interrupt.
    pub fn interrupt_exact(
        &self,
        target: &SessionAddress,
        native_turn_id: &str,
    ) -> InterruptOutcome {
        if target.instance != self.instance {
            return InterruptOutcome::DefinitelyNotSent {
                reason: "Codex interrupt target does not belong to this configured instance".into(),
            };
        }
        if target.native_session_id.trim().is_empty()
            || target.native_session_id.len() > 4096
            || native_turn_id.trim().is_empty()
            || native_turn_id.len() > 4096
        {
            return InterruptOutcome::DefinitelyNotSent {
                reason: "Codex interrupt thread ID and turn ID must be non-empty and bounded"
                    .into(),
            };
        }

        let deadline = Instant::now()
            .checked_add(self.timeout)
            .unwrap_or_else(Instant::now);
        let Ok(mut state) = self.state.try_lock() else {
            return InterruptOutcome::DefinitelyNotSent {
                reason: "Codex control connection is busy or unavailable".into(),
            };
        };
        let before = match read_turn_status(
            &mut state.connection,
            &target.native_session_id,
            native_turn_id,
            deadline,
        ) {
            Ok(Some(status)) if status == "inProgress" => status,
            Ok(Some(status)) => {
                return InterruptOutcome::DefinitelyNotSent {
                    reason: format!("Codex turn {native_turn_id} is not active (status {status})"),
                };
            }
            Ok(None) => {
                return InterruptOutcome::DefinitelyNotSent {
                    reason: format!("Codex turn {native_turn_id} was not found in thread history"),
                };
            }
            Err(error) => {
                return InterruptOutcome::DefinitelyNotSent {
                    reason: format!("could not verify exact Codex turn before interrupt: {error}"),
                };
            }
        };
        debug_assert_eq!(before, "inProgress");

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return InterruptOutcome::DefinitelyNotSent {
                reason: "interrupt deadline elapsed before send".into(),
            };
        }
        // Reserve part of the single deadline for an exact readback if the
        // acknowledgement is lost. This never repeats the interrupt.
        let send_timeout = remaining / 2;
        match state.connection.request(
            "turn/interrupt",
            json!({"threadId": target.native_session_id, "turnId": native_turn_id}),
            send_timeout,
        ) {
            Ok(_) => InterruptOutcome::Interrupted,
            Err(error) if definitely_not_sent(&error) => InterruptOutcome::DefinitelyNotSent {
                reason: error.to_string(),
            },
            Err(error) => {
                // The request may have reached Codex. Perform only read-only
                // lookup of the same turn; never repeat turn/interrupt.
                match read_turn_status(
                    &mut state.connection,
                    &target.native_session_id,
                    native_turn_id,
                    deadline,
                ) {
                    Ok(Some(status)) if status == "interrupted" => InterruptOutcome::Interrupted,
                    Ok(status) => InterruptOutcome::OutcomeUnknown {
                        reason: format!(
                            "interrupt result is unknown after {error}; exact turn readback status: {}",
                            status.as_deref().unwrap_or("not found")
                        ),
                    },
                    Err(read_error) => InterruptOutcome::OutcomeUnknown {
                        reason: format!(
                            "interrupt result is unknown after {error}; readback failed: {read_error}"
                        ),
                    },
                }
            }
        }
    }
}

fn definitely_not_sent(error: &RpcError) -> bool {
    matches!(
        error,
        RpcError::NotRunning
            | RpcError::RequestIdExhausted
            | RpcError::Process(_)
            | RpcError::Encode(_)
            | RpcError::Remote {
                code: Some(-32600 | -32601),
                ..
            }
    )
}

#[derive(Default)]
struct StatusPaginationState {
    pages_read: usize,
    cursor: Option<String>,
    seen: HashSet<String>,
}

enum StatusPaginationObservation {
    BeforeRequest(Option<Duration>),
    Page(Value),
}

enum StatusPaginationDecision {
    ObserveBudget,
    Request { params: Value, timeout: Duration },
    NextCursor(String),
    Complete(Result<Option<String>, RpcError>),
}

/// Decide one pagination step from data. No clock or RPC callback runs here.
fn decide_status_pagination(
    thread_id: &str,
    turn_id: &str,
    state: &StatusPaginationState,
    observed: StatusPaginationObservation,
) -> StatusPaginationDecision {
    let malformed = |reason: &str| {
        StatusPaginationDecision::Complete(Err(RpcError::MalformedResponse {
            request_id: 0,
            reason: reason.into(),
        }))
    };
    match observed {
        StatusPaginationObservation::BeforeRequest(remaining) => {
            // The old for-loop checks its page limit before observing time.
            if state.pages_read >= LOOKUP_MAX_PAGES {
                return malformed("thread/turns/list pagination limit reached");
            }
            match remaining {
                None => StatusPaginationDecision::ObserveBudget,
                Some(timeout) if timeout.is_zero() => {
                    StatusPaginationDecision::Complete(Err(RpcError::Timeout { request_id: 0 }))
                }
                Some(timeout) => StatusPaginationDecision::Request {
                    params: json!({
                        "threadId": thread_id,
                        "cursor": state.cursor,
                        "limit": LOOKUP_PAGE_LIMIT,
                        "sortDirection": "desc",
                        "itemsView": "notLoaded",
                    }),
                    timeout,
                },
            }
        }
        StatusPaginationObservation::Page(response) => {
            let Some(turns) = response.get("data").and_then(Value::as_array) else {
                return malformed("thread/turns/list response omitted data array");
            };
            for turn in turns {
                if turn.get("id").and_then(Value::as_str) == Some(turn_id) {
                    return StatusPaginationDecision::Complete(Ok(turn
                        .get("status")
                        .and_then(Value::as_str)
                        .map(str::to_owned)));
                }
            }
            match response.get("nextCursor").and_then(Value::as_str) {
                None => StatusPaginationDecision::Complete(Ok(None)),
                Some(next) if state.seen.contains(next) => {
                    malformed("thread/turns/list repeated pagination cursor")
                }
                Some(next) => StatusPaginationDecision::NextCursor(next.to_owned()),
            }
        }
    }
}

fn read_turn_status(
    connection: &mut CodexConnection,
    thread_id: &str,
    turn_id: &str,
    deadline: Instant,
) -> Result<Option<String>, RpcError> {
    read_turn_status_with(
        thread_id,
        turn_id,
        deadline,
        |deadline| deadline.saturating_duration_since(Instant::now()),
        |params, timeout| connection.request("thread/turns/list", params, timeout),
    )
}

// The wrapper keeps one deadline; this shell only observes and applies steps.
fn read_turn_status_with<D: Copy>(
    thread_id: &str,
    turn_id: &str,
    deadline: D,
    mut remaining: impl FnMut(D) -> Duration,
    mut request: impl FnMut(Value, Duration) -> Result<Value, RpcError>,
) -> Result<Option<String>, RpcError> {
    let mut state = StatusPaginationState::default();
    let mut observed = StatusPaginationObservation::BeforeRequest(None);
    loop {
        match decide_status_pagination(thread_id, turn_id, &state, observed) {
            StatusPaginationDecision::ObserveBudget => {
                observed = StatusPaginationObservation::BeforeRequest(Some(remaining(deadline)));
            }
            StatusPaginationDecision::Request { params, timeout } => {
                observed = StatusPaginationObservation::Page(request(params, timeout)?);
            }
            StatusPaginationDecision::NextCursor(cursor) => {
                state.pages_read += 1;
                state.seen.insert(cursor.clone());
                state.cursor = Some(cursor);
                observed = StatusPaginationObservation::BeforeRequest(None);
            }
            StatusPaginationDecision::Complete(result) => return result,
        }
    }
}

impl CodexControl {
    pub fn submit_bounded(
        &self,
        plan: DispatchPlan,
        message: &str,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        self.submit_bounded_input(plan, json!([{"type": "text", "text": message}]), key)
    }

    /// Submit validated native input parts without changing the durable
    /// admission and no-replay rules of the text-only path.
    pub fn submit_bounded_input(
        &self,
        plan: DispatchPlan,
        input: Value,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        self.submit_input(plan, input, key, None)
    }

    /// The scoped owner has already authorized this registered session.
    pub fn submit_with_settings(
        &self,
        plan: DispatchPlan,
        input: Value,
        key: &RequestKey,
        settings: Option<&crate::domain::turn_settings::TurnSettings>,
    ) -> Result<Admission, SubmitError> {
        if plan.mode == SendMode::Start && plan.expected_turn.is_none() {
            self.reattach_idle_thread(&plan.target)?;
        }
        self.submit_input(plan, input, key, settings)
    }

    fn submit_input(
        &self,
        plan: DispatchPlan,
        input: Value,
        key: &RequestKey,
        settings: Option<&crate::domain::turn_settings::TurnSettings>,
    ) -> Result<Admission, SubmitError> {
        if plan.target.instance != self.instance || plan.target.native_session_id.is_empty() {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "Codex dispatch target does not belong to this configured instance".into(),
            });
        }
        if key.0.is_empty() || key.0.len() > 4096 {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "Codex request key is empty or too long".into(),
            });
        }
        if !input.is_array() || input.as_array().is_some_and(Vec::is_empty) {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "Codex input must be a non-empty array".into(),
            });
        }
        let method_and_params = match plan.mode {
            SendMode::Start if plan.expected_turn.is_none() => (
                "turn/start",
                json!({
                    "threadId": plan.target.native_session_id,
                    "input": input,
                    "clientUserMessageId": key.0,
                }),
            ),
            SendMode::Start => {
                return Err(SubmitError::DefinitelyNotSent {
                    reason: "Codex turn/start does not accept an expected-turn precondition".into(),
                });
            }
            SendMode::Current => {
                let Some(expected_turn) = plan.expected_turn.as_deref().filter(|id| !id.is_empty())
                else {
                    return Err(SubmitError::DefinitelyNotSent {
                        reason: "Codex turn/steer requires the exact expected turn ID".into(),
                    });
                };
                (
                    "turn/steer",
                    json!({
                        "threadId": plan.target.native_session_id,
                        "expectedTurnId": expected_turn,
                        "input": input,
                        "clientUserMessageId": key.0,
                    }),
                )
            }
            SendMode::Queue => {
                return Err(SubmitError::DefinitelyNotSent {
                    reason:
                        "Codex app-server has no native queued-turn operation; no submit was sent"
                            .into(),
                });
            }
        };

        let (method, mut params) = method_and_params;
        if method == "turn/start"
            && let Some(settings) = settings
        {
            if let Some(model) = &settings.model {
                params["model"] = json!(model);
            }
            if let Some(effort) = &settings.reasoning_effort {
                params["effort"] = json!(effort);
            }
            if let Some(tier) = &settings.service_tier {
                params["serviceTier"] = json!(if tier == "normal" {
                    "default"
                } else {
                    tier.as_str()
                });
            }
            if let Some(schema) = &settings.output_schema {
                params["outputSchema"] = schema.clone();
            }
        }
        let result = {
            let mut state = self.state.try_lock().map_err(|_| SubmitError::DefinitelyNotSent {
                reason: "Codex control connection is busy or unavailable".into(),
            })?;
            if method == "turn/start" && !state.owned_threads.contains(&plan.target.native_session_id) {
                return Err(SubmitError::DefinitelyNotSent {
                    reason: "Codex turn/start is allowed only on a thread created by this control instance".into(),
                });
            }
            state.initial_settings.remove(&plan.target.native_session_id);
            state.connection.request(method, params, self.timeout)
        }
        .map_err(map_rpc_error)?;

        let native_id = match method {
            "turn/start" => result
                .get("turn")
                .and_then(|turn| turn.get("id"))
                .and_then(Value::as_str),
            "turn/steer" => result.get("turnId").and_then(Value::as_str),
            _ => None,
        }
        .filter(|id| !id.is_empty());
        let Some(native_id) = native_id else {
            return Err(SubmitError::OutcomeUnknown {
                receipt: None,
                reason: format!("Codex {method} response omitted its native turn ID"),
            });
        };
        if method == "turn/steer" && plan.expected_turn.as_deref() != Some(native_id) {
            return Err(SubmitError::OutcomeUnknown {
                receipt: None,
                reason: "Codex turn/steer response did not match expectedTurnId".into(),
            });
        }
        Ok(Admission {
            receipt: NativeReceipt {
                target: plan.target,
                native_id: native_id.to_owned(),
            },
        })
    }
}

impl NativeSessionControl for CodexControl {
    async fn submit(
        &self,
        plan: DispatchPlan,
        message: &str,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        self.submit_bounded(plan, message, key)
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl crate::application::scoped_stop::BoundedNativeHandoff for CodexControl {
    fn submit_bounded(
        &self,
        plan: DispatchPlan,
        message: &str,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        CodexControl::submit_bounded(self, plan, message, key)
    }
}

fn map_rpc_error(error: RpcError) -> SubmitError {
    match error {
        RpcError::NotRunning
        | RpcError::RequestIdExhausted
        | RpcError::Process(_)
        | RpcError::Encode(_) => SubmitError::DefinitelyNotSent {
            reason: error.to_string(),
        },
        // The legacy native adapter treats Codex's invalid-state/parameter
        // response as a server-side pre-admission rejection. Other remote
        // errors remain UNKNOWN because their side-effect semantics are not
        // proven by a transport error alone.
        RpcError::Remote {
            code: Some(-32600), ..
        } => SubmitError::DefinitelyNotSent {
            reason: error.to_string(),
        },
        _ => SubmitError::OutcomeUnknown {
            receipt: None,
            reason: error.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::address::{NodeRef, SessionAddress};

    #[test]
    fn status_pagination_decision_table() {
        use StatusPaginationObservation::{BeforeRequest, Page};
        let state = |pages_read, cursor: Option<&str>, seen: &[&str]| StatusPaginationState {
            pages_read,
            cursor: cursor.map(str::to_owned),
            seen: seen.iter().map(|value| (*value).to_owned()).collect(),
        };
        let request = |cursor: Value, timeout_ms| {
            json!({
                "request": {"threadId": "thread-exact", "cursor": cursor,
                    "limit": LOOKUP_PAGE_LIMIT, "sortDirection": "desc", "itemsView": "notLoaded"},
                "timeout_ms": timeout_ms,
            })
        };
        let missing_data = json!({"malformed": "thread/turns/list response omitted data array"});
        let page_limit = json!({"malformed": "thread/turns/list pagination limit reached"});
        let cases = [
            (
                "budget is observed only when another page is allowed",
                state(0, None, &[]),
                BeforeRequest(None),
                json!("observe_budget"),
            ),
            (
                "zero budget never requests a page",
                state(0, None, &[]),
                BeforeRequest(Some(Duration::ZERO)),
                json!({"timeout": 0}),
            ),
            (
                "first request preserves protocol fields",
                state(0, None, &[]),
                BeforeRequest(Some(Duration::from_millis(15))),
                request(Value::Null, 15),
            ),
            (
                "continuation request uses exact cursor",
                state(1, Some("page-2"), &["page-2"]),
                BeforeRequest(Some(Duration::from_millis(10))),
                request(json!("page-2"), 10),
            ),
            (
                "page limit needs no clock observation",
                state(LOOKUP_MAX_PAGES, Some("last"), &["last"]),
                BeforeRequest(None),
                page_limit.clone(),
            ),
            (
                "page limit precedes exhausted budget",
                state(LOOKUP_MAX_PAGES, None, &[]),
                BeforeRequest(Some(Duration::ZERO)),
                page_limit,
            ),
            (
                "missing data remains malformed",
                state(0, None, &[]),
                Page(json!({})),
                missing_data.clone(),
            ),
            (
                "nonarray data remains malformed",
                state(0, None, &[]),
                Page(json!({"data": {}})),
                missing_data,
            ),
            (
                "exact turn beats repeated cursor",
                state(1, Some("again"), &["again"]),
                Page(
                    json!({"data": [{"id":"other","status":"completed"},{"id":"turn-exact","status":"inProgress"}], "nextCursor":"again"}),
                ),
                json!({"complete": "inProgress"}),
            ),
            (
                "first matching turn without status ends lookup",
                state(0, None, &[]),
                Page(
                    json!({"data": [{"id":"turn-exact"},{"id":"turn-exact","status":"inProgress"}], "nextCursor":"next"}),
                ),
                json!({"complete": null}),
            ),
            (
                "nonstring status remains absent",
                state(0, None, &[]),
                Page(json!({"data": [{"id":"turn-exact","status":3}]})),
                json!({"complete": null}),
            ),
            (
                "empty string status stays present",
                state(0, None, &[]),
                Page(json!({"data": [{"id":"turn-exact","status":""}]})),
                json!({"complete": ""}),
            ),
            (
                "missing next cursor ends lookup",
                state(0, None, &[]),
                Page(json!({"data": [{"id":"other","status":"inProgress"}]})),
                json!({"complete": null}),
            ),
            (
                "nonstring next cursor ends lookup",
                state(0, None, &[]),
                Page(json!({"data": [], "nextCursor":3})),
                json!({"complete": null}),
            ),
            (
                "empty cursor remains a valid next cursor",
                state(0, None, &[]),
                Page(json!({"data": [], "nextCursor":""})),
                json!({"next_cursor": ""}),
            ),
            (
                "new cursor advances",
                state(1, Some("page-2"), &["page-2"]),
                Page(json!({"data": [], "nextCursor":"page-3"})),
                json!({"next_cursor": "page-3"}),
            ),
            (
                "repeated cursor is malformed",
                state(1, Some("again"), &["again"]),
                Page(json!({"data": [], "nextCursor":"again"})),
                json!({"malformed": "thread/turns/list repeated pagination cursor"}),
            ),
            (
                "last allowed page is still searched",
                state(LOOKUP_MAX_PAGES - 1, Some("last"), &["last"]),
                Page(
                    json!({"data": [{"id":"turn-exact","status":"completed"}], "nextCursor":"last"}),
                ),
                json!({"complete": "completed"}),
            ),
            (
                "last page continuation reaches the limit on the next step",
                state(LOOKUP_MAX_PAGES - 1, Some("last"), &["last"]),
                Page(json!({"data": [], "nextCursor":"beyond"})),
                json!({"next_cursor": "beyond"}),
            ),
        ];
        for (name, state, observed, expected) in cases {
            let actual =
                match decide_status_pagination("thread-exact", "turn-exact", &state, observed) {
                    StatusPaginationDecision::ObserveBudget => json!("observe_budget"),
                    StatusPaginationDecision::Request { params, timeout } => {
                        json!({"request": params, "timeout_ms": timeout.as_millis()})
                    }
                    StatusPaginationDecision::NextCursor(cursor) => json!({"next_cursor": cursor}),
                    StatusPaginationDecision::Complete(Ok(status)) => json!({"complete": status}),
                    StatusPaginationDecision::Complete(Err(RpcError::Timeout { request_id })) => {
                        json!({"timeout": request_id})
                    }
                    StatusPaginationDecision::Complete(Err(RpcError::MalformedResponse {
                        request_id,
                        reason,
                    })) => {
                        assert_eq!(request_id, 0, "{name}");
                        json!({"malformed": reason})
                    }
                    StatusPaginationDecision::Complete(Err(error)) => panic!("{name}: {error:?}"),
                };
            assert_eq!(actual, expected, "{name}");
        }
    }

    #[test]
    fn rpc_submit_error_decision_table() {
        use std::io;
        let cases = [
            ("not running", RpcError::NotRunning, true),
            ("ID exhausted", RpcError::RequestIdExhausted, true),
            (
                "process observation",
                RpcError::Process(io::Error::other("cannot inspect")),
                true,
            ),
            (
                "encode before send",
                RpcError::Encode(serde_json::from_str::<Value>("{").unwrap_err()),
                true,
            ),
            (
                "confirmed pre-admission rejection",
                RpcError::Remote {
                    request_id: 7,
                    code: Some(-32600),
                    message: "rejected".into(),
                },
                true,
            ),
            (
                "other remote rejection",
                RpcError::Remote {
                    request_id: 7,
                    code: Some(-32601),
                    message: "unknown method".into(),
                },
                false,
            ),
            (
                "remote code absent",
                RpcError::Remote {
                    request_id: 7,
                    code: None,
                    message: "unknown".into(),
                },
                false,
            ),
            (
                "partial write",
                RpcError::Write {
                    request_id: 7,
                    source: io::Error::other("partial"),
                },
                false,
            ),
            (
                "notification write",
                RpcError::NotificationWrite {
                    method: "event".into(),
                    source: io::Error::other("partial"),
                },
                false,
            ),
            (
                "read after send",
                RpcError::Read {
                    request_id: 7,
                    source: io::Error::other("read failed"),
                },
                false,
            ),
            (
                "disconnected after send",
                RpcError::Disconnected { request_id: 7 },
                false,
            ),
            (
                "timeout after send",
                RpcError::Timeout { request_id: 7 },
                false,
            ),
            (
                "malformed response",
                RpcError::MalformedResponse {
                    request_id: 7,
                    reason: "missing result".into(),
                },
                false,
            ),
        ];
        for (name, error, expected_not_sent) in cases {
            let expected_reason = error.to_string();
            match map_rpc_error(error) {
                SubmitError::DefinitelyNotSent { reason } => {
                    assert!(expected_not_sent, "{name}");
                    assert_eq!(reason, expected_reason, "{name}");
                }
                SubmitError::OutcomeUnknown { receipt, reason } => {
                    assert!(!expected_not_sent, "{name}");
                    assert!(receipt.is_none(), "{name}");
                    assert_eq!(reason, expected_reason, "{name}");
                }
                other => panic!("unexpected RPC error mapping for {name}: {other:?}"),
            }
        }
    }

    #[test]
    fn status_pages_share_one_deadline_decision_table() {
        let deadline = Duration::from_millis(150);
        let mut observed_now = [0, 70, 140, 150].into_iter();
        let mut deadlines = Vec::new();
        let mut budgets = Vec::new();
        let mut cursors = Vec::new();
        let result = read_turn_status_with(
            "thread-exact",
            "turn-exact",
            deadline,
            |observed_deadline| {
                deadlines.push(observed_deadline.as_millis());
                observed_deadline
                    .saturating_sub(Duration::from_millis(observed_now.next().unwrap()))
            },
            |params, budget| {
                assert_eq!(params["threadId"], "thread-exact");
                assert_eq!(params["limit"], LOOKUP_PAGE_LIMIT);
                assert_eq!(params["sortDirection"], "desc");
                assert_eq!(params["itemsView"], "notLoaded");
                budgets.push(budget.as_millis());
                cursors.push(params["cursor"].clone());
                Ok(json!({"data": [], "nextCursor": format!("page-{}", budgets.len() + 1)}))
            },
        );
        assert!(matches!(result, Err(RpcError::Timeout { request_id: 0 })));
        assert_eq!(deadlines, [150; 4]);
        assert_eq!(budgets, [150, 80, 10]);
        assert_eq!(cursors, [Value::Null, json!("page-2"), json!("page-3")]);
        assert!(observed_now.next().is_none());
    }

    static FIXTURE_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn interrupt_does_not_send_after_status_page_timeout() {
        let _fixture = fixture_lock();
        let barrier = super::super::connection::test_fixture::RpcBarrier::new();
        let script = format!(
            "{}{}",
            barrier.python_prelude(),
            r#"import json, os, sys
count=0
for line in sys.stdin:
 r=json.loads(line)
 if 'id' not in r: continue
 m=r['method']
 with open(os.path.join(os.environ['CODEX_HOME'],'requests'),'a') as f: f.write(json.dumps(r)+'\n')
 if m == 'initialize': result={'codexHome':os.path.realpath(os.environ['CODEX_HOME'])}
 elif m == 'thread/turns/list':
  count+=1
  if count == 3:
   barrier.sendall((json.dumps(r)+'\n').encode())
   assert barrier.recv(1)==b'R'
   sys.exit(0)
  result={'data':[], 'nextCursor':'page-'+str(count+1)}
 else: result={}
 print(json.dumps({'id':r['id'],'result':result}),flush=True)
"#
        );
        let fixture = fake_control(&script, Duration::from_millis(150));
        let control = &fixture.control;
        let mut peer = barrier.accept();
        let started = Instant::now();
        let result =
            control.interrupt_exact(&interrupt_target(control, "thread-exact"), "turn-exact");
        let elapsed = started.elapsed();
        // Release the peer before assertions, even when the outcome is wrong.
        let observed = peer.request();
        let released = peer.release();
        let observed = observed.unwrap();
        released.unwrap();
        assert_eq!(observed["method"], "thread/turns/list");
        assert_eq!(observed["params"]["cursor"], "page-3");
        assert!(
            matches!(result, InterruptOutcome::DefinitelyNotSent { .. }),
            "{result:?}"
        );
        assert!(elapsed < Duration::from_millis(500), "{elapsed:?}");
        let requests: Vec<Value> = fs::read_to_string(fixture.root.path().join("home/requests"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(
            requests
                .iter()
                .map(|r| r["method"].as_str().unwrap())
                .collect::<Vec<_>>(),
            [
                "initialize",
                "thread/turns/list",
                "thread/turns/list",
                "thread/turns/list"
            ]
        );
        assert_eq!(
            requests[1..]
                .iter()
                .map(|r| r["params"]["cursor"].clone())
                .collect::<Vec<_>>(),
            [Value::Null, json!("page-2"), json!("page-3")]
        );
    }

    #[test]
    fn busy_control_does_not_wait_unbounded_for_interrupt() {
        let _fixture = fixture_lock();
        let fixture = std::sync::Arc::new(fake_control(
            &fixture_server(
                "with open(os.path.join(os.environ['CODEX_HOME'],'methods'),'a') as f: f.write(m+'\\n')",
            ),
            Duration::from_millis(100),
        ));
        let target = SessionAddress {
            instance: fixture.control.instance.clone(),
            native_session_id: "thread-exact".into(),
        };
        let guard = fixture.control.state.lock().unwrap();
        let child = fixture.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            tx.send(child.control.interrupt_exact(&target, "turn-exact"))
                .unwrap();
        });
        let result = rx.recv_timeout(Duration::from_millis(500));
        drop(guard);
        worker.join().unwrap();
        assert!(
            matches!(result, Ok(InterruptOutcome::DefinitelyNotSent { .. })),
            "busy interrupt must not wait or send: {result:?}"
        );
        let methods = fs::read_to_string(fixture.root.path().join("home/methods")).unwrap();
        assert_eq!(methods.lines().collect::<Vec<_>>(), ["initialize"]);
    }

    #[test]
    fn busy_control_does_not_wait_unbounded_for_create() {
        let _fixture = fixture_lock();
        let fixture = std::sync::Arc::new(fake_control(
            &fixture_server(
                "with open(os.path.join(os.environ['CODEX_HOME'],'methods'),'a') as f: f.write(m+'\\n')",
            ),
            Duration::from_millis(100),
        ));
        let guard = fixture.control.state.lock().unwrap();
        let child = fixture.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            tx.send(child.control.start_thread("/tmp")).unwrap();
        });
        let result = rx.recv_timeout(Duration::from_millis(500));
        drop(guard);
        worker.join().unwrap();
        assert!(
            matches!(result, Ok(Err(SubmitError::DefinitelyNotSent { .. }))),
            "busy connection must reject without waiting or sending: {result:?}"
        );
        let methods = fs::read_to_string(fixture.root.path().join("home/methods")).unwrap();
        assert_eq!(methods.lines().collect::<Vec<_>>(), ["initialize"]);
    }

    fn fixture_lock() -> std::sync::MutexGuard<'static, ()> {
        FIXTURE_LOCK.lock().unwrap()
    }

    #[test]
    fn rename_thread_sets_name_and_reads_it_back() {
        let _fixture = fixture_lock();
        let server = "import json, os, sys\nname='Before'\nfor line in sys.stdin:\n r=json.loads(line)\n if 'id' not in r: continue\n m=r['method']; p=r['params']\n if m == 'initialize': result={'codexHome':os.path.realpath(os.environ['CODEX_HOME'])}\n elif m == 'thread/read': result={'thread':{'id':p['threadId'],'name':name}}\n elif m == 'thread/name/set': name=p['name']; result={}\n else: result={}\n print(json.dumps({'id':r['id'],'result':result}), flush=True)\n";
        let fixture = fake_control(server, Duration::from_secs(2));
        let control = &fixture.control;
        let result = control.rename_thread("thread-1", "After").unwrap();
        assert_eq!(result["previousTitle"], "Before");
        assert_eq!(result["title"], "After");
    }

    struct ControlFixture {
        // Drop the controller (and reap its child) before removing the directory.
        control: CodexControl,
        root: tempfile::TempDir,
    }

    fn fake_control(server_body: &str, timeout: Duration) -> ControlFixture {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        fs::create_dir_all(&home).unwrap();
        // The script is closed before launch and read by a stable executable.
        fs::write(root.path().join("app-server"), server_body).unwrap();
        let instance = InstanceRef {
            node: NodeRef("test-node".into()),
            instance_id: "test-instance".into(),
        };
        let mut control = CodexControl::open(
            CodexInstance {
                instance_id: instance.instance_id.clone(),
                executable: PathBuf::from("/usr/bin/python3"),
                code_home: home,
                cwd: root.path().to_path_buf(),
                socket_path: None,
            },
            instance,
            Duration::from_secs(2),
        )
        .unwrap();
        // Initialization is setup, not part of the operation's bounded budget.
        control.timeout = timeout;
        ControlFixture { control, root }
    }

    fn fixture_server(extra: &str) -> String {
        format!(
            "import json, os, sys\nfor line in sys.stdin:\n r=json.loads(line)\n if 'id' not in r: continue\n m=r['method']; p=r['params']\n if m == 'turn/start': result={{'turn':{{'id':'turn-1'}}}}\n elif m == 'turn/steer': result={{'turnId':p['expectedTurnId']}}\n elif m == 'thread/start': result={{'thread':{{'id':'thread-1'}}}}\n elif m == 'thread/items/list': result={{'data':[{{'turnId':'turn-1','item':{{'type':'userMessage','clientId':'request-1'}}}}], 'nextCursor':None}}\n elif m == 'initialize': result={{'codexHome':os.path.realpath(os.environ['CODEX_HOME'])}}\n else: result={{}}\n {extra}\n print(json.dumps({{'id':r['id'],'result':result}}), flush=True)\n"
        )
    }

    fn interrupt_server(readback: &str) -> String {
        format!(
            "import json, os, sys\nstatus='inProgress'\ninterrupts=0\nfor line in sys.stdin:\n r=json.loads(line)\n if 'id' not in r: continue\n m=r['method']; p=r['params']\n if m == 'initialize': result={{'codexHome':os.path.realpath(os.environ['CODEX_HOME'])}}\n elif m == 'thread/turns/list': result={{'data':[{{'id':'turn-exact','status':status}}], 'nextCursor':None}}\n elif m == 'turn/interrupt':\n  interrupts += 1\n  assert interrupts == 1\n  assert p == {{'threadId':'thread-exact','turnId':'turn-exact'}}\n  status='{}'\n  continue\n else: result={{}}\n print(json.dumps({{'id':r['id'],'result':result}}), flush=True)\n",
            readback
        )
    }

    #[test]
    fn delivery_snapshot_reads_exact_turns_on_the_control_connection() {
        let _fixture = fixture_lock();
        let script = fixture_server(
            "if m == 'thread/read': assert p['threadId']=='thread-1'; result={'thread':{'id':'thread-1','status':{'type':'active'},'turns':[{'id':'turn-1','status':'inProgress'}] if p['includeTurns'] else []}}",
        );
        let fixture = fake_control(&script, Duration::from_secs(2));
        let control = &fixture.control;
        let target = control.start_thread("/tmp").unwrap();
        assert_eq!(
            control.read_delivery_snapshot(&target).unwrap()["turns"][0]["id"],
            "turn-1"
        );
    }

    #[tokio::test]
    async fn starts_only_a_controller_created_thread_and_correlates_read_only_receipt() {
        let _fixture = fixture_lock();
        let transient_error = "if m == 'thread/items/list' and not globals().get('_transient_error_sent'): _transient_error_sent=True; print(json.dumps({'id':r['id'],'error':{'code':-32601,'message':'thread/items/list is not supported yet'}}), flush=True); continue";
        let fixture = fake_control(&fixture_server(transient_error), Duration::from_secs(2));
        let control = &fixture.control;
        let target = control.start_thread("/tmp").unwrap();
        assert_eq!(target.native_session_id, "thread-1");
        drop(_fixture);

        let admission = control
            .submit(
                DispatchPlan {
                    target: target.clone(),
                    mode: SendMode::Start,
                    expected_turn: None,
                },
                "hello",
                &RequestKey("request-1".into()),
            )
            .await
            .unwrap();
        assert_eq!(admission.receipt.native_id, "turn-1");
        assert_eq!(
            control
                .lookup_request(&target, &RequestKey("request-1".into()))
                .unwrap(),
            RequestReceiptLookup::Found(NativeReceipt {
                target,
                native_id: "turn-1".into(),
            })
        );
    }

    #[test]
    fn write_fence_needs_a_terminal_turn_for_the_exact_request() {
        let _fixture = fixture_lock();
        let script = "if m == 'thread/turns/list':\n  n=globals().get('checked',0); globals()['checked']=n+1\n  result={'data':[{'id':'other','status':'completed'},{'id':'turn-1','status':'inProgress' if n==0 else 'interrupted'}], 'nextCursor':None}";
        let fixture = fake_control(&fixture_server(script), Duration::from_secs(2));
        let control = &fixture.control;
        let target = control.start_thread("/tmp").unwrap();
        assert!(!control.request_finished(&target, &RequestKey("different-request".into())));
        assert!(!control.request_finished(&target, &RequestKey("request-1".into())));
        assert!(control.request_finished(&target, &RequestKey("request-1".into())));
    }

    #[test]
    fn idle_wake_reattaches_a_persisted_thread_after_owner_restart() {
        let _fixture = fixture_lock();
        let server = r#"thread={'id':'thread-existing','status':{'type':'idle'},'cwd':'/tmp','modelProvider':'openai','turns':[{'id':'prior','status':'completed'}]}
 if m == 'thread/read': result={'thread':thread}
 if m == 'thread/resume': result={'thread':thread,'modelProvider':'openai'}; globals()['resumed']=True
 if m == 'turn/start': assert globals().get('resumed') and p['clientUserMessageId']=='wake-key'"#;
        let fixture = fake_control(&fixture_server(server), Duration::from_secs(2));
        let control = &fixture.control;
        let target = SessionAddress {
            instance: control.instance().clone(),
            native_session_id: "thread-existing".into(),
        };
        let result = control.submit_with_settings(
            DispatchPlan {
                target,
                mode: SendMode::Start,
                expected_turn: None,
            },
            json!([{"type":"text","text":"wake"}]),
            &RequestKey("wake-key".into()),
            None,
        );
        assert_eq!(result.unwrap().receipt.native_id, "turn-1");
    }

    #[tokio::test]
    async fn queue_is_rejected_before_native_submission() {
        let _fixture = fixture_lock();
        let fixture = fake_control(&fixture_server(""), Duration::from_secs(2));
        let control = &fixture.control;
        drop(_fixture);
        let error = control
            .submit(
                DispatchPlan {
                    target: SessionAddress {
                        instance: control.instance().clone(),
                        native_session_id: "thread-existing".into(),
                    },
                    mode: SendMode::Queue,
                    expected_turn: None,
                },
                "hello",
                &RequestKey("request-2".into()),
            )
            .await
            .unwrap_err();
        assert!(matches!(error, SubmitError::DefinitelyNotSent { .. }));
    }

    #[test]
    fn idle_wait_reads_turns_separately_from_thread_metadata() {
        let _fixture = fixture_lock();
        let body = "import json, os, sys\nfor line in sys.stdin:\n r=json.loads(line)\n if 'id' not in r: continue\n m=r['method']; p=r['params']\n if m == 'initialize': result={'codexHome':os.path.realpath(os.environ['CODEX_HOME'])}\n elif m == 'thread/read':\n  assert p['includeTurns'] is False\n  result={'thread':{'id':p['threadId'],'status':{'type':'active'}}}\n elif m == 'thread/turns/list': result={'data':[], 'nextCursor':None}\n else: result={}\n print(json.dumps({'id':r['id'],'result':result}), flush=True)";
        let fixture = fake_control(body, Duration::from_secs(2));
        let control = &fixture.control;
        let target = SessionAddress {
            instance: control.instance().clone(),
            native_session_id: "thread-empty".into(),
        };
        control.wait_for_idle(&target).unwrap();
    }

    #[tokio::test]
    async fn disconnect_after_send_is_unknown_and_submission_is_not_retried() {
        let _fixture = fixture_lock();
        let barrier = super::super::connection::test_fixture::RpcBarrier::new();
        let body = format!(
            "{}{}",
            barrier.python_prelude(),
            fixture_server(
                "with open(os.path.join(os.environ['CODEX_HOME'],'methods'),'a') as f: f.write(m+'\\n')\n if m == 'turn/start': barrier.sendall((json.dumps(r)+'\\n').encode()); assert barrier.recv(1)==b'R'; sys.exit(0)"
            )
        );
        let fixture = fake_control(&body, Duration::from_secs(2));
        let control = &fixture.control;
        let target = control.start_thread("/tmp").unwrap();
        let worker = barrier.accept().release_in_background();
        drop(_fixture);
        let result = control
            .submit(
                DispatchPlan {
                    target,
                    mode: SendMode::Start,
                    expected_turn: None,
                },
                "hello",
                &RequestKey("request-3".into()),
            )
            .await;
        let observed = worker.finish();
        assert_eq!(observed["method"], "turn/start");
        assert_eq!(observed["id"], 3);
        assert!(matches!(
            result,
            Err(SubmitError::OutcomeUnknown { reason, .. }) if reason.contains("disconnected after request 3")
        ));
        let methods = fs::read_to_string(fixture.root.path().join("home/methods")).unwrap();
        assert_eq!(
            methods.lines().collect::<Vec<_>>(),
            ["initialize", "thread/start", "turn/start"]
        );
    }

    fn interrupt_target(control: &CodexControl, thread: &str) -> SessionAddress {
        SessionAddress {
            instance: control.instance().clone(),
            native_session_id: thread.into(),
        }
    }

    #[test]
    fn interrupts_only_the_exact_active_turn() {
        let _fixture = fixture_lock();
        let fixture = fake_control(&interrupt_server("interrupted"), Duration::from_secs(2));
        let control = &fixture.control;
        assert_eq!(
            control.interrupt_exact(&interrupt_target(control, "thread-exact"), "turn-exact"),
            InterruptOutcome::Interrupted
        );
    }

    #[test]
    fn wrong_instance_and_stale_turn_are_refused_before_interrupt() {
        let _fixture = fixture_lock();
        let fixture = fake_control(&interrupt_server("completed"), Duration::from_secs(2));
        let control = &fixture.control;
        let mut wrong_instance = interrupt_target(control, "thread-exact");
        wrong_instance.instance.instance_id = "other-profile".into();
        assert!(matches!(
            control.interrupt_exact(&wrong_instance, "turn-exact"),
            InterruptOutcome::DefinitelyNotSent { .. }
        ));
        assert!(matches!(
            control.interrupt_exact(&interrupt_target(control, "thread-exact"), "stale-turn"),
            InterruptOutcome::DefinitelyNotSent { .. }
        ));
    }

    #[test]
    fn timeout_reads_back_exact_turn_without_repeating_interrupt() {
        let _fixture = fixture_lock();
        let fixture = fake_control(&interrupt_server("interrupted"), Duration::from_millis(100));
        let control = &fixture.control;
        assert_eq!(
            control.interrupt_exact(&interrupt_target(control, "thread-exact"), "turn-exact"),
            InterruptOutcome::Interrupted
        );
    }

    #[test]
    fn timeout_with_still_running_exact_turn_remains_unknown() {
        let _fixture = fixture_lock();
        let fixture = fake_control(&interrupt_server("inProgress"), Duration::from_millis(100));
        let control = &fixture.control;
        assert!(matches!(
            control.interrupt_exact(&interrupt_target(control, "thread-exact"), "turn-exact"),
            InterruptOutcome::OutcomeUnknown { .. }
        ));
    }
}
