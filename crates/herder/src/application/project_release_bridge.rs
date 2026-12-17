//! Sealed project-release compatibility over the canonical resource owner.
//! The compatibility ledger is never a second ownership authority.
#[cfg(target_os = "linux")]
pub mod reconcile;
use crate::{
    application::process_bindings::ProcessRuntimeConfig,
    auth::identity::PrincipalId,
    domain::{
        address::{Authorization, SessionRef},
        resource::{ResourceClaim, ResourceRef},
    },
    ownership::{
        claim::{self, ClaimOutcome, ExecutionBinding},
        manifest::StorageAuthority,
        release_runner::TargetExecutionLock,
        resource,
    },
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, BufRead, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
const AUTH: Authorization = Authorization::Authorized;
const MAX_FENCE: u64 = 9_007_199_254_740_991;
const MAX_LINE: usize = 64 * 1024;
const MAX_FILE: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BridgeError(pub &'static str);
impl std::fmt::Display for BridgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for BridgeError {}
type Result<T> = std::result::Result<T, BridgeError>;
fn invalid() -> BridgeError {
    BridgeError("invalid_request")
}
fn unavailable(_: io::Error) -> BridgeError {
    BridgeError("io_unavailable")
}
fn config_error() -> BridgeError {
    BridgeError("configuration_invalid")
}
fn proof_error() -> BridgeError {
    BridgeError("proof_mismatch")
}
fn claim_error(error: io::Error) -> BridgeError {
    match error.kind() {
        io::ErrorKind::TimedOut => BridgeError("lease_expired"),
        io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound => proof_error(),
        io::ErrorKind::WouldBlock => BridgeError("resource_busy"),
        io::ErrorKind::AlreadyExists | io::ErrorKind::InvalidInput => {
            BridgeError("idempotency_conflict")
        }
        _ => BridgeError("io_unavailable"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OwnerProcessIdentity {
    pub pid: u32,
    pub boot_id: String,
    pub start_ticks: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReleaseOwner {
    pub host_id: String,
    pub harness: String,
    pub native_session_id: String,
    #[serde(default)]
    pub process: Option<OwnerProcessIdentity>,
}
impl ReleaseOwner {
    fn validate(&self) -> Result<()> {
        for value in [&self.host_id, &self.harness, &self.native_session_id] {
            if value.is_empty() || value.len() > 4096 || value.chars().any(char::is_control) {
                return Err(invalid());
            }
        }
        if let Some(process) = &self.process
            && (process.pid <= 1
                || process.boot_id.is_empty()
                || process.boot_id.len() > 256
                || process.boot_id.chars().any(char::is_control)
                || process.start_ticks == 0)
        {
            return Err(invalid());
        }
        Ok(())
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeploymentTarget {
    pub fleet_dir: PathBuf,
    pub unit: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectMapping {
    pub project: PathBuf,
    pub resource_ref: ResourceRef,
    pub revision: u64,
    pub previous_fence: u64,
    pub deployment_target: Option<DeploymentTarget>,
    /// Version 2 only. A singleton is already its project's implicit default.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "mapping_default"
    )]
    pub default_for_project: Option<bool>,
}

// Absent is the legacy spelling. An explicit null is not a boolean opt-in.
fn mapping_default<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<bool>, D::Error> {
    bool::deserialize(d).map(Some)
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeConfig {
    pub version: u8,
    pub process_config: PathBuf,
    pub ledger: PathBuf,
    pub seal_id: String,
    pub principal_ref: String,
    pub mappings: Vec<ProjectMapping>,
    /// Optional live runtime-settings file. When absent, the standard
    /// Agent Herder state path is used; an unreadable or missing file keeps
    /// this optional coordination capability disabled and bypassed.
    #[serde(default)]
    pub runtime_settings_path: Option<PathBuf>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CanonicalSeal {
    version: u8,
    config: PathBuf,
    bridge: PathBuf,
    seal_id: String,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SealedLedger {
    version: u8,
    canonical: CanonicalSeal,
    projects: serde_json::Map<String, Value>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeAction {
    Acquire,
    Status,
    Renew,
    Release,
    Check,
    Guard,
    Finished,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BridgeRequest {
    pub action: BridgeAction,
    pub project: Option<PathBuf>,
    pub owner: Option<ReleaseOwner>,
    pub ttl_seconds: Option<u64>,
    pub token: Option<String>,
    pub fence: Option<u64>,
    pub deployment_target: Option<DeploymentTarget>,
    /// Free-text goal of the holder, shown to whoever is refused the lease.
    #[serde(default)]
    pub purpose: Option<String>,
    #[serde(default)]
    pub cleanup: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AcquirePayload {
    project: PathBuf,
    resource_ref: ResourceRef,
    revision: u64,
    owner: ReleaseOwner,
    ttl_seconds: u64,
    deployment_target: Option<DeploymentTarget>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AcquireIntent {
    version: u8,
    claim_id: String,
    payload: AcquirePayload,
    fence: u64,
    acquired_at_seconds: u64,
    expires_at_seconds: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CompatPurpose {
    schema: String,
    seal_id: String,
    project: PathBuf,
    owner: ReleaseOwner,
    fence: u64,
    revision: u64,
    ttl_seconds: u64,
    deployment_target: Option<DeploymentTarget>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FenceCounter {
    version: u8,
    resource_ref: ResourceRef,
    next_fence: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GuardEvidence {
    version: u8,
    guard_id: String,
    execution_ref: String,
    resource_ref: ResourceRef,
    claim_id: String,
    principal_ref: String,
    revision: u64,
    fence: u64,
    started_at_seconds: u64,
    finished_at_seconds: Option<u64>,
}
struct HeldGuard {
    lock: TargetExecutionLock,
    mapping: ProjectMapping,
    claim_id: String,
    purpose: CompatPurpose,
    evidence: GuardEvidence,
    evidence_dir: PathBuf,
}

/// An instance holds at most one target execution lock. Dropping it releases
/// only the OS lock; unresolved durable occupancy is intentionally retained.
pub struct Bridge {
    config: BridgeConfig,
    authority: StorageAuthority,
    guard: Option<HeldGuard>,
    disabled_guard: bool,
}
impl Bridge {
    pub fn open(config_path: &Path) -> Result<Self> {
        let executable = std::env::current_exe()
            .and_then(|p| p.canonicalize())
            .map_err(|_| config_error())?;
        Self::open_registered(config_path, &executable)
    }
    // Shared validation for the explicit, separately authenticated reconciler.
    // The ordinary bridge always supplies its actual executable above.
    fn open_registered(config_path: &Path, executable: &Path) -> Result<Self> {
        let path = canonical_path(config_path).map_err(|_| config_error())?;
        let config: BridgeConfig = read_private(&path, true).map_err(|_| config_error())?;
        if !matches!(config.version, 1 | 2)
            || config.seal_id.is_empty()
            || config.seal_id.len() > 256
            || config.principal_ref.is_empty()
            || config.mappings.is_empty()
            || config.mappings.len() > 4096
        {
            return Err(config_error());
        }
        let process_path = canonical_path(&config.process_config).map_err(|_| config_error())?;
        let runtime: ProcessRuntimeConfig =
            read_private(&process_path, true).map_err(|_| config_error())?;
        runtime.validate().map_err(|_| config_error())?;
        if !runtime.authorizes_principal(&PrincipalId(config.principal_ref.clone())) {
            return Err(BridgeError("permission_denied"));
        }
        canonical_directory(&runtime.resources.root).map_err(|_| config_error())?;
        let ledger_path = canonical_path(&config.ledger).map_err(|_| config_error())?;
        let raw: Value = read_private(&ledger_path, true).map_err(|e| {
            if e.kind() == io::ErrorKind::PermissionDenied {
                config_error()
            } else {
                unavailable(e)
            }
        })?;
        if contains_lease(&raw) {
            return Err(config_error());
        }
        let ledger: SealedLedger = serde_json::from_value(raw).map_err(|_| config_error())?;
        if ledger.version != 2
            || ledger.canonical.version != 1
            || ledger.canonical.config != path
            || ledger.canonical.bridge.as_path() != executable
            || ledger.canonical.seal_id != config.seal_id
            || ledger.projects.values().any(|value| !value.is_object())
        {
            return Err(config_error());
        }
        canonical_path(&ledger.canonical.bridge).map_err(|_| config_error())?;
        let binary_meta = fs::metadata(executable).map_err(|_| config_error())?;
        if !binary_meta.is_file()
            || binary_meta.uid() != unsafe { libc::geteuid() }
            || binary_meta.mode() & 0o022 != 0
        {
            return Err(config_error());
        }
        let mut routes = HashSet::new();
        let mut defaults = HashSet::new();
        let mut resources: HashMap<ResourceRef, (u64, Option<DeploymentTarget>)> = HashMap::new();
        let mut units: HashMap<String, (ResourceRef, DeploymentTarget)> = HashMap::new();
        for mapping in &config.mappings {
            project_identity(&mapping.project, false).map_err(|_| config_error())?;
            // V1 has exactly one entry per project and must reject V2 metadata
            // even if someone changes only the version number.
            let route_target = if config.version == 1 {
                if mapping.default_for_project.is_some() {
                    return Err(config_error());
                }
                None
            } else {
                mapping.deployment_target.as_ref()
            };
            if mapping.revision == 0
                || mapping.previous_fence >= MAX_FENCE
                || !routes.insert((&mapping.project, route_target))
                || (mapping.default_for_project == Some(true) && !defaults.insert(&mapping.project))
            {
                return Err(config_error());
            }
            if let Some(target) = &mapping.deployment_target {
                validate_target(target, true).map_err(|_| config_error())?;
                // A systemd unit is the local effect identity even when a
                // different fleet directory or project alias names it.
                let identity = (mapping.resource_ref.clone(), target.clone());
                if units
                    .insert(target.unit.clone(), identity.clone())
                    .is_some_and(|previous| previous != identity)
                {
                    return Err(config_error());
                }
            }
            let value = (mapping.revision, mapping.deployment_target.clone());
            if resources
                .insert(mapping.resource_ref.clone(), value.clone())
                .is_some_and(|old| old != value)
            {
                return Err(config_error());
            }
            let descriptor = resource::get(&runtime.resources, &mapping.resource_ref, AUTH)
                .map_err(|_| config_error())?;
            if descriptor.revision != mapping.revision {
                return Err(BridgeError("revision_mismatch"));
            }
        }
        Ok(Self {
            config,
            authority: runtime.resources,
            guard: None,
            disabled_guard: false,
        })
    }
    pub fn guarded(&self) -> bool {
        self.guard.is_some() || self.disabled_guard
    }
    fn runtime_settings_path(&self) -> Option<PathBuf> {
        if let Some(path) = &self.config.runtime_settings_path {
            return Some(path.clone());
        }
        if let Some(path) = std::env::var_os("AGENT_HERDER_RUNTIME_SETTINGS_PATH") {
            return Some(PathBuf::from(path));
        }
        let state = std::env::var_os("AGENT_HERDER_AUTOPILOT_STATE_DIR").or_else(|| {
            std::env::var_os("HOME").map(|home| {
                PathBuf::from(home)
                    .join(".local")
                    .join("state")
                    .join("agent-herder")
                    .join("autopilot-live")
                    .into_os_string()
            })
        })?;
        Some(PathBuf::from(state).join("harness-runtime-settings.json"))
    }
    fn release_occupancy_enabled(&self) -> bool {
        let Some(path) = self.runtime_settings_path() else {
            return false;
        };
        read_private::<Value>(&path, false)
            .ok()
            .filter(|value| value.get("version").and_then(Value::as_u64) == Some(1))
            .and_then(|value| {
                value
                    .get("releaseOccupancyEnabled")
                    .and_then(Value::as_bool)
            })
            .unwrap_or(false)
    }
    fn require_live_owner_process(&self, owner: &ReleaseOwner) -> Result<()> {
        let process = owner
            .process
            .as_ref()
            .ok_or(BridgeError("owner_process_identity_required"))?;
        let actual = crate::process::capture_process(process.pid, &self.authority.authority_node.0)
            .map_err(|_| BridgeError("owner_process_identity_unavailable"))?;
        if actual.boot_id != process.boot_id || actual.start_ticks != process.start_ticks {
            return Err(BridgeError("owner_process_identity_mismatch"));
        }
        Ok(())
    }
    pub fn handle(&mut self, request: BridgeRequest) -> Result<Value> {
        if self.guard.is_some() {
            return self.guard_request(request);
        }
        if self.disabled_guard {
            if request.project.is_some()
                || request.owner.is_some()
                || request.token.is_some()
                || request.fence.is_some()
                || request.deployment_target.is_some()
                || request.ttl_seconds.is_some()
                || request.cleanup
            {
                return Err(invalid());
            }
            return match request.action {
                BridgeAction::Check => Ok(json!({"bypassed":true,"releaseOccupancyEnabled":false})),
                BridgeAction::Finished => {
                    self.disabled_guard = false;
                    Ok(json!({"finished":true,"bypassed":true,"releaseOccupancyEnabled":false}))
                }
                _ => Err(invalid()),
            };
        }
        if request.cleanup || request.action == BridgeAction::Finished {
            return Err(invalid());
        }
        let mapping = self.mapping(&request)?.clone();
        self.validate_revision(&mapping)?;
        let explicit_only = self.config.version == 2
            && mapping.default_for_project != Some(true)
            && self.config.mappings.iter().any(|other| {
                other.project == mapping.project && other.resource_ref != mapping.resource_ref
            });
        let enabled = self.release_occupancy_enabled();
        if !enabled && request.action != BridgeAction::Status {
            return match request.action {
                BridgeAction::Acquire => Ok(json!({
                    "acquired": false,
                    "disabled": true,
                    "reason": "release_occupancy_disabled",
                    "lease": Value::Null,
                    "remainingSeconds": 0,
                })),
                // Only an explicit secondary route opts into real guards.
                _ if explicit_only => Err(BridgeError("release_occupancy_disabled")),
                BridgeAction::Guard => {
                    self.disabled_guard = true;
                    Ok(json!({"guarded":true,"bypassed":true,"releaseOccupancyEnabled":false}))
                }
                BridgeAction::Check | BridgeAction::Renew | BridgeAction::Release => {
                    Ok(json!({"bypassed":true,"releaseOccupancyEnabled":false}))
                }
                BridgeAction::Status | BridgeAction::Finished => Err(invalid()),
            };
        }
        match request.action {
            BridgeAction::Acquire => self.acquire_queued(&mapping, &request),
            BridgeAction::Status => {
                let mut status = if enabled {
                    self.status(&mapping)?
                } else {
                    json!({"releaseOccupancyEnabled": false, "disabled": true,
                        "reason": "release_occupancy_disabled", "resourceRef": mapping.resource_ref,
                        "revision": mapping.revision, "deploymentInProgress": false, "lease": Value::Null,
                        "remainingSeconds": 0, "nextFence": 0, "contact": Value::Null})
                };
                if explicit_only {
                    status["deploymentTarget"] = json!(mapping.deployment_target);
                    status["releaseOccupancyEnabled"] = json!(enabled);
                }
                let files = self.queue_action(&mapping, super::lease_queue::Operation::Status)?;
                if files["lease"] == "unavailable_proceeding" {
                    return Ok(files);
                }
                status["holder"] = files["holder"].clone();
                status["queue"] = files["queue"].clone();
                Ok(status)
            }
            BridgeAction::Check => {
                let (current, _) = self.verify(&mapping, &request, true)?;
                self.lease(&mapping, &current)
            }
            BridgeAction::Renew => {
                let (current, _) = self.verify(&mapping, &request, true)?;
                let until = claim::now_seconds()
                    .map_err(unavailable)?
                    .checked_add(ttl(request.ttl_seconds)?)
                    .ok_or_else(invalid)?;
                let current = claim::renew_owned(
                    &self.authority,
                    &mapping.resource_ref,
                    AUTH,
                    &current.claim_id,
                    &self.config.principal_ref,
                    mapping.revision,
                    format!("unix-seconds:{until}"),
                )
                .map_err(claim_error)?;
                let owner = request.owner.as_ref().ok_or_else(invalid)?;
                let heartbeat = self.queue_action(
                    &mapping,
                    super::lease_queue::Operation::Heartbeat(owner.native_session_id.clone()),
                )?;
                if heartbeat["lease"] == "unavailable_proceeding" {
                    return Ok(heartbeat);
                }
                self.lease(&mapping, &current)
            }
            BridgeAction::Release => {
                let (current, _) = self.verify(&mapping, &request, false)?;
                claim::release(
                    &self.authority,
                    &mapping.resource_ref,
                    AUTH,
                    &current.claim_id,
                )
                .map_err(claim_error)?;
                let owner = request.owner.as_ref().ok_or_else(invalid)?;
                let release = self.queue_action(
                    &mapping,
                    super::lease_queue::Operation::Release(owner.native_session_id.clone()),
                )?;
                if release["lease"] == "unavailable_proceeding" {
                    return Ok(release);
                }
                Ok(json!({"released":true}))
            }
            BridgeAction::Guard => self.begin_guard(mapping, &request),
            BridgeAction::Finished => Err(invalid()),
        }
    }
    fn mapping<'a>(&'a self, request: &BridgeRequest) -> Result<&'a ProjectMapping> {
        let project = request.project.as_ref().ok_or_else(invalid)?;
        if !project.is_absolute() {
            return Err(invalid());
        }
        let identity = match project.canonicalize() {
            Ok(p) => p,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                project_identity(project, false).map_err(|_| BridgeError("project_unmapped"))?;
                project.clone()
            }
            Err(_) => return Err(BridgeError("project_unmapped")),
        };
        let mut routes = self
            .config
            .mappings
            .iter()
            .filter(|m| m.project == identity);
        let mut probe = routes.clone();
        let first = probe.next().ok_or(BridgeError("project_unmapped"))?;
        if let Some(target) = &request.deployment_target {
            let actual = validate_target(target, false)?;
            return routes
                .find(|m| m.deployment_target.as_ref() == Some(&actual))
                .ok_or_else(proof_error);
        }
        if probe.next().is_none() {
            return Ok(first);
        }
        routes
            .find(|m| m.default_for_project == Some(true))
            .ok_or(BridgeError("deployment_target_required"))
    }
    fn validate_revision(&self, mapping: &ProjectMapping) -> Result<()> {
        let descriptor =
            resource::get(&self.authority, &mapping.resource_ref, AUTH).map_err(unavailable)?;
        if descriptor.revision != mapping.revision {
            return Err(BridgeError("revision_mismatch"));
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    fn validate_target_request(
        &self,
        mapping: &ProjectMapping,
        target: Option<&DeploymentTarget>,
    ) -> Result<()> {
        if let Some(target) = target {
            let actual = validate_target(target, false)?;
            if mapping.deployment_target.as_ref() != Some(&actual) {
                return Err(proof_error());
            }
        }
        Ok(())
    }
    fn purpose(&self, current: &ResourceClaim) -> Result<CompatPurpose> {
        let purpose: CompatPurpose =
            serde_json::from_str(&current.purpose).map_err(|_| proof_error())?;
        if purpose.schema != "herder.project-release.v1"
            || purpose.seal_id != self.config.seal_id
            || current.principal_ref != self.config.principal_ref
            || purpose.fence == 0
            || purpose.fence > MAX_FENCE
        {
            return Err(proof_error());
        }
        purpose.owner.validate().map_err(|_| proof_error())?;
        Ok(purpose)
    }
    fn verify(
        &self,
        mapping: &ProjectMapping,
        request: &BridgeRequest,
        live: bool,
    ) -> Result<(ResourceClaim, CompatPurpose)> {
        let owner = request.owner.as_ref().ok_or_else(invalid)?;
        owner.validate()?;
        let token = request.token.as_deref().ok_or_else(invalid)?;
        let nonce = token_claim_id(token)?;
        if peer_intent_exists(&self.peer_dirs(mapping)?, &format!("{nonce}.json"))? {
            return Err(proof_error());
        }
        let fence = request
            .fence
            .filter(|v| *v > 0 && *v <= MAX_FENCE)
            .ok_or_else(invalid)?;
        let current = if live {
            claim::read_live_by_claim_id(&self.authority, &mapping.resource_ref, AUTH, &nonce)
        } else {
            claim::read_by_claim_id(&self.authority, &mapping.resource_ref, AUTH, &nonce)
        }
        .map_err(claim_error)?
        .ok_or_else(proof_error)?;
        let purpose = self.purpose(&current)?;
        if purpose.owner != *owner
            || purpose.fence != fence
            || purpose.revision != mapping.revision
            || purpose.deployment_target != mapping.deployment_target
        {
            return Err(proof_error());
        }
        Ok((current, purpose))
    }
    fn lease(&self, mapping: &ProjectMapping, current: &ResourceClaim) -> Result<Value> {
        let purpose = self.purpose(current)?;
        if purpose.deployment_target != mapping.deployment_target
            || purpose.revision != mapping.revision
        {
            return Err(proof_error());
        }
        let acquired = claim::parse_expiry_seconds(&current.acquired_at).map_err(unavailable)?;
        let expiry = current
            .expires_at
            .as_deref()
            .ok_or_else(proof_error)
            .and_then(|v| claim::parse_expiry_seconds(v).map_err(unavailable))?;
        let mut lease = json!({"project":mapping.project,"owner":purpose.owner,"fence":purpose.fence,
            "acquiredAt":acquired.checked_mul(1000).ok_or_else(invalid)?,
            "expiresAt":expiry.checked_mul(1000).ok_or_else(invalid)?});
        if let Some(target) = &purpose.deployment_target {
            lease["deploymentTarget"] = json!(target)
        }
        Ok(lease)
    }
    fn resource_dir(&self, mapping: &ProjectMapping) -> Result<PathBuf> {
        let (dir, _) = self
            .authority
            .read_local_resource_marker(&mapping.resource_ref, AUTH)
            .map_err(unavailable)?;
        canonical_directory(&dir).map_err(unavailable)?;
        Ok(dir)
    }
    fn counter(&self, mapping: &ProjectMapping, dir: &Path) -> Result<FenceCounter> {
        let seed = self
            .config
            .mappings
            .iter()
            .filter(|m| m.resource_ref == mapping.resource_ref)
            .map(|m| m.previous_fence + 1)
            .max()
            .ok_or_else(config_error)?;
        let mut counter = match read_private::<FenceCounter>(&dir.join("compat-fence.json"), false)
        {
            Ok(v) => v,
            Err(e) if e.kind() == io::ErrorKind::NotFound => FenceCounter {
                version: 1,
                resource_ref: mapping.resource_ref.clone(),
                next_fence: seed,
            },
            Err(e) => return Err(unavailable(e)),
        };
        if counter.version != 1
            || counter.resource_ref != mapping.resource_ref
            || counter.next_fence == 0
            || counter.next_fence > MAX_FENCE
        {
            return Err(config_error());
        }
        counter.next_fence = counter.next_fence.max(seed);
        Ok(counter)
    }
    fn occupancy(&self, mapping: &ProjectMapping) -> Result<bool> {
        if crate::ownership::migration_hold::read(&self.authority, &mapping.resource_ref, AUTH)
            .map_err(unavailable)?
            .is_some()
        {
            return Ok(true);
        }
        if let Some(binding) =
            claim::read_execution_binding(&self.authority, &mapping.resource_ref, AUTH)
                .map_err(unavailable)?
            && binding.resolved_receipt.is_none()
            && !self.stale_binding_recoverable(mapping)?
        {
            return Ok(true);
        }
        self.execution_lock_held(mapping)
    }

    fn execution_lock_held(&self, mapping: &ProjectMapping) -> Result<bool> {
        let path = self.resource_dir(mapping)?.join("execution.lock");
        let Some(file) = existing_private_lock(&path).map_err(unavailable)? else {
            return Ok(false);
        };
        match file.try_lock_shared() {
            Ok(()) => Ok(false),
            Err(std::fs::TryLockError::WouldBlock) => Ok(true),
            Err(std::fs::TryLockError::Error(e)) => Err(unavailable(e)),
        }
    }

    fn stale_binding_recoverable(&self, mapping: &ProjectMapping) -> Result<bool> {
        let Some(current) = claim::read_current(&self.authority, &mapping.resource_ref, AUTH)
            .map_err(unavailable)?
        else {
            return Ok(false);
        };
        if claim::ensure_live_at(&current, claim::now_seconds().map_err(unavailable)?).is_ok() {
            return Ok(false);
        }
        Ok(!self.execution_lock_held(mapping)?)
    }

    fn quarantine_stale_binding(&self, mapping: &ProjectMapping) -> Result<bool> {
        let Some(current) = claim::read_current(&self.authority, &mapping.resource_ref, AUTH)
            .map_err(unavailable)?
        else {
            return Ok(false);
        };
        if claim::ensure_live_at(&current, claim::now_seconds().map_err(unavailable)?).is_ok() {
            return Ok(false);
        }
        claim::quarantine_expired_execution_binding(
            &self.authority,
            &mapping.resource_ref,
            AUTH,
            &current.claim_id,
            "expired-owner-generation-with-free-target-lock",
        )
        .map_err(claim_error)
    }
    fn status(&self, mapping: &ProjectMapping) -> Result<Value> {
        let dir = self.resource_dir(mapping)?;
        let path = dir.join("compat.lock");
        loop {
            let reader = existing_private_lock(&path).map_err(unavailable)?;
            if let Some(file) = &reader {
                file.lock_shared().map_err(unavailable)?;
            }
            let snapshot = self.read_status(mapping, &dir)?;
            // If the first writer appeared during an unlocked read, take its
            // lock and read again. A status probe never creates lock files.
            if reader.is_some() || !path.try_exists().map_err(unavailable)? {
                return Ok(snapshot);
            }
        }
    }

    fn read_status(&self, mapping: &ProjectMapping, dir: &Path) -> Result<Value> {
        let counter = self.counter(mapping, dir)?;
        let current = claim::read_current(&self.authority, &mapping.resource_ref, AUTH)
            .map_err(unavailable)?;
        let now = claim::now_seconds().map_err(unavailable)?;
        let binding = claim::read_execution_binding(&self.authority, &mapping.resource_ref, AUTH)
            .map_err(unavailable)?;
        let unresolved = binding
            .as_ref()
            .is_some_and(|b| b.resolved_receipt.is_none());
        let stale_unknown = unresolved && self.stale_binding_recoverable(mapping)?;
        let occupied = self.occupancy(mapping)?;
        let live = current
            .as_ref()
            .is_some_and(|c| claim::ensure_live_at(c, now).is_ok());
        let effective = if live || occupied {
            current.as_ref()
        } else {
            None
        };
        let lease = effective
            .and_then(|c| self.lease(mapping, c).ok())
            .unwrap_or(Value::Null);
        let remaining = effective
            .map(|c| remaining_seconds(c, now))
            .transpose()?
            .unwrap_or(0);
        let contact = lease
            .get("owner")
            .map(|owner| {
                json!({"tool":"SendMessage","hostId":owner["hostId"],
            "harness":owner["harness"],"sessionId":owner["nativeSessionId"]})
            })
            .unwrap_or(Value::Null);
        let canonical_busy = (effective.is_some() || occupied) && lease.is_null();
        let migration =
            crate::ownership::migration_hold::read(&self.authority, &mapping.resource_ref, AUTH)
                .map_err(unavailable)?;
        let current_claim = if canonical_busy {
            effective.map(public_claim).unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        Ok(
            json!({"lease":lease,"remainingSeconds":remaining,"nextFence":counter.next_fence,
            "deploymentInProgress":occupied,"occupancyState":if stale_unknown {"stale_unknown"} else if unresolved {"unknown"} else if occupied {"active"} else {"free"},
            "reconcileRequired":unresolved,"contact":contact,"resourceRef":mapping.resource_ref,
            "revision":mapping.revision,"canonicalBusy":canonical_busy,"currentClaim":current_claim,"migrationQuarantine":migration}),
        )
    }
    // A request through a singleton alias of a shared resource must observe
    // the same reservations as a request through its multi-target project.
    fn peer_dirs(&self, mapping: &ProjectMapping) -> Result<Vec<PathBuf>> {
        if self.config.version == 1 {
            return Ok(Vec::new());
        }
        let projects: HashSet<_> = self
            .config
            .mappings
            .iter()
            .filter(|m| m.resource_ref == mapping.resource_ref)
            .map(|m| &m.project)
            .collect();
        let mut seen = HashSet::new();
        self.config
            .mappings
            .iter()
            .filter(|m| {
                m.resource_ref != mapping.resource_ref
                    && projects.contains(&m.project)
                    && seen.insert(&m.resource_ref)
            })
            .map(|m| self.resource_dir(m))
            .collect()
    }

    fn queue_action(
        &self,
        mapping: &ProjectMapping,
        op: super::lease_queue::Operation,
    ) -> Result<Value> {
        Ok(super::lease_queue::apply(
            &super::lease_queue::directory(),
            &mapping.resource_ref.0,
            op,
            claim::now_seconds().map_err(unavailable)?,
        ))
    }
    fn acquire_queued(&self, mapping: &ProjectMapping, request: &BridgeRequest) -> Result<Value> {
        use super::lease_queue::{self, Entry, Operation};
        let owner = request.owner.as_ref().ok_or_else(invalid)?;
        owner.validate()?;
        self.require_live_owner_process(owner)?;
        let duration = ttl(request.ttl_seconds)?;
        let token = match &request.token {
            Some(token) => checked_token(token)?,
            None => hex(&random_bytes::<32>().map_err(unavailable)?),
        };
        let mut request = request.clone();
        request.token = Some(token.clone());
        let id = token_claim_id(&token)?;
        let now = claim::now_seconds().map_err(unavailable)?;
        let entry = Entry::new(owner.native_session_id.clone(), id, duration, now).with_info(
            lease_queue::HolderInfo {
                purpose: request.purpose.clone(),
                harness: Some(owner.harness.clone()),
                host: Some(owner.host_id.clone()),
                pid: owner.process.as_ref().map(|p| p.pid),
            },
        );
        let mut error = None;
        let response = lease_queue::apply_with(
            &lease_queue::directory(),
            &mapping.resource_ref.0,
            Operation::Acquire(entry),
            now,
            |position| {
                if position["status"] == "queued" {
                    position["acquired"] = json!(false);
                    position["lease"] = Value::Null;
                    position["remainingSeconds"] = json!(0);
                    return true;
                }
                match self.acquire(mapping, &request) {
                    Ok(mut native) => {
                        let granted = native["acquired"] == true;
                        if granted {
                            for key in ["status", "position", "ahead", "queue_id"] {
                                native[key] = position[key].clone();
                            }
                        }
                        *position = native;
                        granted
                    }
                    Err(e) => {
                        error = Some(e);
                        false
                    }
                }
            },
        );
        match error {
            Some(e) => Err(e),
            None => Ok(response),
        }
    }
    fn acquire(&self, mapping: &ProjectMapping, request: &BridgeRequest) -> Result<Value> {
        let owner = request.owner.clone().ok_or_else(invalid)?;
        owner.validate()?;
        self.require_live_owner_process(&owner)?;
        let duration = ttl(request.ttl_seconds)?;
        let token = match &request.token {
            Some(v) => checked_token(v)?,
            None => hex(&random_bytes::<32>().map_err(unavailable)?),
        };
        let nonce = token_claim_id(&token)?;
        // A lost-ACK retry may still recover its owner after the repository
        // moved. A fresh acquisition needs the configured project to exist.
        if claim::read_by_claim_id(&self.authority, &mapping.resource_ref, AUTH, &nonce)
            .map_err(unavailable)?
            .is_none()
        {
            project_identity(&mapping.project, true)
                .map_err(|_| BridgeError("project_unavailable"))?;
        }

        let payload = AcquirePayload {
            project: mapping.project.clone(),
            resource_ref: mapping.resource_ref.clone(),
            revision: mapping.revision,
            owner,
            ttl_seconds: duration,
            deployment_target: mapping.deployment_target.clone(),
        };
        let dir = self.resource_dir(mapping)?;
        let peers = self.peer_dirs(mapping)?;
        let name = format!("{nonce}.json");
        // Serialize only the participating resources, in a consistent order.
        // Singleton projects retain their ordinary one-resource admission.
        let mut dirs: Vec<_> = std::iter::once(&dir).chain(&peers).collect();
        dirs.sort_unstable();
        let _locks = dirs
            .into_iter()
            .map(|d| compat_lock(d))
            .collect::<io::Result<Vec<_>>>()
            .map_err(unavailable)?;
        // Negative reservations keep a secondary nonce off its former siblings
        // after config rollback. They cannot grant ownership or consume a fence.
        if entry_exists(&dir.join("compat-excluded-nonces").join(&name))?
            || peer_intent_exists(&peers, &name)?
        {
            return Err(BridgeError("idempotency_conflict"));
        }
        let intent_dir = dir.join("compat-intents");
        let path = intent_dir.join(&name);
        let intent = match read_private::<AcquireIntent>(&path, false) {
            Ok(intent) => {
                if intent.version != 1 || intent.claim_id != nonce || intent.payload != payload {
                    return Err(BridgeError("idempotency_conflict"));
                }
                intent
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let now = claim::now_seconds().map_err(unavailable)?;
                // A busy owner is authoritative. Do not reserve tokens/fences for
                // requests that have no chance to acquire the resource.
                if let Some(current) =
                    claim::read_current(&self.authority, &mapping.resource_ref, AUTH)
                        .map_err(unavailable)?
                {
                    if claim::ensure_live_at(&current, now).is_ok() || self.occupancy(mapping)? {
                        return self.busy(mapping, Some(&current), now);
                    }
                    self.quarantine_stale_binding(mapping)?;
                } else if self.occupancy(mapping)? {
                    return self.busy(mapping, None, now);
                }
                let mut counter = self.counter(mapping, &dir)?;
                let fence = counter.next_fence;
                if fence >= MAX_FENCE {
                    return Err(BridgeError("fence_exhausted"));
                }
                // Write the exclusions before the issuing intent. After a crash
                // its own issuer can retry, while siblings still fail closed.
                for peer in &peers {
                    let excluded = peer.join("compat-excluded-nonces");
                    create_private_directory(&excluded).map_err(unavailable)?;
                    atomic_json(&excluded.join(&name), &true).map_err(unavailable)?;
                    File::open(peer)
                        .and_then(|dir| dir.sync_all())
                        .map_err(unavailable)?;
                }
                create_private_directory(&intent_dir).map_err(unavailable)?;
                counter.next_fence += 1;
                // A crash can consume a fence, but cannot reuse one.
                atomic_json(&dir.join("compat-fence.json"), &counter).map_err(unavailable)?;
                let intent = AcquireIntent {
                    version: 1,
                    claim_id: nonce.clone(),
                    payload: payload.clone(),
                    fence,
                    acquired_at_seconds: now,
                    expires_at_seconds: now.checked_add(duration).ok_or_else(invalid)?,
                };
                atomic_json(&path, &intent).map_err(unavailable)?;
                intent
            }
            Err(e) => return Err(unavailable(e)),
        };
        if intent.fence == 0
            || intent.fence > MAX_FENCE
            || intent.expires_at_seconds <= intent.acquired_at_seconds
        {
            return Err(config_error());
        }
        let purpose = CompatPurpose {
            schema: "herder.project-release.v1".into(),
            seal_id: self.config.seal_id.clone(),
            project: intent.payload.project.clone(),
            owner: intent.payload.owner.clone(),
            fence: intent.fence,
            revision: mapping.revision,
            ttl_seconds: intent.payload.ttl_seconds,
            deployment_target: intent.payload.deployment_target.clone(),
        };
        let requested = ResourceClaim {
            resource_ref: mapping.resource_ref.clone(),
            principal_ref: self.config.principal_ref.clone(),
            session_ref: Some(SessionRef(format!(
                "{}:{}:{}",
                purpose.owner.host_id, purpose.owner.harness, purpose.owner.native_session_id
            ))),
            claim_id: nonce.clone(),
            purpose: serde_json::to_string(&purpose).map_err(|_| config_error())?,
            acquired_at: format!("unix-seconds:{}", intent.acquired_at_seconds),
            expires_at: Some(format!("unix-seconds:{}", intent.expires_at_seconds)),
        };
        match claim::claim_recovering_intent(
            &self.authority,
            &mapping.resource_ref,
            AUTH,
            requested,
        )
        .map_err(claim_error)?
        {
            ClaimOutcome::Acquired | ClaimOutcome::AlreadyOwned => {
                let current = claim::read_live_by_claim_id(
                    &self.authority,
                    &mapping.resource_ref,
                    AUTH,
                    &nonce,
                )
                .map_err(claim_error)?
                .ok_or_else(proof_error)?;
                Ok(json!({"acquired":true,"lease":self.lease(mapping,&current)?,"token":token}))
            }
            ClaimOutcome::Busy => {
                let current = claim::read_current(&self.authority, &mapping.resource_ref, AUTH)
                    .map_err(unavailable)?;
                self.busy(
                    mapping,
                    current.as_ref(),
                    claim::now_seconds().map_err(unavailable)?,
                )
            }
        }
    }
    fn busy(
        &self,
        mapping: &ProjectMapping,
        current: Option<&ResourceClaim>,
        now: u64,
    ) -> Result<Value> {
        let lease = current
            .and_then(|c| self.lease(mapping, c).ok())
            .unwrap_or(Value::Null);
        let generic = lease.is_null();
        Ok(json!({"acquired":false,"lease":lease,
            "remainingSeconds":current.map(|c|remaining_seconds(c,now)).transpose()?.unwrap_or(0),
            "canonicalBusy":generic,"currentClaim":if generic {current.map(public_claim).unwrap_or(Value::Null)}else{Value::Null}}))
    }
    fn begin_guard(&mut self, mapping: ProjectMapping, request: &BridgeRequest) -> Result<Value> {
        if self.execution_lock_held(&mapping)? {
            return Err(BridgeError("resource_busy"));
        }
        let (current, purpose) = self.verify(&mapping, request, true)?;
        self.require_live_owner_process(&purpose.owner)?;
        let lock = TargetExecutionLock::try_acquire(&self.authority, &mapping.resource_ref, AUTH)
            .map_err(claim_error)?;
        lock.verify_owned_claim(
            &self.authority,
            AUTH,
            &current.claim_id,
            &self.config.principal_ref,
            mapping.revision,
        )
        .map_err(claim_error)?;
        if claim::read_execution_binding(&self.authority, &mapping.resource_ref, AUTH)
            .map_err(unavailable)?
            .is_some_and(|b| b.resolved_receipt.is_none())
        {
            return Err(BridgeError("resource_busy"));
        }
        let guard_id = format!("guard-{}", hex(&random_bytes::<16>().map_err(unavailable)?));
        let evidence_dir = self.resource_dir(&mapping)?.join("compat-guards");
        create_private_directory(&evidence_dir).map_err(unavailable)?;
        let evidence = GuardEvidence {
            version: 1,
            guard_id: guard_id.clone(),
            execution_ref: format!("release-{guard_id}"),
            resource_ref: mapping.resource_ref.clone(),
            claim_id: current.claim_id.clone(),
            principal_ref: self.config.principal_ref.clone(),
            revision: mapping.revision,
            fence: purpose.fence,
            started_at_seconds: claim::now_seconds().map_err(unavailable)?,
            finished_at_seconds: None,
        };
        atomic_json(
            &evidence_dir.join(format!("{guard_id}.intent.json")),
            &evidence,
        )
        .map_err(unavailable)?;
        claim::bind_execution(
            &self.authority,
            &mapping.resource_ref,
            AUTH,
            &current.claim_id,
            &self.config.principal_ref,
            mapping.revision,
            &evidence.execution_ref,
        )
        .map_err(claim_error)?;
        let reply =
            json!({"guarded":true,"guardId":guard_id,"lease":self.lease(&mapping,&current)?});
        self.guard = Some(HeldGuard {
            lock,
            mapping,
            claim_id: current.claim_id,
            purpose,
            evidence,
            evidence_dir,
        });
        Ok(reply)
    }
    fn guard_request(&mut self, request: BridgeRequest) -> Result<Value> {
        if request.project.is_some()
            || request.owner.is_some()
            || request.token.is_some()
            || request.fence.is_some()
            || request.deployment_target.is_some()
            || request.ttl_seconds.is_some()
            || !matches!(request.action, BridgeAction::Check | BridgeAction::Finished)
            || (request.action == BridgeAction::Finished && request.cleanup)
        {
            return Err(invalid());
        }
        let guard = self.guard.as_ref().ok_or_else(invalid)?;
        self.validate_revision(&guard.mapping)?;
        let current = if request.cleanup || request.action == BridgeAction::Finished {
            // This exact proof was admitted live and the execution lock has
            // never been released. Cleanup cannot create or revive a guard.
            claim::read_by_claim_id(
                &self.authority,
                &guard.mapping.resource_ref,
                AUTH,
                &guard.claim_id,
            )
            .map_err(claim_error)?
            .ok_or_else(proof_error)?
        } else {
            guard
                .lock
                .verify_owned_claim(
                    &self.authority,
                    AUTH,
                    &guard.claim_id,
                    &self.config.principal_ref,
                    guard.mapping.revision,
                )
                .map_err(claim_error)?
        };
        let purpose = self.purpose(&current)?;
        if purpose.owner != guard.purpose.owner
            || purpose.fence != guard.purpose.fence
            || purpose.revision != guard.mapping.revision
            || purpose.deployment_target != guard.mapping.deployment_target
        {
            return Err(proof_error());
        }
        let binding =
            claim::read_execution_binding(&self.authority, &guard.mapping.resource_ref, AUTH)
                .map_err(unavailable)?
                .ok_or_else(proof_error)?;
        validate_binding(&binding, guard)?;
        if request.action == BridgeAction::Check {
            if binding.resolved_receipt.is_some() {
                return Err(proof_error());
            }
            return self.lease(&guard.mapping, &current);
        }
        let path = guard
            .evidence_dir
            .join(format!("{}.receipt.json", guard.evidence.guard_id));
        let terminal = match read_private::<GuardEvidence>(&path, false) {
            Ok(v) => {
                let mut expected = guard.evidence.clone();
                expected.finished_at_seconds = v.finished_at_seconds;
                if v != expected || v.finished_at_seconds.is_none() {
                    return Err(proof_error());
                }
                v
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let mut v = guard.evidence.clone();
                v.finished_at_seconds = Some(claim::now_seconds().map_err(unavailable)?);
                atomic_json(&path, &v).map_err(unavailable)?;
                v
            }
            Err(e) => return Err(unavailable(e)),
        };
        let digest = hex(&Sha256::digest(
            serde_json::to_vec(&terminal).map_err(|_| config_error())?,
        ));
        let receipt_ref = format!("{}:{digest}", terminal.execution_ref);
        claim::clear_execution_binding(
            &self.authority,
            &guard.mapping.resource_ref,
            AUTH,
            &guard.claim_id,
            &self.config.principal_ref,
            &terminal.execution_ref,
            &receipt_ref,
        )
        .map_err(claim_error)?;
        let result = json!({"finished":true,"guardId":terminal.guard_id,"receiptRef":receipt_ref});
        self.guard.take(); // Drops only the OS lock after durable reconciliation.
        Ok(result)
    }
}
fn validate_binding(binding: &ExecutionBinding, guard: &HeldGuard) -> Result<()> {
    if binding.resource_ref != guard.mapping.resource_ref
        || binding.claim_id != guard.claim_id
        || binding.principal_ref != guard.evidence.principal_ref
        || binding.resource_revision != guard.mapping.revision
        || binding.execution_ref != guard.evidence.execution_ref
    {
        return Err(proof_error());
    }
    Ok(())
}
fn public_claim(claim: &ResourceClaim) -> Value {
    json!({"resourceRef":claim.resource_ref,"claimId":claim.claim_id,"principalRef":claim.principal_ref,
        "sessionRef":claim.session_ref,"acquiredAt":claim.acquired_at,"expiresAt":claim.expires_at})
}
fn remaining_seconds(claim: &ResourceClaim, now: u64) -> Result<u64> {
    match &claim.expires_at {
        Some(v) => Ok(claim::parse_expiry_seconds(v)
            .map_err(unavailable)?
            .saturating_sub(now)),
        None => Ok(0),
    }
}
fn ttl(value: Option<u64>) -> Result<u64> {
    let value = value.unwrap_or(300);
    if !(30..=1800).contains(&value) {
        return Err(invalid());
    }
    Ok(value)
}
fn checked_token(value: &str) -> Result<String> {
    if value.len() != 64 || !value.bytes().all(|v| v.is_ascii_hexdigit()) {
        return Err(invalid());
    }
    Ok(value.to_owned())
}
/// Secret token -> stable UUID nonce. The nonce is an identifier, never proof.
pub fn token_claim_id(token: &str) -> Result<String> {
    let token = checked_token(token)?;
    let digest = Sha256::digest(token.as_bytes());
    let mut id = [0u8; 16];
    id.copy_from_slice(&digest[..16]);
    id[6] = (id[6] & 0x0f) | 0x50;
    id[8] = (id[8] & 0x3f) | 0x80;
    let h = hex(&id);
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    ))
}
#[cfg(target_os = "linux")]
fn random_bytes<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0u8; N];
    let mut offset = 0;
    while offset < N {
        let read = unsafe { libc::getrandom(bytes[offset..].as_mut_ptr().cast(), N - offset, 0) };
        if read < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if read == 0 {
            return Err(io::Error::other("entropy unavailable"));
        }
        offset += read as usize;
    }
    Ok(bytes)
}
#[cfg(target_os = "macos")]
fn random_bytes<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0u8; N];
    // Darwin getentropy fills at most 256 bytes per call, or fails entirely.
    for chunk in bytes.chunks_mut(256) {
        loop {
            let result = unsafe { libc::getentropy(chunk.as_mut_ptr().cast(), chunk.len()) };
            if result == 0 {
                break;
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
    Ok(bytes)
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|v| format!("{v:02x}")).collect()
}
fn contains_lease(value: &Value) -> bool {
    match value {
        Value::Object(o) => o.contains_key("lease") || o.values().any(contains_lease),
        Value::Array(a) => a.iter().any(contains_lease),
        _ => false,
    }
}
fn canonical_path(path: &Path) -> io::Result<PathBuf> {
    if !path.is_absolute() {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let actual = path.canonicalize()?;
    if actual != path {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    Ok(actual)
}
/// A project path is a stable, explicitly mapped identifier, not authority
/// storage. Moving the repository must not prevent its old owner from cleanup.
fn project_identity(path: &Path, require_exists: bool) -> io::Result<()> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    match fs::symlink_metadata(path) {
        Ok(m) => {
            if !m.is_dir() || path.canonicalize()? != path {
                return Err(io::Error::from(io::ErrorKind::PermissionDenied));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound && !require_exists => {
            let mut parent = path
                .parent()
                .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
            loop {
                match fs::symlink_metadata(parent) {
                    Ok(_) => break,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        parent = parent
                            .parent()
                            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
                    }
                    Err(e) => return Err(e),
                }
            }
            if parent.canonicalize()? != parent {
                return Err(io::Error::from(io::ErrorKind::PermissionDenied));
            }
        }
        Err(e) => return Err(e),
    }
    Ok(())
}
fn canonical_directory(path: &Path) -> io::Result<()> {
    canonical_path(path)?;
    let m = fs::symlink_metadata(path)?;
    if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o022 != 0 {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    Ok(())
}
fn validate_target(target: &DeploymentTarget, strict: bool) -> Result<DeploymentTarget> {
    if !target.fleet_dir.is_absolute()
        || target.unit.is_empty()
        || target.unit.len() > 255
        || !target
            .unit
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:@-".contains(&b))
    {
        return Err(invalid());
    }
    let actual = target.fleet_dir.canonicalize().map_err(|_| invalid())?;
    if strict && actual != target.fleet_dir {
        return Err(invalid());
    }
    if !actual.is_dir() {
        return Err(invalid());
    }
    Ok(DeploymentTarget {
        fleet_dir: actual,
        unit: target.unit.clone(),
    })
}
fn read_private<T: DeserializeOwned>(path: &Path, strict_snapshot: bool) -> io::Result<T> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(path)?;
    let m = f.metadata()?;
    if !m.is_file()
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o077 != 0
        || m.nlink() > 1
        || (strict_snapshot && m.nlink() != 1)
        || m.len() > MAX_FILE
    {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    if strict_snapshot {
        let named = fs::symlink_metadata(path)?;
        if (named.dev(), named.ino()) != (m.dev(), m.ino()) {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
    }
    let mut bytes = Vec::new();
    f.take(MAX_FILE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}
fn create_private_directory(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    canonical_directory(path)
}
fn entry_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(unavailable(e)),
    }
}

fn peer_intent_exists(peers: &[PathBuf], name: &str) -> Result<bool> {
    for dir in peers {
        if entry_exists(&dir.join("compat-intents").join(name))? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn compat_lock(dir: &Path) -> io::Result<File> {
    let file = open_private_lock(&dir.join("compat.lock"), true)?;
    file.lock()?;
    Ok(file)
}

fn existing_private_lock(path: &Path) -> io::Result<Option<File>> {
    match open_private_lock(path, false) {
        Ok(file) => Ok(Some(file)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn open_private_lock(path: &Path, create: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(create)
        .create(create)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    let m = file.metadata()?;
    let named = fs::symlink_metadata(path)?;
    if !m.is_file()
        || m.nlink() != 1
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o077 != 0
        || (m.dev(), m.ino()) != (named.dev(), named.ino())
    {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    Ok(file)
}
fn atomic_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    canonical_directory(parent)?;
    let temp = parent.join(format!(
        ".bridge-{}-{}.tmp",
        std::process::id(),
        hex(&random_bytes::<16>()?)
    ));
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&temp)?;
    let result = (|| {
        serde_json::to_writer(&mut f, value).map_err(io::Error::other)?;
        f.write_all(b"\n")?;
        f.sync_all()?;
        fs::rename(&temp, path)?;
        File::open(parent)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

/// One bounded JSON line produces one envelope. No request or credential is
/// copied into error text. EOF deliberately leaves a held guard unresolved.
pub fn serve_json_lines(
    config_path: &Path,
    mut input: impl BufRead,
    mut output: impl Write,
) -> io::Result<()> {
    let mut bridge = Bridge::open(config_path);
    let dir = super::lease_queue::directory();
    let mut last_resource = config_path.to_string_lossy().into_owned();
    loop {
        let mut line = Vec::new();
        let count = input
            .by_ref()
            .take((MAX_LINE + 1) as u64)
            .read_until(b'\n', &mut line)?;
        if count == 0 {
            return Ok(());
        }
        if count > MAX_LINE {
            write_lease_envelope(
                &mut output,
                Err(invalid()),
                &super::lease_queue::files(&dir, &last_resource),
            )?;
            return Ok(());
        }
        let request = serde_json::from_slice::<BridgeRequest>(&line);
        let finished = request
            .as_ref()
            .is_ok_and(|r| r.action == BridgeAction::Finished);
        let resource = request.as_ref().ok().and_then(|r| {
            bridge
                .as_ref()
                .ok()
                .and_then(|b| b.mapping(r).ok())
                .map(|m| m.resource_ref.0.clone())
                .or_else(|| r.project.as_ref().map(|p| p.to_string_lossy().into_owned()))
        });
        if let Some(resource) = resource {
            last_resource = resource;
        }
        let paths = super::lease_queue::files(&dir, &last_resource);
        let result = request
            .map_err(|_| invalid())
            .and_then(|r| match &mut bridge {
                Ok(b) => b.handle(r),
                Err(error) => Err(*error),
            });
        let result = match result {
            Err(BridgeError("io_unavailable")) => {
                eprintln!("release lease unavailable_proceeding");
                Ok(json!({"lease":"unavailable_proceeding"}))
            }
            other => other,
        };
        let success = result.is_ok();
        write_lease_envelope(&mut output, result, &paths)?;
        if finished && success {
            return Ok(());
        }
    }
}
fn write_lease_envelope(
    output: &mut impl Write,
    result: Result<Value>,
    paths: &Value,
) -> io::Result<()> {
    let envelope = match result {
        Ok(mut result) => {
            result["files"] = paths.clone();
            json!({"ok":true,"result":result})
        }
        Err(error) => json!({"ok":false,"error":error.0,"files":paths}),
    };
    write_line(output, envelope)
}

fn write_envelope(output: &mut impl Write, result: Result<Value>) -> io::Result<()> {
    let envelope = match result {
        Ok(result) => json!({"ok":true,"result":result}),
        Err(error) => json!({"ok":false,"error":error.0}),
    };
    write_line(output, envelope)
}

fn write_line(output: &mut impl Write, envelope: Value) -> io::Result<()> {
    serde_json::to_writer(&mut *output, &envelope).map_err(io::Error::other)?;
    output.write_all(b"\n")?;
    output.flush()
}
