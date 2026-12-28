//! Read-only diagnostics and best-effort observations of canonical renewal.
//!
//! No value in this module authorizes an effect, extends a lease, clears an
//! execution binding, or changes UNKNOWN. Counters cover only recorded results;
//! missing observations cannot be interpreted as zero attempts. Logs, receipts,
//! deduplication records and tombstones are retained indefinitely.
use crate::{
    application::process_bindings::{ProcessRuntimeConfig, read_delegation_for_diagnostics},
    auth::identity::PrincipalId,
    domain::{
        address::Authorization,
        resource::{ResourceClaim, ResourceDescriptor, ResourceRef},
    },
    mcp::catalog::ProcessLeaseBinding,
    ownership::{
        claim::{self, ExecutionBinding},
        manifest::StorageAuthority,
        resource,
    },
    process::{ExecutionObservation, ExecutionSnapshot, ExecutionState, ExecutionStore},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

pub const RENEWAL_OBSERVATIONS_FILE: &str = "renewal-observations.json";
pub const MAX_DIAGNOSTIC_SAMPLES: usize = 256;
const MAX_TELEMETRY_BYTES: u64 = 262_144;
const MAX_BINDINGS: usize = 64;

mod decide;
mod gauges;
mod observe;
mod telemetry;
mod types;

use decide::*;
pub use gauges::*;
pub use observe::*;
pub(crate) use telemetry::*;
pub use types::*;
