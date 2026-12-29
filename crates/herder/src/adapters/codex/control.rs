//! Native Codex turn submission and read-only recovery lookup.
//!
//! `clientUserMessageId` carries the caller's request key as correlation only;
//! Codex does not promise to deduplicate it. A missing lookup result is UNKNOWN,
//! never permission to submit the same request again.

use std::{collections::HashSet, time::Instant};

use serde_json::{Value, json};

use crate::domain::{
    adapter::SubmitError,
    address::SessionAddress,
};

use super::connection::{CodexConnection, RpcError};
#[cfg(test)]
use std::{fs, path::PathBuf, time::Duration};
#[cfg(test)]
use crate::domain::address::InstanceRef;
#[cfg(test)]
use super::connection::CodexInstance;
use self::errors::map_rpc_error;
use self::types::ControlState;

mod errors;
mod interrupt;
mod lookup;
mod open;
mod status;
mod submit;
pub use submit::{declared_capabilities, turn_input};
mod threads;
mod user_input;
mod types;

#[path = "settings.rs"]
mod settings;

#[path = "recovery.rs"]
mod recovery;
pub(crate) use recovery::autopilot::{SemanticBaseline, SemanticTurn};
#[cfg(all(test, unix))]
#[path = "control_catalog_tests.rs"]
mod catalog_tests;
#[cfg(test)]
mod tests;

pub use errors::{CodexControlOpenError, RequestLookupError};
pub use types::{CodexControl, InterruptOutcome, RequestReceiptLookup};
