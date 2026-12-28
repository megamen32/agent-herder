//! Codex Cloud task records and launch arguments.

use super::util::*;
use crate::{application::codex_cloud::Status, mcp::catalog::DeliveryPeer};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub(super) const SCOPE: &str = "codex-cloud-v1";

#[derive(Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum Mode {
    #[default]
    Repo,
    Generic,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Launch {
    pub(super) repo: Option<String>,
    pub(super) host: Option<String>,
    pub(super) path: Option<String>,
    #[serde(default)]
    pub(super) mode: Mode,
    pub(super) env_id: Option<String>,
    pub(super) account: Option<String>,
    pub(super) branch: Option<String>,
    pub(super) attempts: Option<u8>,
    pub(super) prompt: String,
    pub(super) name: String,
    pub(super) sender: DeliveryPeer,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Job {
    pub(super) url: String,
    #[serde(default)]
    pub(super) mode: Mode,
    #[serde(default = "default_account")]
    pub(super) account: String,
    #[serde(default)]
    pub(super) codex_home: Option<PathBuf>,
    pub(super) name: String,
    pub(super) sender: DeliveryPeer,
    pub(super) status: Status,
    pub(super) poll_at: u64,
    pub(super) delay: u64,
    pub(super) message: Option<String>,
    pub(super) delivered: bool,
}
