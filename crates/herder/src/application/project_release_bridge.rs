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

mod types;
pub use types::*;
mod bridge_open;
mod bridge_resources;
mod bridge_status;
mod acquire_decide;
mod bridge_guard;
mod guard_decide;
mod release_decide;
mod helpers;
pub use helpers::*;
mod serve;
pub use serve::*;
