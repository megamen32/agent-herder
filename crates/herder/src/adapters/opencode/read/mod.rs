//! Typed, read-only session listing from one explicitly selected OpenCode instance.

use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};

use crate::{
    application::recent::{RecentMessages, SourceMessage, normalize_recent},
    domain::{
        adapter::ReadError,
        address::{InstanceRef, SessionAddress},
    },
};

use super::connection::{OpenCodeConnection, OpenCodeConnectionError};
mod active;
mod jobs;
mod message_serialize;

mod project;
mod question;
mod reader;
mod types;
mod unanswered;
mod wire;
mod workflow;

pub use types::*;
pub use wire::message_cursor_exhausted;
pub use workflow::opencode_observation;
use project::*;
use wire::*;

fn now_ms() -> f64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.map_or(0.0, |time| time.as_millis() as f64)
}

#[cfg(test)]
mod unanswered_tests;


#[test]
fn latest_opencode_transition_determines_activity() {
    let busy = Some(1795883278363.0);
    let idle = Some(1795883281932.0);
    for (busy, idle, expected) in [
        (busy, idle, Some(false)),
        (idle, busy, Some(true)),
        (idle, idle, Some(false)),
        (busy, None, Some(true)),
        (None, idle, Some(false)),
        (None, None, Some(false)),
    ] {
        let time = OpenCodeSessionTime {
            created: 0.0,
            updated: 0.0,
            busy,
            idle,
            archived: None,
        };
        assert_eq!(time.is_busy(), expected);
    }
}
