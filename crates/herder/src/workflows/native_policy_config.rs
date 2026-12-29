//! Portable serialized native-exec policy configuration.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

pub(super) fn timeout_default() -> u64 {
    120_000
}
pub(super) fn timeout_max() -> u64 {
    3_600_000
}
pub(super) fn output_max() -> u64 {
    65_536
}
pub(super) fn stdin_max() -> u64 {
    1_048_576
}
pub(super) fn workflow_max() -> usize {
    4
}
pub(super) fn owner_max() -> usize {
    8
}
pub(super) fn total_max() -> usize {
    32
}
pub(super) fn bubblewrap_default() -> PathBuf {
    "/usr/bin/bwrap".into()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum NativeIsolation {
    /// Explicit trusted-code grant. This is not a filesystem sandbox.
    TrustedUser,
    Bubblewrap {
        #[serde(default = "bubblewrap_default")]
        executable: PathBuf,
        #[serde(default)]
        read_only: Vec<PathBuf>,
        /// Explicit host-network grant. False requires a private network namespace.
        #[serde(default)]
        network: bool,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeExecConfig {
    #[serde(default)]
    pub enabled: bool,
    pub uid: u32,
    pub gid: u32,
    pub allowed_cwds: Vec<PathBuf>,
    pub default_cwd: PathBuf,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub allowed_env: Vec<String>,
    pub isolation: NativeIsolation,
    #[serde(default = "timeout_default")]
    pub default_timeout_ms: u64,
    #[serde(default = "timeout_max")]
    pub max_timeout_ms: u64,
    #[serde(default = "output_max")]
    pub max_output_bytes: u64,
    #[serde(default = "stdin_max")]
    pub max_stdin_bytes: u64,
    #[serde(default = "workflow_max")]
    pub max_workflow_processes: usize,
    #[serde(default = "owner_max")]
    pub max_owner_processes: usize,
    #[serde(default = "total_max")]
    pub max_total_processes: usize,
}
