//! Disposable native repair worker: constants, data types, and the worker handle.

use super::super::connection::CodexConnection;
use base64::{Engine as _, prelude::BASE64_STANDARD};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, error::Error};

pub(super) const WORKSPACE: &str = "/workspace";
pub(super) const SCRATCH: &str = "/scratch";
pub(super) const CODEX_HOME: &str = "/state/codex";
pub(super) const EXECUTABLE: &str = "/runner/codex";
pub(super) const PROFILE: &str = "herder_worker";
pub(crate) const MAX_TREE_ENTRIES: usize = 32_768;
pub(crate) const MAX_TREE_BYTES: usize = 128 * 1024 * 1024;
pub(super) const MAX_PATCH_FILES: usize = 128;

pub(super) type WorkerResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

/// A regular file from the owner's trusted, verified base. Paths are workspace-relative.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BaseFile {
    pub path: String,
    #[serde(with = "base64_bytes")]
    pub contents: Vec<u8>,
    pub executable: bool,
}

pub(super) mod base64_bytes {
    use super::*;

    pub fn serialize<S: serde::Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&base64::display::Base64Display::new(
            bytes,
            &BASE64_STANDARD,
        ))
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<u8>, D::Error> {
        BASE64_STANDARD
            .decode(String::deserialize(deserializer)?)
            .map_err(serde::de::Error::custom)
    }
}

pub use crate::pr_patch::Change as FileChange;

/// Only a pinned tree and task data cross into the trusted launcher on stdin.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DraftRequest {
    pub parent_network: String,
    pub prompt: String,
    pub gate: Vec<String>,
    pub files: Vec<BaseFile>,
}

pub const MAX_DRAFT_INPUT_BYTES: u64 = 224 * 1024 * 1024;

pub(super) type Tree = BTreeMap<String, (Vec<u8>, bool)>;

pub struct IsolatedWorker {
    // Drop the worker before deleting its workspace.
    pub(super) connection: CodexConnection,
    pub(super) task: tempfile::TempDir,
    pub(super) base: Tree,
    pub(super) model: String,
}
