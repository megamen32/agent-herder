//! Explicit success or failed-acceptance settlement of an interrupted release guard.
//! This operator never creates a guard, changes a claim, or runs an effect.
mod interrupted_install;
pub mod repair;
mod common;
mod decide;
mod entry;
mod failed;
mod pins;
mod process;
mod scheduler;
mod terminal;
use common::*;
use decide::*;
use entry::*;
use failed::*;
use pins::*;
use process::*;
use scheduler::*;
use terminal::*;
pub use entry::{reconcile, serve_once};
use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilePin {
    pub path: PathBuf,
    pub sha256: String,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OwnerProof {
    pub project: PathBuf,
    pub owner: ReleaseOwner,
    pub token: String,
    pub fence: u64,
    pub deployment_target: DeploymentTarget,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReconcileRequest {
    pub version: u8,
    pub action: String,
    pub proof: OwnerProof,
    pub evidence: FilePin,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub boot_id: String,
    pub start_ticks: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    version: u8,
    kind: String,
    outcome: String,
    job_id: String,
    job_dir: PathBuf,
    state: FilePin,
    occupancy: FilePin,
    guard_intent: FilePin,
    binding_sha256: String,
    sealed_bridge: FilePin,
    config_sha256: String,
    ledger_sha256: String,
    process_config_sha256: String,
    coordinator: ProcessIdentity,
    validated_at_unix_ms: u64,
    paired_proof: FilePin,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReconciliationReceipt {
    version: u8,
    kind: String,
    outcome: String,
    job_id: String,
    guard: GuardEvidence,
    evidence: FilePin,
    paired_proof: FilePin,
    original_binding_sha256: String,
    operator: FilePin,
    reconciled_at_unix_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Decision {
    Candidate,
    Failed,
}
impl Decision {
    fn from_action(action: &str) -> Result<Self> {
        match action {
            "reconcile_finished" => Ok(Self::Candidate),
            "reconcile_failed" => Ok(Self::Failed),
            _ => Err(invalid()),
        }
    }
    fn outcome(self) -> &'static str {
        match self {
            Self::Candidate => "candidate",
            Self::Failed => "failed",
        }
    }
    fn paired_kind(self) -> &'static str {
        match self {
            Self::Candidate => "herder-paired-rollout-reconciliation-v1",
            Self::Failed => "herder-paired-rollout-failed-reconciliation-v1",
        }
    }
    fn receipt_kind(self) -> &'static str {
        match self {
            Self::Candidate => "herder-project-release-reconciliation-receipt-v1",
            Self::Failed => "herder-project-release-failed-reconciliation-receipt-v1",
        }
    }
    fn suffix(self) -> &'static str {
        match self {
            Self::Candidate => "reconciliation.json",
            Self::Failed => "failed-reconciliation.json",
        }
    }
    fn opposite(self) -> Self {
        match self {
            Self::Candidate => Self::Failed,
            Self::Failed => Self::Candidate,
        }
    }
    fn reference(self) -> &'static str {
        match self {
            Self::Candidate => "reconciled",
            Self::Failed => "failed-reconciled",
        }
    }
    fn scheduler_field(self) -> &'static str {
        match self {
            Self::Candidate => "scheduler_consumer",
            Self::Failed => "scheduler_failure",
        }
    }
}
