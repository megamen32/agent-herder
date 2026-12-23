//! OpenCode v2 recovery with native synthetic-queue admission and exact readback.

use std::{
    collections::BTreeMap,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use reqwest::{Method, StatusCode};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::time::{Instant, timeout_at};

use crate::application::delivery_keys::CANONICAL_RESUME_PREFIX;
use crate::domain::{
    adapter::{
        Admission, DispatchPlan, NativeReceipt, ReadError, RequestKey, SendMode, SubmitError,
    },
    address::SessionAddress,
    recovery::{RecoveryBoundary, RecoveryFailure, RecoveryPermit, RecoveryRoute, refused_status},
};

use super::{
    MAX_MESSAGE_BYTES, MAX_REQUEST_KEY_BYTES, OpenCodeSessionControl, WAIT_WAKE_PREFIX,
    definitely_not_sent, outcome_unknown, valid_message_id,
};

const TIMEOUT: Duration = Duration::from_secs(10);
const READ_ID: &str = "herder-opencode-recovery-read";
const KEY_PREFIX: &str = "opencode-recovery:";
const ID_PREFIX: &str = "msg_herderauto";
const CONTINUATION: &str = "synthetic-queue-v1";
const DESCRIPTION: &str = "Agent Herder completion";
const RECENT_LIMIT: usize = 12;
/// Deep enough for about sixty failed attempts; the API serves at most 200 rows.
const WORK_LIMIT: usize = 200;

#[path = "recovery/types.rs"]
mod types;
#[path = "recovery/refusal.rs"]
mod refusal;
#[path = "recovery/plan.rs"]
mod plan;
#[path = "recovery/step.rs"]
mod step;
#[path = "recovery/control.rs"]
mod control;
#[path = "recovery/observation.rs"]
mod observation;
#[path = "recovery/helpers.rs"]
mod helpers;
use types::*;
use refusal::*;
use plan::*;
use step::*;
use observation::*;
use helpers::*;
pub(crate) use observation::recovery_input;
pub(crate) use helpers::recovery_id;

#[cfg(test)]
#[path = "recovery/tests.rs"]
mod tests;
#[cfg(test)]
#[path = "recovery/tests_tables.rs"]
mod tests_tables;
#[cfg(test)]
#[path = "recovery/tests_more.rs"]
mod tests_more;
#[cfg(test)]
#[path = "recovery/tests_wire.rs"]
mod tests_wire;
