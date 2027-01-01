//! Durable process waits in the existing scoped authority; no second scheduler service.
use crate::{
    application::{
        process_bindings::{self, ProcessHooks, ProcessRuntimeConfig},
        process_diagnostics::{self, WaitDiagnosticContext},
    },
    auth::identity::{Action, Caller, ConnectionIdentity, Grant, PrincipalId, PrivateResource},
    domain::address::{InstanceRef, SessionAddress, SessionRef},
    mcp::{
        catalog,
        transport::{ApplicationFuture, ApplicationPort},
    },
    process::{
        self, AttachRequest, ExecutionHooks, ExecutionObservation, ExecutionStore, StartRequest,
    },
    store::intents::SettingAdmission,
};
use rmcp::model::CallToolResult;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io,
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::Path,
    sync::Arc,
};
mod app;
mod cancel;
mod create;
mod helpers;
mod launch;
mod port;
mod prepare;
mod projection;
mod reconcile;
mod state;
mod status;
mod types;
mod wake_gate;

pub use app::ProcessAutomationApplication;
pub(super) use cancel::{cancel_for_stop, migration_origin_key, wake_cancelled};
use helpers::*;
use types::*;
use wake_gate::*;
