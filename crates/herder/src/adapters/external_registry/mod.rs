//! Host-local candidate registry. A route is desired state, never a lease.
//! Only the supervisor may connect it after the old owner has drained.
pub mod backend_log;
use super::{
    ahap::{AhapClient, AhapConfig, AhapError},
    ahap_contract::Capabilities,
    ahap_dispatch::Profile,
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

pub const EXTERNAL_ADAPTERS_ENV: &str = "AGENT_HERDER_EXTERNAL_ADAPTERS";

#[derive(Clone, Copy, Deserialize, serde::Serialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    Ts,
    Rust,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    harness: String,
    command: String,
    #[serde(default)]
    args: Vec<String>,
    cwd: Option<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    request_timeout_ms: Option<u64>,
}

impl Backend {
    /// Backend used when a profile does not choose one. The browser harnesses
    /// (chatgpt, zai) stay on TypeScript until bezbrowser moves to Rust.
    pub fn default_for(harness: &str) -> Self {
        match harness {
            "codex" | "claude" | "opencode" | "minimax-code" | "fast-agent" | "acp" | "zcode"
            | "hermes" | "qoder" => Self::Rust,
            _ => Self::Ts,
        }
    }
}

pub struct Registry(Vec<Entry>);

pub enum Route {
    Existing,
    Ts,
    Rust(Candidate),
}

pub struct Candidate(AhapConfig);

impl Registry {
    pub fn parse(raw: Option<&str>) -> Result<Self, &'static str> {
        let text = raw.unwrap_or_default().trim();
        if text.is_empty() {
            return Ok(Self(vec![]));
        }
        let mut entries: Vec<Entry> =
            serde_json::from_str(text).map_err(|_| "invalid external adapter configuration")?;
        if !(1..=12).contains(&entries.len()) {
            return Err("expected 1..12 entries");
        }
        let mut seen = std::collections::HashSet::new();
        for e in &mut entries {
            if !matches!(
                e.harness.as_str(),
                "codex"
                    | "acp"
                    | "claude"
                    | "opencode"
                    | "hermes"
                    | "zcode"
                    | "qoder"
                    | "fast-agent"
                    | "chatgpt"
                    | "zai"
                    | "minimax-code"
            ) {
                return Err("unsupported harness");
            }
            if !seen.insert(&e.harness) {
                return Err("duplicate harness");
            }
            e.command = e.command.trim().to_owned();
            if !Path::new(&e.command).is_absolute()
                || e.command.contains('\0')
                || e.args.iter().any(|s| s.contains('\0'))
            {
                return Err("invalid command");
            }
            if e.env
                .iter()
                .any(|(k, v)| k.is_empty() || k.contains(['=', '\0']) || v.contains('\0'))
            {
                return Err("invalid environment");
            }
            if e.request_timeout_ms == Some(0) {
                return Err("invalid timeout");
            }
        }
        Ok(Self(entries))
    }

    pub fn from_env() -> Result<Self, &'static str> {
        let value = std::env::var_os(EXTERNAL_ADAPTERS_ENV);
        Self::parse(
            value
                .as_ref()
                .map(|s| s.to_str().ok_or("invalid encoding"))
                .transpose()?,
        )
    }

    /// Resolve once per instance, never per operation or per surface.
    pub fn resolve(
        &self,
        harness: &str,
        instance_id: &str,
        adapter_backend: Option<Backend>,
        default_cwd: &Path,
    ) -> Result<Route, AhapError> {
        match adapter_backend {
            None if matches!(harness, "chatgpt" | "zai") => return Ok(Route::Ts),
            // Rust by default. Fail open: without a usable Rust candidate the
            // existing route keeps serving instead of refusing.
            None if Backend::default_for(harness) == Backend::Rust => {
                return Ok(self
                    .candidate(harness, instance_id, Backend::Rust, default_cwd)
                    .map_or(Route::Existing, Route::Rust));
            }
            None => return Ok(Route::Existing),
            Some(Backend::Ts) => return Ok(Route::Ts),
            Some(Backend::Rust) => (),
        }
        self.candidate(harness, instance_id, Backend::Rust, default_cwd)
            .map(Route::Rust)
    }

    /// `resolve` plus one structured log line per harness per process start.
    pub fn resolve_logged(
        &self,
        harness: &str,
        instance_id: &str,
        adapter_backend: Option<Backend>,
        default_cwd: &Path,
    ) -> Result<Route, AhapError> {
        let route = self.resolve(harness, instance_id, adapter_backend, default_cwd);
        let rust_candidate = matches!(route, Ok(Route::Rust(_)));
        backend_log::log_once(&backend_log::backend_record(
            harness,
            adapter_backend,
            rust_candidate,
        ));
        route
    }

    /// Resolve a provisioned process from the selected backend's registry.
    pub fn candidate(
        &self,
        harness: &str,
        instance_id: &str,
        backend: Backend,
        default_cwd: &Path,
    ) -> Result<Candidate, AhapError> {
        let e = self
            .0
            .iter()
            .find(|e| e.harness == harness)
            .ok_or(AhapError::InvalidConfig)?;
        if backend == Backend::Rust
            && harness == "claude"
            && !super::claude::cli_selected(e.env.get("ENABLE_CLAUDE_SDK").map(String::as_str))
        {
            return Err(AhapError::InvalidConfig);
        }
        let cwd = e
            .cwd
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(Path::new)
            .unwrap_or(default_cwd);
        if instance_id.trim().is_empty()
            || !cwd.is_absolute()
            || cwd.as_os_str().as_encoded_bytes().contains(&0)
        {
            return Err(AhapError::InvalidConfig);
        }
        Ok(Candidate(AhapConfig {
            instance_id: instance_id.into(),
            harness: harness.into(),
            executable: PathBuf::from(&e.command),
            cwd: cwd.into(),
            args: e.args.clone(),
            env: e.env.clone().into_iter().collect(),
            timeout: Duration::from_millis(e.request_timeout_ms.unwrap_or(30_000)),
        }))
    }
}

