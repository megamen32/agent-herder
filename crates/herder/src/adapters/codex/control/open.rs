use std::{
    fs,
    collections::{HashMap, HashSet},
    sync::Mutex,
    time::Duration,
};

use serde_json::{Value, json};

use crate::domain::{
    adapter::SubmitError,
    address::InstanceRef,
};

use crate::adapters::codex::connection::{CodexConnection, CodexInstance};

use super::{errors::*, types::*};

pub(super) fn check_listed_model(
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

    pub(super) fn connect(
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
}
