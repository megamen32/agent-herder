use super::types::*;
use rusqlite::{Connection, OptionalExtension, params};

/// A compare token from before native I/O, bound to the canonical session.
/// Normalized and opaque v5 writes both carry a per-change token; a native
/// source snapshot identifier alone cannot distinguish an A→B→A transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservationRevision {
    pub(super) session_ref: String,
    pub(super) snapshot_id: Option<String>,
}

pub fn observation_revision(
    connection: &Connection,
    session_ref: &str,
) -> Result<ObservationRevision, Error> {
    let snapshot_id = connection
        .query_row(
            "SELECT snapshot_id FROM session_search_state WHERE session_ref=?1",
            [session_ref],
            |row| row.get(0),
        )
        .optional()?;
    Ok(ObservationRevision {
        session_ref: session_ref.into(),
        snapshot_id,
    })
}

pub fn check_observation_revision(
    connection: &Connection,
    session_ref: &str,
    expected: &ObservationRevision,
) -> Result<(), Error> {
    if observation_revision(connection, session_ref)? != *expected {
        return Err(Error::StaleObservation);
    }
    Ok(())
}

pub fn numbering(
    connection: &Connection,
    session_ref: &str,
    message_ids: &[String],
) -> Result<Numbering, Error> {
    let maximum: u64 = connection.query_row(
        "SELECT COALESCE(max(message_no),0) FROM session_search_messages WHERE session_ref=?1",
        [session_ref],
        |row| row.get(0),
    )?;
    let encoded = serde_json::to_string(message_ids).map_err(|_| Error::InvalidMessage)?;
    let mut statement = connection.prepare(
        "SELECT message_id,message_no FROM session_search_messages WHERE session_ref=?1 \
         AND message_no>0 AND message_id IN (SELECT value FROM json_each(?2))",
    )?;
    let known = statement
        .query_map(params![session_ref, encoded], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Numbering {
        next_message_no: maximum
            .checked_add(1)
            .filter(|n| *n <= i64::MAX as u64)
            .ok_or(Error::InvalidMessage)?,
        known,
    })
}
