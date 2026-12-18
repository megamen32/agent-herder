use super::*;

pub(crate) const AUTH: Authorization = Authorization::Authorized;
pub(crate) const MAX_FENCE: u64 = 9_007_199_254_740_991;
pub(crate) const MAX_LINE: usize = 64 * 1024;
pub(crate) const MAX_FILE: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BridgeError(pub &'static str);
impl std::fmt::Display for BridgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for BridgeError {}
pub(crate) type Result<T> = std::result::Result<T, BridgeError>;
pub(crate) fn invalid() -> BridgeError {
    BridgeError("invalid_request")
}
pub(crate) fn unavailable(_: io::Error) -> BridgeError {
    BridgeError("io_unavailable")
}
pub(crate) fn config_error() -> BridgeError {
    BridgeError("configuration_invalid")
}
pub(crate) fn proof_error() -> BridgeError {
    BridgeError("proof_mismatch")
}
pub(crate) fn claim_error(error: io::Error) -> BridgeError {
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
    pub(crate) fn validate(&self) -> Result<()> {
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
pub(crate) fn mapping_default<'de, D: serde::Deserializer<'de>>(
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
pub(crate) struct CanonicalSeal {
    pub(crate) version: u8,
    pub(crate) config: PathBuf,
    pub(crate) bridge: PathBuf,
    pub(crate) seal_id: String,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SealedLedger {
    pub(crate) version: u8,
    pub(crate) canonical: CanonicalSeal,
    pub(crate) projects: serde_json::Map<String, Value>,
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
    #[serde(default)]
    pub cleanup: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AcquirePayload {
    pub(crate) project: PathBuf,
    pub(crate) resource_ref: ResourceRef,
    pub(crate) revision: u64,
    pub(crate) owner: ReleaseOwner,
    pub(crate) ttl_seconds: u64,
    pub(crate) deployment_target: Option<DeploymentTarget>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AcquireIntent {
    pub(crate) version: u8,
    pub(crate) claim_id: String,
    pub(crate) payload: AcquirePayload,
    pub(crate) fence: u64,
    pub(crate) acquired_at_seconds: u64,
    pub(crate) expires_at_seconds: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CompatPurpose {
    pub(crate) schema: String,
    pub(crate) seal_id: String,
    pub(crate) project: PathBuf,
    pub(crate) owner: ReleaseOwner,
    pub(crate) fence: u64,
    pub(crate) revision: u64,
    pub(crate) ttl_seconds: u64,
    pub(crate) deployment_target: Option<DeploymentTarget>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FenceCounter {
    pub(crate) version: u8,
    pub(crate) resource_ref: ResourceRef,
    pub(crate) next_fence: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GuardEvidence {
    pub(crate) version: u8,
    pub(crate) guard_id: String,
    pub(crate) execution_ref: String,
    pub(crate) resource_ref: ResourceRef,
    pub(crate) claim_id: String,
    pub(crate) principal_ref: String,
    pub(crate) revision: u64,
    pub(crate) fence: u64,
    pub(crate) started_at_seconds: u64,
    pub(crate) finished_at_seconds: Option<u64>,
}
pub(crate) struct HeldGuard {
    pub(crate) lock: TargetExecutionLock,
    pub(crate) mapping: ProjectMapping,
    pub(crate) claim_id: String,
    pub(crate) purpose: CompatPurpose,
    pub(crate) evidence: GuardEvidence,
    pub(crate) evidence_dir: PathBuf,
}

/// An instance holds at most one target execution lock. Dropping it releases
/// only the OS lock; unresolved durable occupancy is intentionally retained.
pub struct Bridge {
    pub(crate) config: BridgeConfig,
    pub(crate) authority: StorageAuthority,
    pub(crate) guard: Option<HeldGuard>,
    pub(crate) disabled_guard: bool,
}
