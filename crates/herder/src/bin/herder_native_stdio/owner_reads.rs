//! Public read facade over the existing AHAP bridge. No native harness protocol,
//! discovery grants, schema migration, scheduler, or private test route lives here.
//!
//! V1 read contract:
//! - `sessions/list`: only registered principal+instance bindings, optionally
//!   enriched by matching native IDs. `project_ref` is the observed native cwd.
//! - `session/messages|recent`: bounded legacy message tail, `complete:false`;
//!   `session/context`: explicit targets use exact ACL; implicit self requires
//!   a verified binding. Native registrations never imply native root ancestry.
//! - `export/native`: owner-local archive and bounded digest, `source`, `complete`,
//!   `timestampCoverage`, `limitations`; indexing failure cannot lose the export.
//!   `export/common` explicitly returns `unsupported_format` in V1.
//! - `search`: refreshes up to four authorized raw snapshots through the guarded
//!   authority writer, then queries existing FTS with ACL before count/pagination.
//!   UTF-8/canonical JSON text is capped at 1 MiB with truthful truncation; SHA256
//!   identifies the raw bytes. Native binary bytes remain exportable, not searchable.
//! - `discover/projects`: native inventory restricted to projects observed in
//!   authorized sessions; observed session cwd is the fallback, never config lists.
//! Registry scan is bounded at 256; search and registered-list pages are bound
//! to the visible snapshot. Message cursors remain unsupported here.
//! Provisioner owns v4 migration and incomplete coverage is explicit.
//! Errors carry code, message, expected, correction, effect. Parent owns wiring.
#[path = "owner_reads/opencode_inventory.rs"]
mod opencode_inventory;
pub(super) use opencode_inventory::native_opencode_registered_list;

use super::owner_policy::OwnerPolicy;
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use herder::{
    adapters::{ahap::ReadFailure, ahap_opencode::AhapOpenCode},
    application::scoped_stop::{
        ScopedAuthority, create_prompt::FreshSessionGrantPolicy, registration,
    },
    auth::identity::{Action, Caller, ConnectionIdentity, Grant, PrivateResource},
    domain::{
        adapter::ReadError,
        address::{InstanceRef, SessionAddress, SessionRef},
    },
    mcp::catalog,
    search::index,
    store::Writer,
};
use herder::{application::scoped_stop::attribution::{AttributionRecord, Scope, scope_address, selected}, mcp::catalog::DeliveryPeer};
#[path = "owner_reads/callback_status.rs"]
mod callback_status;
#[path = "owner_reads/wait_labels.rs"]
mod wait_labels;
#[path = "owner_reads/registered_callback_waits.rs"]
mod registered_callback_waits;
pub(super) use callback_status::{observe as with_callbacks, status_from_session, wait_graph as callback_wait_graph};
#[path = "owner_children.rs"]
mod owner_children;
#[path = "owner_started_by.rs"]
mod owner_started_by;
#[path = "owner_status.rs"]
mod owner_status;
use owner_children::attribution_rows;
use rmcp::model::CallToolResult;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, num::NonZeroUsize, os::unix::fs::MetadataExt, sync::Arc};

#[path = "owner_reads/types.rs"]
mod types;
#[path = "owner_reads/decide.rs"]
mod decide;
#[path = "owner_reads/permission_state.rs"]
mod permission_state;
#[path = "owner_reads/dispatch.rs"]
mod dispatch;
#[path = "owner_reads/observe.rs"]
mod observe;
#[path = "owner_reads/handle_read_decide.rs"]
mod handle_read_decide;
#[path = "owner_reads/search_registry.rs"]
mod search_registry;
#[path = "owner_reads/handle_read.rs"]
mod handle_read;
#[path = "owner_reads/dated.rs"]
mod dated;
#[path = "owner_reads/live.rs"]
mod live;
#[path = "owner_reads/refresh_turn.rs"]
mod refresh_turn;
#[path = "owner_reads/access.rs"]
mod access;
#[path = "owner_reads/listing.rs"]
mod listing;
pub(super) use types::*;
pub(super) use decide::*;
pub(super) use dispatch::*;
pub(super) use observe::*;
pub(super) use handle_read_decide::*;
pub(super) use handle_read::*;
pub(super) use access::*;
pub(super) use listing::*;


/// Open a read snapshot only from the pinned, private authoritative store.
/// Its SQL rows are candidates, not grants; every returned binding is resolved
/// again by the existing policy and scoped authority before any native fetch.
#[path = "owner_reads/store_snapshot.rs"]
mod store_snapshot;
pub(super) use store_snapshot::read_store;
use store_snapshot::checked_store;
use refresh_turn::RefreshTurn;

#[cfg(test)]
#[path = "owner_reads/tests.rs"]
mod tests;

fn export_link<E>(policy:&OwnerPolicy,instance:&InstanceRef,session_ref:&str,
    native:&impl Fn(&str,Value)->Result<Value,E>)->Result<Value,&'static str>{
    if instance.instance_id != "claude-web"
        || !herder::application::claude_web_parent::owns_cloud_host(&policy.harness, "claude-web")
    {
        return Err("owner_profile_mismatch");
    }
    let id = herder::adapters::claude::link::parse(session_ref).ok_or("invalid_claude_link")?;
    let row = native("getSession", json!({"id":id,"options":{"exportLink":true}}))
        .map_err(|_| "source_unavailable")?;
    if row["id"] != id || !row["export"].is_object() { return Err("invalid_source_response"); }
    Ok(row["export"].clone())
}
