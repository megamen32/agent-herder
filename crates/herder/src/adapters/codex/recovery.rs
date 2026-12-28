//! Read and submit one recovery continuation through the bound Codex app-server.
//!
//! Alternate recovery uses a cold resume with the saved custom provider ID.
//! A warm reattach can silently ignore the config. Require a cold observation
//! and confirm the selected, distinct model on the exact thread after resume.
//! Codex exposes neither an atomic cold-only resume nor a thread endpoint readback.

use std::{
    collections::HashSet,
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde_json::{Map, Value, json};

#[path = "capacity_route.rs"]
mod capacity_route;
use super::{CodexConnection, CodexControl, ControlState, RpcError, map_rpc_error};
#[path = "autopilot.rs"]
pub(super) mod autopilot;
#[path = "recovery_lineage.rs"]
mod lineage;
#[path = "recovery_receipt.rs"]
mod receipt;
use lineage::{ThreadLineage, is_unarchived, read_ancestors, read_thread, thread_lineage};

use crate::domain::{
    adapter::{Admission, NativeReceipt, ReadError, RequestKey, SendMode, SubmitError},
    address::{InstanceRef, SessionAddress},
    recovery::{
        RecoveryBoundary, RecoveryControl, RecoveryCredential, RecoveryFailure, RecoveryPermit,
        RecoveryQuotaProof, RecoveryRoute, SameRouteRetry, refused_status,
    },
};

const THREAD_PAGE_SIZE: usize = 100;
const THREAD_PAGE_LIMIT: usize = 16;
const RECOVERY_ITEM_PAGE_SIZE: usize = 32;
const PROVIDER_ID_LIMIT: usize = 256;
const MODEL_ID_LIMIT: usize = 256;
const RETRY_429_COOLDOWN: Duration = Duration::from_secs(30);

#[path = "recovery/control.rs"]
mod control;
#[path = "recovery/failure.rs"]
mod failure;
#[path = "recovery/helpers.rs"]
mod helpers;
#[path = "recovery/last_work.rs"]
mod last_work;
#[path = "recovery/input.rs"]
mod input;
#[path = "recovery/observation.rs"]
mod observation;
#[path = "recovery/override_route.rs"]
mod override_route;
#[path = "recovery/retry.rs"]
mod retry;
#[path = "recovery/types.rs"]
mod types;
use failure::*;
use helpers::*;
use input::*;
use observation::*;
use override_route::*;
use retry::*;
use types::*;

#[cfg(test)]
#[path = "recovery_lineage_tests.rs"]
mod lineage_tests;

#[cfg(test)]
#[path = "recovery/tests.rs"]
mod tests;
#[cfg(test)]
#[path = "recovery/tests_more.rs"]
mod tests_more;
