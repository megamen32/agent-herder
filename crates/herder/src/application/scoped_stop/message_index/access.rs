use crate::{
    auth::identity::{Action, ConnectionIdentity, Grant, PrivateResource},
    domain::address::{InstanceRef, SessionAddress, SessionRef},
};
use crate::application::{scoped_stop::Writer, target::SessionRegistry};
use rmcp::model::CallToolResult;
use rusqlite::{Connection, params};
use serde_json::json;

pub(super) fn failure(code: &'static str) -> CallToolResult {
    let message = match code {
        "session_unavailable" => "The session is missing or is not readable in this owner scope.",
        "index_empty" => {
            "No messages are indexed for this session. A normal transcript read or write populates the index; search never fetches history."
        }
        "index_upgrade_required" => {
            "This owner store predates the message index, so no session can be searched. The operator must stop herder and run `herder_state_migrate upgrade-search --trusted-owner-profile <profile>` once."
        }
        "no_completed_assistant" => {
            "The indexed messages contain no proven completed assistant answer."
        }
        "invalid_arguments" => "Search limit must be 1..=20 and around must be 0..=3.",
        "invalid_query" => "Search requires a nonempty supported text query.",
        _ => "The transcript index could not complete this read.",
    };
    CallToolResult::structured_error(json!({"code":code,"effect":"none","message":message}))
}
pub(super) fn authorize(
    identity: &ConnectionIdentity,
    grants: &[Grant],
    session: &SessionRef,
) -> Result<(), &'static str> {
    identity
        .authorize(
            grants,
            &PrivateResource::Session(session.clone()),
            Action::Read,
        )
        .map_err(|_| "session_unavailable")
}
pub(super) fn binding(
    writer: &Writer,
    session: &SessionRef,
    instance: &InstanceRef,
    generation: &str,
) -> Result<SessionAddress, &'static str> {
    let address = writer
        .resolve(session)
        .map_err(|_| "session_unavailable")?
        .ok_or("session_unavailable")?;
    if &address.instance != instance {
        return Err("session_unavailable");
    }
    let valid: bool = writer.connection().query_row(
        "SELECT EXISTS(SELECT 1 FROM humanstop_sessions WHERE session_ref=?1 AND authority_generation=?2)",
        params![session.0, generation], |row| row.get(0),
    ).map_err(|_| "session_unavailable")?;
    if !valid {
        return Err("session_unavailable");
    }
    Ok(address)
}
pub(super) fn v5(connection: &Connection) -> Result<(), &'static str> {
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|_| "index_unavailable")?;
    if version != 5 {
        return Err("index_upgrade_required");
    }
    Ok(())
}
