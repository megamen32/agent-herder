//! Whether the stall watchdog continues a session's finished turns on its own. The decision reads the
//! session's attribution and cloud enrollment, and never continues a session the autopilot holds: the
//! autopilot sends its own continuations there.
use super::*;
use crate::workflows::autopilot::role_chats;
use crate::application::{
    autopilot_hold,
    scoped_stop::attribution::AttributionRecord,
    target::SessionRegistry,
};
use crate::domain::auto_continue::{self as policy};
use crate::domain::address::SessionRef;
use crate::store::Writer;

/// Only a session with a parent to notify continues on its own by default. A
/// claude.ai parent qualifies too: its sender is not an attributed session but a
/// `cloud-completion` enrollment, and it reads the callback in its thread while
/// the watchdog continues the run between callbacks.
pub(super) fn notify_parent(record: &AttributionRecord, cloud_parent: bool) -> bool {
    !record.callback_disabled
        && (cloud_parent
            || [&record.created_by_session, &record.parent_session]
                .into_iter()
                .flatten()
                .next()
                .is_some())
}

/// Whether a claude.ai parent enrolled a callback for this session.
pub(super) fn cloud_parent(c: &rusqlite::Connection, session: &str) -> Result<bool> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM settings WHERE scope=?1)",
        rusqlite::params![json!(["cloud-completion", session]).to_string()],
        |r| r.get(0),
    )
    .map_err(|_| "store_unavailable")
}

/// Effect: the ids a session is held under: its session ref, its chat, and the chat its sent draft routes to.
/// The draft records are read only while something is held and the session is a draft (fail open).
pub(super) fn held_candidates(session: &str, native: Option<&str>) -> Vec<String> {
    let holds = autopilot_hold::current();
    let route = native
        .filter(|native| autopilot_hold::needs_route(&holds, native))
        .and_then(|native| role_chats::route_of_draft(native, &autopilot_hold::current_routes()));
    autopilot_hold::candidates(session, native, route)
}

impl Watchdog {
    /// Only a capable adapter, and by default only a session created with
    /// `on_complete=notify_parent` for a parent session, and never one the autopilot
    /// holds (`candidates` name the session in the ids the autopilot publishes).
    pub(super) fn enabled(
        &self,
        harness: &str,
        c: &rusqlite::Connection,
        session: &str,
        candidates: &[String],
    ) -> Result<bool> {
        use crate::adapters::ahap_dispatch::manifest;
        let caps = manifest::caps(harness);
        if !(caps.single_turn || caps.idle_continuation) {
            return Ok(false);
        }
        let raw: Option<String> = c
            .query_row(
                "SELECT value_json FROM settings WHERE scope=?1 AND setting_key='created_by'",
                rusqlite::params![json!(["attribution", session]).to_string()],
                |r| r.get(0),
            )
            .optional()
            .map_err(|_| "store_unavailable")?;
        let record = raw
            .as_deref()
            .and_then(|raw| serde_json::from_str::<AttributionRecord>(raw).ok());
        let cloud = cloud_parent(c, session)?;
        let held = autopilot_hold::holds(&autopilot_hold::current(), candidates);
        Ok(autopilot_hold::continues(
            policy::enabled(
                self.auto.mode,
                super::parent::to_notify(
                    record.as_ref().map(|record| notify_parent(record, cloud)),
                    cloud,
                ),
            ),
            held,
        ))
    }
}

impl WaitAutomationApplication {
    /// Whether the stall watchdog continues finished turns of this session on
    /// its own. The callback scan keeps such interim turns quiet: the parent
    /// hears one readiness callback per run instead of one per turn.
    pub fn auto_continues_session(
        &self,
        harness: &str,
        db: &std::path::Path,
        session: &str,
    ) -> bool {
        let Some(watchdog) = &self.watchdog else {
            return false;
        };
        let caps = crate::adapters::ahap_dispatch::manifest::caps(harness);
        if !(caps.single_turn || caps.idle_continuation)
            || !watchdog.targets.covers(session)
        {
            return false;
        }
        Writer::open_read_only(db)
            .ok()
            .and_then(|writer| {
                let native = writer
                    .resolve(&SessionRef(session.to_owned()))
                    .ok()
                    .flatten()
                    .map(|address| address.native_session_id);
                let ids = held_candidates(session, native.as_deref());
                watchdog.enabled(harness, writer.connection(), session, &ids).ok()
            })
            .unwrap_or(false)
    }
}
