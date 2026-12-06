//! Native Codex turn submission and read-only recovery lookup.
//!
//! `clientUserMessageId` carries the caller's request key as correlation only;
//! Codex does not promise to deduplicate it. A missing lookup result is UNKNOWN,
//! never permission to submit the same request again.

use std::{
    collections::{HashMap, HashSet},
    env, fs,
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use crate::application::model_admission::{Admission as ModelAdmissionDecision, ModelAdmission};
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
#[path = "admission_red.rs"]
mod admission_red;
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

fn active_turns(
    connection: &mut CodexConnection,
    provider: &str,
    model: &str,
    timeout: Duration,
) -> Result<usize, String> {
    let mut cursor = Value::Null;
    let mut seen = HashSet::new();
    let mut active = 0;
    for _ in 0..128 {
        let page = connection
            .request(
                "thread/loaded/list",
                json!({"limit":100,"cursor":cursor}),
                timeout,
            )
            .map_err(|error| error.to_string())?;
        let rows = page["data"]
            .as_array()
            .ok_or_else(|| "thread/loaded/list omitted data".to_owned())?;
        let fallback = if rows.is_empty() {
            connection
                .request("thread/list", json!({"limit":100}), timeout)
                .map_err(|error| error.to_string())?["data"]
                .as_array()
                .cloned()
                .ok_or_else(|| "thread/list omitted data".to_owned())?
        } else {
            rows.clone()
        };
        for id in &fallback {
            let id = id
                .as_str()
                .or_else(|| id["id"].as_str())
                .filter(|value| !value.is_empty())
                .ok_or_else(|| "thread list returned an invalid thread id".to_owned())?;
            if !seen.insert(id.to_owned()) {
                return Err("thread/loaded/list repeated a thread id".into());
            }
            let reply = connection
                .request(
                    "thread/read",
                    json!({"threadId":id,"includeTurns":false}),
                    timeout,
                )
                .map_err(|error| error.to_string())?;
            let thread = reply
                .get("thread")
                .ok_or_else(|| "thread/read omitted thread".to_owned())?;
            if thread["modelProvider"] == provider
                && thread["model"] == model
                && thread_is_active(thread)
            {
                active += 1;
            }
        }
        match page.get("nextCursor") {
            None | Some(Value::Null) => return Ok(active),
            Some(Value::String(next)) if !next.is_empty() && seen.insert(next.clone()) => {
                cursor = Value::String(next.clone())
            }
            _ => return Err("thread/loaded/list returned an invalid cursor".into()),
        }
    }
    Err("thread/loaded/list pagination limit reached".into())
}

fn thread_is_active(thread: &Value) -> bool {
    matches!(
        thread["status"]["type"].as_str(),
        Some("inProgress" | "active" | "running" | "started")
    ) || thread["canAcceptDirectInput"] == false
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
    admission_connection: Mutex<Option<CodexConnection>>,
    model_admission: ModelAdmission,
    model_admission_error: Option<String>,
    admission_reservations: Mutex<HashMap<(String, String), usize>>,
    pub(super) queued_creates: Mutex<HashSet<String>>,
}

impl CodexControl {
    pub fn open(
        process: CodexInstance,
        instance: InstanceRef,
        timeout: Duration,
    ) -> Result<Self, CodexControlOpenError> {
        let admission_home = env::var_os("HERDER_SETTINGS_HOME")
            .or_else(|| env::var_os("HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/nonexistent"));
        Self::open_with_settings_home(process, instance, timeout, &admission_home)
    }

    fn open_with_settings_home(
        process: CodexInstance,
        instance: InstanceRef,
        timeout: Duration,
        admission_home: &std::path::Path,
    ) -> Result<Self, CodexControlOpenError> {
        if timeout.is_zero() {
            return Err(CodexControlOpenError::InvalidTimeout);
        }
        if process.instance_id != instance.instance_id {
            return Err(CodexControlOpenError::InstanceMismatch);
        }
        let connection = Self::connect(&process, timeout)?;
        let (model_admission, model_admission_error) =
            match ModelAdmission::from_home(admission_home) {
                Ok(admission) => (admission, None),
                Err(error) => (ModelAdmission::default(), Some(error)),
            };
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
            admission_connection: Mutex::new(None),
            model_admission,
            model_admission_error,
            admission_reservations: Mutex::default(),
            queued_creates: Mutex::default(),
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

    pub fn admit_create(
        &self,
        cwd: &str,
        model: Option<&str>,
        holder: &str,
    ) -> ModelAdmissionDecision {
        if let Err(error) = self.model_admission.refresh() {
            return ModelAdmissionDecision::Unavailable {
                reason: format!("admission_unavailable: {error}"),
            };
        }
        let Some(model) = model else {
            return ModelAdmissionDecision::Proceed;
        };
        if let Some(error) = &self.model_admission_error {
            return ModelAdmissionDecision::Unavailable {
                reason: format!("admission_unavailable: {error}"),
            };
        }
        if !self.model_admission.has_model_limit(model) {
            return ModelAdmissionDecision::Proceed;
        }
        let (provider, effective_model, active) = match self
            .read_admission_snapshot(None, cwd, Some(model))
        {
            Ok(snapshot) => snapshot,
            Err(error) if error.contains("model provider") => {
                return ModelAdmissionDecision::Proceed;
            }
            Err(error) if error.contains("busy") => {
                if let Some((provider, effective_model)) =
                    self.model_admission.route_for_model(model)
                {
                    return self.model_admission.queue_without_snapshot(
                        &provider,
                        &effective_model,
                        holder,
                    );
                }
                return ModelAdmissionDecision::Unavailable {
                    reason: "admission_unavailable: Codex provider or active-turn snapshot could not be read".into(),
                };
            }
            Err(_) => {
                return ModelAdmissionDecision::Unavailable {
                    reason: "admission_unavailable: Codex provider or active-turn snapshot could not be read".into(),
                };
            }
        };
        let reserved = self.admission_reservations(&provider, &effective_model);
        let decision = self.model_admission.admit(
            &provider,
            &effective_model,
            holder,
            Ok(active.saturating_add(reserved)),
        );
        if decision == ModelAdmissionDecision::Proceed {
            self.reserve_admission(&provider, &effective_model);
        }
        decision
    }

    fn admission_reservations(&self, provider: &str, model: &str) -> usize {
        self.admission_reservations
            .lock()
            .ok()
            .and_then(|reservations| {
                reservations
                    .get(&(provider.to_owned(), model.to_owned()))
                    .copied()
            })
            .unwrap_or_default()
    }

    fn reserve_admission(&self, provider: &str, model: &str) {
        if let Ok(mut reservations) = self.admission_reservations.lock() {
            *reservations
                .entry((provider.to_owned(), model.to_owned()))
                .or_default() += 1;
        }
    }

    fn take_admission_reservation(&self, provider: &str, model: &str) -> bool {
        let Ok(mut reservations) = self.admission_reservations.lock() else {
            return false;
        };
        let key = (provider.to_owned(), model.to_owned());
        let Some(count) = reservations.get_mut(&key) else {
            return false;
        };
        *count -= 1;
        if *count == 0 {
            reservations.remove(&key);
        }
        true
    }

    fn read_admission_snapshot(
        &self,
        target: Option<&str>,
        cwd: &str,
        requested_model: Option<&str>,
    ) -> Result<(String, String, usize), String> {
        if self.process.socket_path.is_none() {
            let mut state = self
                .state
                .try_lock()
                .map_err(|_| "Codex control connection is busy or unavailable".to_owned())?;
            return self.read_admission_snapshot_on(
                &mut state.connection,
                target,
                cwd,
                requested_model,
            );
        }
        let mut slot = self
            .admission_connection
            .try_lock()
            .map_err(|_| "Codex admission connection is busy or unavailable".to_owned())?;
        if slot.is_none() {
            *slot = Some(
                Self::connect(&self.process, self.timeout).map_err(|error| error.to_string())?,
            );
        }
        let connection = slot
            .as_mut()
            .ok_or_else(|| "Codex admission connection is unavailable".to_owned())?;
        self.read_admission_snapshot_on(connection, target, cwd, requested_model)
    }

    fn read_admission_snapshot_on(
        &self,
        connection: &mut CodexConnection,
        target: Option<&str>,
        cwd: &str,
        requested_model: Option<&str>,
    ) -> Result<(String, String, usize), String> {
        let (provider, model) = if let Some(target) = target {
            let reply = connection
                .request(
                    "thread/read",
                    json!({"threadId":target,"includeTurns":false}),
                    self.timeout,
                )
                .map_err(|error| error.to_string())?;
            let thread = reply
                .get("thread")
                .ok_or_else(|| "thread/read omitted thread".to_owned())?;
            (
                thread["modelProvider"]
                    .as_str()
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| "thread/read omitted modelProvider".to_owned())?
                    .to_owned(),
                thread["model"]
                    .as_str()
                    .or(requested_model)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| "thread/read omitted model".to_owned())?
                    .to_owned(),
            )
        } else {
            let reply = connection
                .request(
                    "config/read",
                    json!({"cwd":cwd,"includeLayers":false}),
                    self.timeout,
                )
                .map_err(|error| error.to_string())?;
            let config = reply
                .get("config")
                .ok_or_else(|| "config/read omitted config".to_owned())?;
            (
                config["model_provider"]
                    .as_str()
                    .filter(|value| !value.is_empty())
                    .or_else(|| {
                        config["model_providers"]
                            .as_object()
                            .and_then(|providers| providers.keys().next().map(String::as_str))
                    })
                    .ok_or_else(|| "config/read omitted model provider".to_owned())?
                    .to_owned(),
                requested_model
                    .map(str::to_owned)
                    .or_else(|| config["model"].as_str().map(str::to_owned))
                    .ok_or_else(|| "config/read omitted model".to_owned())?,
            )
        };
        if !self.model_admission.has_limit(&provider, &model) {
            return Ok((provider, model, 0));
        }
        let active = active_turns(connection, &provider, &model, self.timeout)?;
        Ok((provider, model, active))
    }

    fn admit_submission(&self, target: &SessionAddress, holder: &str) -> Result<(), SubmitError> {
        if let Err(error) = self.model_admission.refresh() {
            return Err(SubmitError::DefinitelyNotSent {
                reason: format!("admission_unavailable: {error}"),
            });
        }
        if self.model_admission_error.is_none() && self.model_admission.is_empty() {
            return Ok(());
        }
        let deadline = Instant::now() + self.timeout;
        loop {
            if let Err(error) = self.model_admission.refresh() {
                return Err(SubmitError::DefinitelyNotSent {
                    reason: format!("admission_unavailable: {error}"),
                });
            }
            let snapshot = self.read_admission_snapshot(Some(&target.native_session_id), "", None);
            let (provider, model, active) = match snapshot {
                Ok(snapshot) => snapshot,
                Err(error) if error.contains("busy") && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(25));
                    continue;
                }
                Err(error) => {
                    return Err(SubmitError::DefinitelyNotSent {
                        reason: format!(
                            "admission_unavailable: Codex active-turn snapshot could not be read ({error})"
                        ),
                    });
                }
            };
            if let Some(error) = &self.model_admission_error {
                return Err(SubmitError::DefinitelyNotSent {
                    reason: format!("admission_unavailable: {error}"),
                });
            }
            if self.take_admission_reservation(&provider, &model) {
                return Ok(());
            }
            match self
                .model_admission
                .admit(&provider, &model, holder, Ok(active))
            {
                ModelAdmissionDecision::Proceed => return Ok(()),
                ModelAdmissionDecision::Unavailable { reason } => {
                    return Err(SubmitError::DefinitelyNotSent { reason });
                }
                ModelAdmissionDecision::Queued { .. } if Instant::now() >= deadline => {
                    return Err(SubmitError::DefinitelyNotSent {
                        reason: "admission_unavailable: model admission wait expired".into(),
                    });
                }
                ModelAdmissionDecision::Queued { .. } => {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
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
                json!({"threadId": target.native_session_id, "includeTurns": false}),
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

fn read_turn_status(
    connection: &mut CodexConnection,
    thread_id: &str,
    turn_id: &str,
    deadline: Instant,
) -> Result<Option<String>, RpcError> {
    let mut cursor: Option<String> = None;
    let mut seen = HashSet::new();
    for _ in 0..LOOKUP_MAX_PAGES {
        let timeout = deadline.saturating_duration_since(Instant::now());
        if timeout.is_zero() {
            return Err(RpcError::Timeout { request_id: 0 });
        }
        let response = connection.request(
            "thread/turns/list",
            json!({
                "threadId": thread_id,
                "cursor": cursor,
                "limit": LOOKUP_PAGE_LIMIT,
                "sortDirection": "desc",
                "itemsView": "notLoaded",
            }),
            timeout,
        )?;
        let turns = response
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(|| RpcError::MalformedResponse {
                request_id: 0,
                reason: "thread/turns/list response omitted data array".into(),
            })?;
        for turn in turns {
            if turn.get("id").and_then(Value::as_str) == Some(turn_id) {
                return Ok(turn
                    .get("status")
                    .and_then(Value::as_str)
                    .map(str::to_owned));
            }
        }
        let next = response.get("nextCursor").and_then(Value::as_str);
        match next {
            None => return Ok(None),
            Some(next) if !seen.insert(next.to_owned()) => {
                return Err(RpcError::MalformedResponse {
                    request_id: 0,
                    reason: "thread/turns/list repeated pagination cursor".into(),
                });
            }
            Some(next) => cursor = Some(next.to_owned()),
        }
    }
    Err(RpcError::MalformedResponse {
        request_id: 0,
        reason: "thread/turns/list pagination limit reached".into(),
    })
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
        self.admit_submission(&plan.target, &key.0)?;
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

    static FIXTURE_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn interrupt_uses_one_deadline_across_status_pages() {
        let _fixture = fixture_lock();
        let script = "import json, os, sys, time\ncount=0\nfor line in sys.stdin:\n r=json.loads(line)\n if 'id' not in r: continue\n m=r['method']\n if m == 'initialize': result={'codexHome':os.path.realpath(os.environ['CODEX_HOME'])}\n elif m == 'thread/turns/list':\n  time.sleep(0.07); count+=1\n  result={'data':([{'id':'turn-exact','status':'inProgress'}] if count == 3 else []),'nextCursor': (str(count) if count < 3 else None)}\n else: result={}\n print(json.dumps({'id':r['id'],'result':result}),flush=True)\n";
        let (control, root) = fake_control(script, Duration::from_millis(150));
        let started = Instant::now();
        let result =
            control.interrupt_exact(&interrupt_target(&control, "thread-exact"), "turn-exact");
        assert!(
            matches!(result, InterruptOutcome::DefinitelyNotSent { .. }),
            "{result:?}"
        );
        assert!(started.elapsed() < Duration::from_millis(500));
        drop(control);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn busy_control_does_not_wait_unbounded_for_interrupt() {
        let _fixture = fixture_lock();
        let (control, root) =
            fake_control(&interrupt_server("interrupted"), Duration::from_millis(100));
        let control = std::sync::Arc::new(control);
        let target = SessionAddress {
            instance: control.instance.clone(),
            native_session_id: "thread-exact".into(),
        };
        let guard = control.state.lock().unwrap();
        let child = control.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            tx.send(child.interrupt_exact(&target, "turn-exact"))
                .unwrap();
        });
        let result = rx.recv_timeout(Duration::from_millis(500));
        drop(guard);
        worker.join().unwrap();
        assert!(
            matches!(result, Ok(InterruptOutcome::DefinitelyNotSent { .. })),
            "busy interrupt must not wait or send: {result:?}"
        );
        drop(control);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn busy_control_does_not_wait_unbounded_for_create() {
        let _fixture = fixture_lock();
        let (control, root) = fake_control(
            &fixture_server(
                "with open(os.path.join(os.environ['CODEX_HOME'],'methods'),'a') as f: f.write(m+'\\n')",
            ),
            Duration::from_millis(100),
        );
        let control = std::sync::Arc::new(control);
        let guard = control.state.lock().unwrap();
        let child = control.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            tx.send(child.start_thread("/tmp")).unwrap();
        });
        let result = rx.recv_timeout(Duration::from_millis(500));
        drop(guard);
        worker.join().unwrap();
        assert!(
            matches!(result, Ok(Err(SubmitError::DefinitelyNotSent { .. }))),
            "busy connection must reject without waiting or sending: {result:?}"
        );
        let methods = fs::read_to_string(root.join("home/methods")).unwrap();
        assert!(!methods.lines().any(|method| method == "thread/start"));
        drop(control);
        let _ = fs::remove_dir_all(root);
    }

    fn fixture_lock() -> std::sync::MutexGuard<'static, ()> {
        FIXTURE_LOCK.lock().unwrap()
    }

    #[test]
    fn rename_thread_sets_name_and_reads_it_back() {
        let _fixture = fixture_lock();
        let server = "import json, os, sys\nname='Before'\nfor line in sys.stdin:\n r=json.loads(line)\n if 'id' not in r: continue\n m=r['method']; p=r['params']\n if m == 'initialize': result={'codexHome':os.path.realpath(os.environ['CODEX_HOME'])}\n elif m == 'thread/read': result={'thread':{'id':p['threadId'],'name':name}}\n elif m == 'thread/name/set': name=p['name']; result={}\n else: result={}\n print(json.dumps({'id':r['id'],'result':result}), flush=True)\n";
        let (control, root) = fake_control(server, Duration::from_secs(2));
        let result = control.rename_thread("thread-1", "After").unwrap();
        assert_eq!(result["previousTitle"], "Before");
        assert_eq!(result["title"], "After");
        drop(control);
        let _ = fs::remove_dir_all(root);
    }

    pub(super) fn fake_control(server_body: &str, timeout: Duration) -> (CodexControl, PathBuf) {
        use std::{fs, os::unix::fs::PermissionsExt, time::SystemTime};

        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.tmp")
            .join(format!(
                "herder-codex-control-{}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
                SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        let executable = root.join("fake-codex");
        let staged_executable = root.join("fake-codex.tmp");
        let script = format!("#!/usr/bin/python3\n{server_body}");
        fs::write(&staged_executable, script).unwrap();
        fs::rename(&staged_executable, &executable).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let instance = InstanceRef {
            node: NodeRef("test-node".into()),
            instance_id: "test-instance".into(),
        };
        let control = CodexControl::open(
            CodexInstance {
                instance_id: instance.instance_id.clone(),
                executable,
                code_home: home.clone(),
                cwd: root.clone(),
                socket_path: None,
            },
            instance,
            timeout,
        )
        .unwrap();
        (control, root)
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

    #[tokio::test]
    async fn starts_only_a_controller_created_thread_and_correlates_read_only_receipt() {
        let _fixture = fixture_lock();
        let transient_error = "if m == 'thread/items/list' and not globals().get('_transient_error_sent'): _transient_error_sent=True; print(json.dumps({'id':r['id'],'error':{'code':-32601,'message':'thread/items/list is not supported yet'}}), flush=True); continue";
        let (control, _root) =
            fake_control(&fixture_server(transient_error), Duration::from_secs(2));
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
    fn idle_wake_reattaches_a_persisted_thread_after_owner_restart() {
        let _fixture = fixture_lock();
        let server = r#"thread={'id':'thread-existing','status':{'type':'idle'},'cwd':'/tmp','modelProvider':'openai','turns':[{'id':'prior','status':'completed'}]}
 if m == 'thread/read': result={'thread':thread}
 if m == 'thread/resume': result={'thread':thread,'modelProvider':'openai'}; globals()['resumed']=True
 if m == 'turn/start': assert globals().get('resumed') and p['clientUserMessageId']=='wake-key'"#;
        let (control, _root) = fake_control(&fixture_server(server), Duration::from_secs(2));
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
        let (control, _root) = fake_control(&fixture_server(""), Duration::from_secs(2));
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
        let (control, _root) = fake_control(body, Duration::from_secs(2));
        let target = SessionAddress {
            instance: control.instance().clone(),
            native_session_id: "thread-empty".into(),
        };
        control.wait_for_idle(&target).unwrap();
    }

    #[tokio::test]
    async fn timed_out_submission_is_unknown_and_is_not_retried() {
        let _fixture = fixture_lock();
        let body = "import json, os, sys, time\nfor line in sys.stdin:\n r=json.loads(line)\n if 'id' not in r: continue\n m=r['method']\n if m == 'initialize': print(json.dumps({'id':r['id'],'result':{'codexHome':os.path.realpath(os.environ['CODEX_HOME'])}}), flush=True)\n elif m == 'thread/start': print(json.dumps({'id':r['id'],'result':{'thread':{'id':'thread-1'}}}), flush=True)\n elif m == 'turn/start': time.sleep(1)\n";
        let (control, _root) = fake_control(body, Duration::from_millis(100));
        let target = control.start_thread("/tmp").unwrap();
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
        assert!(matches!(result, Err(SubmitError::OutcomeUnknown { .. })));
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
        let (control, _root) =
            fake_control(&interrupt_server("interrupted"), Duration::from_secs(2));
        assert_eq!(
            control.interrupt_exact(&interrupt_target(&control, "thread-exact"), "turn-exact"),
            InterruptOutcome::Interrupted
        );
    }

    #[test]
    fn wrong_instance_and_stale_turn_are_refused_before_interrupt() {
        let _fixture = fixture_lock();
        let (control, _root) = fake_control(&interrupt_server("completed"), Duration::from_secs(2));
        let mut wrong_instance = interrupt_target(&control, "thread-exact");
        wrong_instance.instance.instance_id = "other-profile".into();
        assert!(matches!(
            control.interrupt_exact(&wrong_instance, "turn-exact"),
            InterruptOutcome::DefinitelyNotSent { .. }
        ));
        assert!(matches!(
            control.interrupt_exact(&interrupt_target(&control, "thread-exact"), "stale-turn"),
            InterruptOutcome::DefinitelyNotSent { .. }
        ));
    }

    #[test]
    fn timeout_reads_back_exact_turn_without_repeating_interrupt() {
        let _fixture = fixture_lock();
        let (control, _root) =
            fake_control(&interrupt_server("interrupted"), Duration::from_millis(100));
        assert_eq!(
            control.interrupt_exact(&interrupt_target(&control, "thread-exact"), "turn-exact"),
            InterruptOutcome::Interrupted
        );
    }

    #[test]
    fn timeout_with_still_running_exact_turn_remains_unknown() {
        let _fixture = fixture_lock();
        let (control, _root) =
            fake_control(&interrupt_server("inProgress"), Duration::from_millis(100));
        assert!(matches!(
            control.interrupt_exact(&interrupt_target(&control, "thread-exact"), "turn-exact"),
            InterruptOutcome::OutcomeUnknown { .. }
        ));
    }
}
