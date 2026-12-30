//! Scoped HumanStop authority: one pinned gate shared by stop and handoff.
//! Never infer authority from a native snapshot or create a second registry.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
compile_error!("scoped HumanStop gate requires supported Unix inode semantics");

pub mod archive;
pub mod permission_reply;
pub mod session_rename;
pub mod attribution;
mod callback_warning;
pub mod automation;
pub mod automation_driver;
mod codex_cloud;
mod codex_cloud_accounts;
mod codex_cloud_provision;
pub mod create_prompt;
pub mod create_recovery;
pub mod create_task;
pub mod enroll;
pub mod mcp_create;
pub mod mcp_deliver;
pub mod mcp_read;
pub mod mcp_stop;
pub mod mcp_task;
pub mod mcp_task_server;
pub mod message_index;
pub mod migration_quarantine;
pub mod process_automation;
pub mod recovery_handoff;
mod recovery_omniroute; mod turn_settings_gate; mod blocked_reason;
pub mod registration;
mod list_read;
pub mod session_autopilot;
pub mod session_recovery;
pub mod task_grants;
pub mod task_reconcile;
pub mod wait_automation;
mod wait_sources;
#[path = "../adapters/zcode/control.rs"]
pub mod zcode_queue;
pub use wait_sources::{NativeTurn, NativeTurnStatus};

use crate::auth::identity::{Action, Caller, ConnectionIdentity, Grant, PrivateResource};
use crate::domain::address::SessionRef;
use crate::{
    application::{
        reconcile::{
            DurableDispatch, ReceiptBinding, StoreReceipt, StoredReceipt, create_payload_binding,
            dispatch_payload_binding_with_sender, load_native_receipt,
            store_native_receipt_with_sender,
        },
        target_gate::{PinnedTargetGateGuard, acquire_pinned, acquire_pinned_wait},
    },
    domain::adapter::{Admission, DispatchPlan, RequestKey, SendPayload, SubmitError},
    store::Writer,
};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use std::{os::unix::fs::MetadataExt, path::PathBuf};
mod storage;
mod account_limit;
#[cfg(test)] mod account_limit_tests;
mod authority_create;
mod authority_handoff;
#[cfg(test)] mod repeatable_claim_tests;
mod turn_failed;
#[cfg(test)] mod turn_failed_handoff_tests;
mod authority_scope;
mod authority_stop;
mod types;
pub use types::*;
pub use account_limit::SessionPlace;

#[cfg(test)]
#[path = "scoped_stop/attachment_handoff_tests.rs"]
mod attachment_handoff_tests;
#[cfg(test)]
#[path = "scoped_stop/slow_handoff_tests.rs"]
mod slow_handoff_tests;
/// Both paths come only from trusted launcher configuration, never from MCP.
#[derive(Clone)]
pub struct ScopedAuthority {
    db: PathBuf,
    gate: PathBuf,
    generation: String,
    migration_epoch: Option<String>,
    /// Trusted parent/caller from the protected launcher. Attribution only.
    caller_session: Option<crate::mcp::catalog::DeliveryPeer>,
    /// Where the accounts of each project are set; without it nothing is refused.
    account_limits: Option<crate::application::coordination::channel_store::ChannelStore>,
}
mod index_snapshot;
pub mod watchlist;
fn authorize_session(
    identity: &ConnectionIdentity,
    grants: &[Grant],
    b: &ReceiptBinding<'_>,
) -> Result<(), GateError> {
    if !matches!(identity.caller(), Caller::Principal(p) if p.id.0 == b.principal) {
        return Err(GateError::Invalid);
    }
    identity
        .authorize(
            grants,
            &PrivateResource::Session(SessionRef(b.target_ref.into())),
            Action::Write,
        )
        .map_err(|_| GateError::Invalid)
}
fn scope_allowed(
    c: &rusqlite::Connection,
    b: &ReceiptBinding<'_>,
    scope_generation: &str,
    authority_generation: &str,
) -> Result<bool, GateError> {
    Ok(
        scope_identity_valid(c, b, scope_generation, authority_generation)?
            && !scope_held(c, b)?
            && !scope_unsettled(c, b)?,
    )
}
/// An unsettled dispatch older than this no longer blocks the next delivery: the
/// dispatcher that held it was interrupted (restart, crash) and nothing will settle it.
const UNSETTLED_STALE_SECS: i64 = 10 * 60;