fn admit(harness: &str, capabilities: &Value, required: &[&str]) -> Result<(), AhapError> {
    let caps: Capabilities = serde_json::from_value(capabilities.clone()).map_err(|_| AhapError::Protocol)?;
    let names: Vec<_> = caps.methods.iter().map(String::as_str).collect();
    // The browser runner exposes two private reads beyond the shared catalog.
    let browser = matches!(harness, "chatgpt" | "zai") && caps.native_protocol.as_deref() == Some("bezbrowser");
    let shared: Vec<_> = names
        .iter()
        .copied()
        .filter(|name| !(browser && matches!(*name, "getRecoveryBoundary" | "getMessageAttachment")))
        .collect();
    Profile::new(harness, &shared).map_err(|_| AhapError::Protocol)?;
    if !names.contains(&"init") || required.iter().any(|m| !names.contains(m)) {
        return Err(AhapError::Unsupported);
    }
    Ok(())
}

pub struct Connected(AhapClient);
impl Connected {
    pub fn harness_caps(&self) -> Result<crate::domain::harness_caps::HarnessCaps, &'static str> {
        crate::domain::harness_caps::HarnessCaps::from_init(&serde_json::json!({
            "harness": self.0.harness(), "capabilities": self.0.capabilities()
        }))
    }
}

impl Candidate {
    pub fn open_reader(self) -> Result<PendingReader, AhapError> {
        AhapClient::open_lazy_init(self.0).map(PendingReader)
    }

    pub fn connect(self, required: &[&str]) -> Result<Connected, AhapError> {
        let client = AhapClient::open_lazy_init(self.0)?;
        admit(client.harness(), &client.capabilities(), required)?;
        client.call("init", serde_json::json!({}))?;
        Ok(Connected(client))
    }
}

pub struct PendingReader(AhapClient);

impl PendingReader {
    pub fn read(&self, id: &str) -> Result<Value, AhapError> {
        admit(self.0.harness(), &self.0.capabilities(), &["getSession"])?;
        self.0.call("getSession", serde_json::json!({"id":id}))
    }
}

impl PendingReader {
    #[cfg(unix)]
    pub fn stop_verified(self) -> std::io::Result<()> {
        self.0.stop_verified()
    }
}

impl Connected {
    #[cfg(unix)]
    pub fn stop_verified(self) -> std::io::Result<()> {
        self.0.stop_verified()
    }

    /// A missing method, null lookup or dead process never delegates to TS.
    pub fn call(&self, method: &str, params: Value) -> Result<Value, AhapError> {
        if method == "init" {
            return Err(AhapError::Unsupported);
        }
        self.0.call(method, params)
    }
}

#[cfg(test)]
mod tests;
