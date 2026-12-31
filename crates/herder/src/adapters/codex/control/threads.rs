use serde_json::{Value, json};
use std::{
    sync::TryLockError,
};

use crate::adapters::codex::connection::RpcError;
use crate::domain::{
    adapter::SubmitError,
    address::SessionAddress,
};

use super::{errors::*, open::*, types::*};

impl CodexControl {
    /// Create one empty native thread. `thread/start` has no request-key field;
    /// any uncertain result must remain UNKNOWN and must not be replayed.
    pub fn start_thread(&self, cwd: &str) -> Result<SessionAddress, SubmitError> {
        self.start_thread_with_options(cwd, &Default::default())
    }

    pub(in crate::adapters::codex) fn start_thread_with_options(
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
            .map_err(|error| SubmitError::DefinitelyNotSent {
                reason: lock_reason(error).into(),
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
        let answer = state.connection.request(
            if archived {
                "thread/archive"
            } else {
                "thread/unarchive"
            },
            json!({"threadId":native_id}),
            self.timeout,
        );
        match answer {
            Ok(_) => Ok(json!({"ok":true,"sessionId":native_id})),
            // Only an invalid request proves that nothing was touched, as for a send.
            Err(RpcError::Remote { code, message, .. }) => {
                let effect = if code == Some(-32600) { "none" } else { "unknown" };
                Ok(json!({"ok":false,"sessionId":native_id,"effect":effect,"reason":message}))
            }
            Err(_) => Err(()),
        }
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

    pub(super) fn read_thread_snapshot(
        &self,
        target: &SessionAddress,
        include_turns: bool,
    ) -> Result<Value, crate::domain::adapter::ReadError> {
        self.read_thread_snapshot_in(target, include_turns, None)
    }

    pub fn read_search_thread(
        &self,
        target: &SessionAddress,
        budget: Option<&crate::application::session_search_budget::SearchBudget>,
    ) -> Result<Value, crate::domain::adapter::ReadError> {
        self.read_thread_snapshot_in(target, false, budget)
    }

    fn read_thread_snapshot_in(
        &self,
        target: &SessionAddress,
        include_turns: bool,
        budget: Option<&crate::application::session_search_budget::SearchBudget>,
    ) -> Result<Value, crate::domain::adapter::ReadError> {
        use crate::domain::adapter::ReadError;
        if target.instance != self.instance || target.native_session_id.is_empty() {
            return Err(ReadError("wrong Codex instance or empty thread".into()));
        }
        let current = crate::application::session_search_budget::current();
        let budget = budget.or(current.as_ref());
        let mut state = match budget {
            None => self.state.lock()
                .map_err(|_| ReadError("Codex control lock poisoned".into()))?,
            Some(budget) => loop {
                let left = budget.remaining()
                    .ok_or_else(|| ReadError("session search stopped".into()))?;
                match self.state.try_lock() {
                    Ok(state) => break state,
                    Err(TryLockError::Poisoned(_)) => return Err(ReadError("Codex control lock poisoned".into())),
                    Err(TryLockError::WouldBlock) => std::thread::sleep(left.min(std::time::Duration::from_millis(5))),
                }
            },
        };
        let response = state
            .connection
            .request_with_search_budget(
                "thread/read",
                json!({"threadId": target.native_session_id, "includeTurns": include_turns}),
                self.timeout,
                budget,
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
}