/// RFC 3339 (second precision, `Z`) instant before which an unsettled dispatch is stale.
fn stale_cutoff(now: chrono::DateTime<chrono::Utc>) -> String {
    (now - chrono::Duration::seconds(UNSETTLED_STALE_SECS)).format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

const UNSETTLED_WHERE: &str = "i.target=?1 AND ((i.state='unknown' AND NOT ({RENAME_METADATA})) OR d.phase='handing_off' OR (d.phase='claimed' AND i.intent_id<>?2))";

fn scope_unsettled(c: &rusqlite::Connection, b: &ReceiptBinding<'_>) -> Result<bool, GateError> {
    let cutoff = stale_cutoff(chrono::Utc::now());
    let unsettled_where=UNSETTLED_WHERE.replace("{RENAME_METADATA}",session_rename::RENAME_METADATA);
    let count = |fresh: bool| -> Result<i64, GateError> {
        let age = if fresh { ">" } else { "<=" };
        c.query_row(
            &format!("SELECT COUNT(*) FROM intents i LEFT JOIN humanstop_dispatches d ON d.intent_id=i.intent_id WHERE {unsettled_where} AND COALESCE(d.updated_at,i.updated_at) {age} ?3"),
            params![b.target_ref, b.intent_id, cutoff],
            |r| r.get(0),
        )
        .map_err(|_| GateError::Store)
    };
    let stale = count(false)?;
    if stale > 0 {
        // Fail open: an interrupted dispatch must not block the session forever.
        crate::qlog!("[deliver {}] ignoring {stale} unsettled dispatch(es) older than {UNSETTLED_STALE_SECS}s", b.target_ref);
    }
    Ok(count(true)? > 0)
}

#[test]
fn stale_cutoff_is_ten_minutes_before_now() {
    use chrono::TimeZone;
    let now = chrono::Utc.with_ymd_and_hms(2026, 12, 19, 3, 20, 5).unwrap();
    assert_eq!(stale_cutoff(now), "2026-12-19T03:10:05Z");
    // Stored stamps compare as text, so the format must sort like time.
    assert!("2026-12-19T03:10:04Z" < stale_cutoff(now).as_str());
    assert!("2026-12-19T03:11:00Z" > stale_cutoff(now).as_str());
}
fn scope_identity_valid(
    c: &rusqlite::Connection,
    b: &ReceiptBinding<'_>,
    scope_generation: &str,
    authority_generation: &str,
) -> Result<bool, GateError> {
    c.query_row("SELECT EXISTS(SELECT 1 FROM humanstop_sessions s JOIN session_bindings b ON b.session_ref=s.session_ref WHERE s.session_ref=?1 AND s.authority_generation=?2 AND s.scope_generation=?3 AND b.node_ref=?4 AND b.instance_id=?5 AND b.native_session_id=?6 AND EXISTS(SELECT 1 FROM humanstop_scopes WHERE session_ref=s.session_ref AND scope_ref='global') AND EXISTS(SELECT 1 FROM humanstop_scopes WHERE session_ref=s.session_ref AND scope_ref='session:'||s.session_ref))",params![b.target_ref,authority_generation,scope_generation,b.address.instance.node.0,b.address.instance.instance_id,b.address.native_session_id],|r|r.get(0)).map_err(|_|GateError::Store)
}
fn scope_held(c: &rusqlite::Connection, b: &ReceiptBinding<'_>) -> Result<bool, GateError> {
    if process_automation::wake_cancelled(c, b.principal, b.target_ref, b.request_key)? {
        return Ok(true);
    }
    if wait_automation::wake_cancelled(c, b.principal, b.target_ref, b.request_key)? {
        return Ok(true);
    }
    c.query_row("SELECT EXISTS(SELECT 1 FROM humanstop_scopes s JOIN humanstop_holds h ON h.scope_ref=s.scope_ref WHERE s.session_ref=?1 AND h.released_at IS NULL) OR EXISTS(SELECT 1 FROM holds h WHERE h.released_at IS NULL AND (h.session_ref=?1 OR h.session_ref IN (SELECT scope_ref FROM humanstop_scopes WHERE session_ref=?1)))",[b.target_ref],|r|r.get(0)).map_err(|_|GateError::Store)
}
mod codex_settings;
