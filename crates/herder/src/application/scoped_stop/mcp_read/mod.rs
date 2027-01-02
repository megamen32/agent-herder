//! Read messages only after exact ACL and scoped binding verification.
use crate::{
    adapters::codex::read::{CodexReader, NativeMessageRole},
    application::scoped_stop::ScopedAuthority,
    auth::identity::{Action, ConnectionIdentity, Grant, PrivateResource},
    domain::address::{InstanceRef, SessionAddress, SessionRef},
    mcp::{
        catalog,
        transport::{ApplicationFuture, ApplicationPort},
    },
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rmcp::model::CallToolResult;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod application;
mod codex_reader;
mod index_observation;
mod native_page;
mod reader;

#[cfg(test)]
mod native_observation_tests;

use index_observation::*;
use native_page::*;

pub use application::ScopedReadApplication;
pub use index_observation::IndexObservationSlot;
pub use reader::ScopedMessageReader;

/// Internal first-page cursor for file attribution; not a public MCP argument.
pub const FILE_EDITOR_MESSAGE_CURSOR: &str = "message-file-editor-v1";
