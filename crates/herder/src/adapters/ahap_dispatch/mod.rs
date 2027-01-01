//! Adapter-side AHAP. Profiles are partial, including for TS-required operations.
use super::ahap_contract::{
    ControlResult, Effect, EventBatch, MethodSpec, Params, by_name, may_retry, negotiation,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub mod connection;
pub(crate) mod manifest;
mod decode;
pub mod stdio;
pub use manifest::local_extensions;

#[derive(Debug, Serialize, PartialEq)]
pub struct Fault {
    pub code: i32,
    pub message: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

const fn fault(code: i32, message: &'static str) -> Fault {
    Fault {
        code,
        message,
        data: None,
    }
}
const INVALID: Fault = fault(-32600, "Invalid request");
const UNKNOWN: Fault = fault(-32601, "Method not found");
const PARAMS: Fault = fault(-32602, "Invalid params");
const BAD_RESULT: Fault = fault(-32603, "Invalid provider result");

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    New,
    PendingInit,
    Ready,
    Failed,
}

pub struct Profile<'a> {
    synthetic_queue: bool,
    local_manifest: bool,
    stop_hook: Option<&'a str>,
    launcher_caps: &'a [&'a str],
    quota_retry_429: bool,
    native_continuation: Option<&'static str>,
    delivery_modes: Option<&'static [&'static str]>,
    quota_wait: bool,
    harness: &'a str,
    methods: Vec<&'static MethodSpec>,
}

impl<'a> Profile<'a> {
    pub fn new(harness: &'a str, names: &[&str]) -> Result<Self, Fault> {
        if harness.trim().is_empty() {
            return Err(PARAMS);
        }
        let mut methods = Vec::new();
        for name in names {
            let spec = by_name(name).ok_or(UNKNOWN)?;
            if methods.contains(&spec) {
                return Err(PARAMS);
            }
            methods.push(spec);
        }
        Ok(Self {
            synthetic_queue: false,
            local_manifest: false,
            harness,
            methods,
            stop_hook: None,
            launcher_caps: &[],
            quota_retry_429: false,
            native_continuation: None,
            delivery_modes: None,
            quota_wait: false,
        })
    }

    pub(crate) fn with_stop_hook(mut self, ingress: &'a str) -> Self {
        self.stop_hook = Some(ingress);
        self
    }

    pub fn with_synthetic_queue(mut self, supported: bool) -> Self {
        self.synthetic_queue = supported;
        self
    }

    pub fn with_local_manifest(mut self) -> Self {
        self.local_manifest = true;
        self
    }

