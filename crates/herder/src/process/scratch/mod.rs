//! Opt-in scratch for one installed local execution store. The store's own
//! receipts are the reservation authority; there is no second allocator ledger.
mod finalize;
mod helpers;
mod hooks;
mod marker;
mod store;
mod types;
#[cfg(test)]
mod tests;

use super::{
    CompletionReason, CompletionReceipt, ExecutionRecord, ExecutionRequest, ExecutionStore,
    scratch_policy::{self, Budget, Observation},
    storage::{FileLock, atomic_json, lock, open_private, read_json},
    unix_millis,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    ffi::CString,
    fs::{self, DirBuilder},
    io::{self, Read},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt},
    },
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};


use finalize::*;
use helpers::*;
use marker::*;
pub use types::*;
pub use hooks::ScratchHooks;
pub(crate) use helpers::hook_failure_reason;
