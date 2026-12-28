//! Owner state and read fences for existing-session recovery.
use crate::{
    adapters::codex::control::CodexControl,
    domain::{adapter::ReadError, address::SessionAddress, recovery::RecoveryControl},
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::BTreeSet,
    fs::OpenOptions,
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
    sync::{Arc, OnceLock},
};

mod disarm;
mod holds;
mod ownership;
mod probe;
mod state_file;
mod types;

#[cfg(test)]
mod handoff_tests;

use holds::*;
use types::*;

pub(super) use disarm::automation_disarm_held;
pub(super) use holds::{notice_attempt_held, read_automation_holds};
pub(super) use state_file::private_json;
pub use types::{LegacyRecoveryHandoff, RecoveryWorkspaceProbe, WorkspaceChannel};