    pub fn with_launcher_caps(mut self, caps: &'a [&'a str]) -> Self {
        self.launcher_caps = caps;
        self
    }

    /// Declares the delivery modes a writer serves (the synthetic queue is only the default).
    pub fn with_delivery_modes(mut self, modes: &'static [&'static str]) -> Self {
        self.delivery_modes = Some(modes);
        self
    }

    /// Declares that a writer waits for a native quota reset instead of falling back.
    pub(crate) fn with_quota_wait(mut self) -> Self {
        self.quota_wait = true;
        self
    }

    pub fn with_native_continuation(mut self, value: &'static str) -> Self {
        self.native_continuation = Some(value);
        self
    }

    pub(crate) fn with_quota_retry_429(mut self) -> Self {
        self.quota_retry_429 = true;
        self
    }

    pub(crate) fn initialize_result(&self) -> Value {
        let mut caps = if self.local_manifest { manifest::declarations(self.harness) } else { json!({}) };
        caps["methods"] = json!(self.methods.iter().map(|m| m.name).collect::<Vec<_>>());
        if let Some(value) = self.native_continuation {
            caps["nativeAutomaticContinuation"] = json!(value);
        }
        if self.synthetic_queue {
            caps["nativeProtocol"] = json!("v2");
            caps["deliveryModes"] = json!(["queue", "steer"]);
            // An explicitly declared continuation (the ZCode cold handoff) is the truth about
            // the native admission; the synthetic label is only the default for queue delivery.
            if self.native_continuation.is_none() {
                caps["nativeAutomaticContinuation"] = json!("synthetic-queue-v1");
            }
        }
        if let Some(modes) = self.delivery_modes {
            caps["deliveryModes"] = json!(modes);
        }
        if self.quota_wait {
            caps["quotaWait"] = json!(true);
        }
        for name in self.launcher_caps {
            caps[*name] = json!(true);
        }
        if let Some(id) = self.stop_hook {
            caps["stopHook"] = json!({"ingressId":id});
        }
        if self.quota_retry_429 {
            caps["quotaWait"] = json!(true);
            caps["quotaRetry429"] = json!(true);
        }
        json!({"harness":self.harness,"name":self.harness,"capabilities":caps,
            "protocolVersion":negotiation::VERSION,"buildVersion":crate::VERSION})
    }

    fn call(&self, name: &str, params: Value) -> Result<Call, Fault> {
        let spec = *self
            .methods
            .iter()
            .find(|m| m.name == name)
            .ok_or(UNKNOWN)?;
        let browser = matches!(self.harness, "chatgpt" | "zai");
        Ok(Call {
            spec,
            params: decode::params(spec.name, params, browser)?,
        })
    }

    fn route(&self, phase: Phase, method: &str, params: Value) -> Result<Action, Fault> {
        match method {
            "initialize"
                if phase != Phase::New
                    || params["harness"] != self.harness
                    || params["ahapVersion"] != negotiation::LEGACY_VERSION =>
            {
                Err(PARAMS)
            }
            "initialize" => {
                use crate::compatibility::Compatibility::{UpdateLocal, UpdateRemote};
                let code = match negotiation::compatible(params["protocolVersion"].as_str()) {
                    UpdateLocal => Some(negotiation::UPDATE_ADAPTER),
                    UpdateRemote => Some(negotiation::UPDATE_CLIENT),
                    _ => None,
                };
                if let Some(code) = code {
                    Err(fault(code, negotiation::refusal(code).expect("known version refusal")))
                } else {
                    Ok(Action::Initialized(self.initialize_result()))
                }
            }
            _ if phase == Phase::New => Err(INVALID),
            "shutdown" if params == json!({}) => Ok(Action::Shutdown),
            "shutdown" => Err(PARAMS),
            _ => {
                let call = self.call(method, params)?;
                match (phase, method) {
                    (Phase::PendingInit, "init") => Ok(Action::Invoke(call)),
                    (Phase::Ready, "init") => Err(INVALID),
                    (Phase::Ready, _) => Ok(Action::Invoke(call)),
                    _ => Err(INVALID),
                }
            }
        }
    }

    pub fn dispatch(&self, phase: Phase, line: &[u8]) -> (Value, Result<Action, Fault>) {
        let Ok(mut request) = serde_json::from_slice::<Value>(line) else {
            return (Value::Null, Err(fault(-32700, "Parse error")));
        };
        let id = &request["id"];
        if !(id
            .as_str()
            .is_some_and(|s| !s.trim().is_empty() && s.len() <= 4096)
            || id.is_i64()
            || id.is_u64())
            || request["jsonrpc"] != "2.0"
            || !request["method"].is_string()
            || request.get("error").is_some()
            || request.get("result").is_some()
        {
            return (Value::Null, Err(INVALID));
        }
        let params = request
            .get_mut("params")
            .map(Value::take)
            .unwrap_or_else(|| json!({}));
        (
            request["id"].take(),
            self.route(phase, request["method"].as_str().unwrap(), params),
        )
    }
}

impl Profile<'_> {
    pub fn advance(&self, phase: Phase, action: &Action, success: bool) -> Phase {
        match action {
            Action::Initialized(_) if self.methods.iter().any(|m| m.name == "init") => {
                Phase::PendingInit
            }
            Action::Initialized(_) => Phase::Ready,
            Action::Invoke(c) if c.method() == "init" => {
                if success {
                    Phase::Ready
                } else {
                    Phase::Failed
                }
            }
            _ => phase,
        }
    }
}

#[derive(Debug)]
pub enum Action {
    Initialized(Value),
    Invoke(Call),
    Shutdown,
}

#[derive(Debug, Clone)]
pub struct Call {
    spec: &'static MethodSpec,
    pub params: Params,
}

impl Call {
    pub fn method(&self) -> &'static str {
        self.spec.name
    }

    pub fn retry_allowed(&self, remaining: u32, same_target: bool, same_generation: bool) -> bool {
        remaining > 0
            && same_target
            && same_generation
            && self.spec.effect == Effect::Read
            && may_retry(self.method())
    }

    pub fn finish(&self, result: Result<Value, Fault>) -> Result<Value, Fault> {
        match result {
            Err(e) if e.code == UNKNOWN.code => Err(fault(-32603, "Advertised method missing")),
            Ok(value) => decode::result(self, value),
            other => other,
        }
    }
}

pub fn reply(id: Value, result: Result<Value, Fault>) -> Value {
    match result {
        Ok(value) => json!({"jsonrpc":"2.0","id":id,"result":value}),
        Err(error) => json!({"jsonrpc":"2.0","id":id,"error":error}),
    }
}

#[cfg(test)]
mod tests;
