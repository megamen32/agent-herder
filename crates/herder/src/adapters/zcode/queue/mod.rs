// Exact V4 queue control on a dedicated, existing supervisor connection.
// Declare as a child of `connection` so event reads share its private codec.
use super::{
    PROTOCOL_HEADER_SIZE, ZcodeConnection, ZcodeConnectionError as Error, ZcodeInstance,
    decode_frame, encode_request, encode_value,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashMap, path::Path, time::{Duration, SystemTime, UNIX_EPOCH}};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

const LIMIT: Duration = Duration::from_secs(5);
const MAX_SAFE: u64 = (1 << 53) - 1;
const MAX_BYTES: usize = 16 << 20;
const AGENT: &str = "zcode-agent";
mod decision;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod create;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod delivery;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod draft_values;
mod frames;
mod session;
mod subscription;
mod types;
#[cfg(test)]
mod queue_tests;

use frames::*;
use session::*;
use subscription::*;
use types::*;

pub use session::QueueSubscription;
pub use types::{QueueOutcome, QueueState, QueueStatus};
