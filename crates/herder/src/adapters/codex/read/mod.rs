//! Read thread addresses from one explicitly selected Codex app-server profile.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};

use serde::Serialize;
use serde_json::{Value, json};

use super::connection::{CodexConnection, CodexInstance, OpenError, RpcError};
use crate::domain::adapter::{NativeReceipt, Observation};

mod helpers;
mod inventory_runtime;
mod models;
mod reader;
mod reader_threads;
mod registered;
mod types;
#[cfg(test)]
mod tests;

pub use reader::{CodexReader, QuotaConfigReader};
pub use types::{
    CodexReadError, ItemSortDirection, NativeMessage, NativeMessagePage, NativeMessageRole, NativeThread,
    NativeThreadPage,
};
pub(super) use types::ReceiptCursor;
pub use helpers::oldest_first;
pub(super) use helpers::receipt_time_left;

use helpers::*;
