//! Native-API reads for `getRawTranscript` and `getSessionMessages`, in the TS
//! order: the native snapshot first, the SQLite store second, and
//! `readSessionMessages` first with the existing-only `readSession` second.
//! The choice rules are pure; the edges only send the reads.
use super::connection::ZcodeInstance;
use super::message_view::session_entry;
use super::read::{ZcodeReadError, ZcodeSessionEntry, ZcodeSessionMessage, ZcodeSessionReader};
use crate::adapters::ahap_contract::AgentSession;
use serde_json::Value;
use std::path::PathBuf;

#[cfg(test)]
mod tests;

/// Location reported in the export, as the TS native-api branch reports it.
pub const SNAPSHOT_LOCATION: &str = "zcode app-server session/read";

/// The exact-identity rule of TS `getRawTranscript`: same session id and a messages array.
pub fn snapshot_identity(payload: &Value, id: &str) -> bool {
    payload["session"]["sessionId"].as_str() == Some(id) && payload["messages"].is_array()
}

/// Pretty JSON bytes of the snapshot, two-space indent as TS writes them; None on identity mismatch.
pub fn snapshot_bytes(payload: &Value, id: &str) -> Option<Vec<u8>> {
    if !snapshot_identity(payload, id) {
        return None;
    }
    serde_json::to_vec_pretty(payload).ok()
}

/// A primary native read wins only when it succeeds with at least one row.
pub fn primary_rows<T, E>(primary: Result<Vec<T>, E>) -> Option<Vec<T>> {
    primary.ok().filter(|rows| !rows.is_empty())
}

/// Edge: the unbounded native snapshot of an observed row, or None to fall back to SQLite.
pub async fn raw_snapshot(instance: ZcodeInstance, row: &AgentSession) -> Option<Vec<u8>> {
    let reader = ZcodeSessionReader::new(instance.clone(), PathBuf::from(&row.cwd)).ok()?;
    let entry = session_entry(instance.reference.clone(), &row.id, &row.cwd);
    let payload = reader.read_session_snapshot(&entry).await.ok()?;
    snapshot_bytes(&payload, &row.id)
}

/// Edge: `readSessionMessages` first, existing-only `readSession` when it yields nothing.
pub async fn session_messages(
    reader: &ZcodeSessionReader,
    entry: &ZcodeSessionEntry,
    limit: u32,
) -> Result<Vec<ZcodeSessionMessage>, ZcodeReadError> {
    match primary_rows(reader.read_session_messages(entry, limit).await) {
        Some(rows) => Ok(rows),
        None => reader.read_messages(entry, limit).await,
    }
}
