//! Durable aggregate task for fresh create plus separately fenced prompt.
//! This uses the existing tasks table, not a second store or queue.
use super::{GateError, ScopedAuthority, create_prompt::CreatePromptOutcome};
use crate::{
    application::reconcile::{ReceiptBinding, StoredReceipt, load_native_receipt},
    auth::identity::{Action, Caller, ConnectionIdentity, Grant, PrincipalId, PrivateResource},
    domain::adapter::SendPayload,
    domain::address::{InstanceRef, NodeRef, SessionAddress},
    error::Diagnostic,
};
use rmcp::model::{CallToolResult, DetailedTask, GetTaskResult, Task, TaskPayload, TaskStatus};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::Read;
mod authority;
mod confirmation;
mod ids;
mod linked;
mod queries;
mod types;

use ids::*;
use linked::*;
use types::*;
