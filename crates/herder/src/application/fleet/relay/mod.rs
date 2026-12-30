//! Existing tenant GPTAdmin MCP transport. A job receipt is polled at its original owner.
mod call_failure;
mod configured;
mod descriptor;
mod headers;
mod helpers;
mod link;
mod running;
mod sse;
mod transport;
mod types;
mod workflow;

use reqwest::{
    Client, Url,
    header::{ACCEPT, HeaderMap, HeaderName, HeaderValue},
    redirect::Policy,
};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::Mutex;

#[cfg(test)]
mod inline_failure_tests;
#[cfg(test)]
mod link_tests;
#[cfg(test)]
mod managed_tests;
#[cfg(test)]
mod tests;

pub(crate) use call_failure::RelayCallFailure;
use call_failure::*;
use descriptor::*;
use headers::*;
use helpers::*;
pub use link::{RelayLink, RelayOffReason};
pub use transport::Relay;
use types::*;
