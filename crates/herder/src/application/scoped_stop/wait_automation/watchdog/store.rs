//! Authority-store reads the stall watchdog needs about its own continuations.
use super::*;

pub(super) fn rejected(writer: &Writer, principal: &str, session: &str, key: &str) -> Result<bool> {
    writer.connection().query_row("SELECT EXISTS(SELECT 1 FROM intents WHERE principal=?1 AND target=?2 AND request_key=?3 AND state='rejected')",rusqlite::params![principal,session,key],|r|r.get(0)).map_err(|_|"store_unavailable")
}
pub(super) fn undelivered_ack(writer: &Writer, principal: &str, session: &str, key: &str) -> Result<bool> {
    let c = writer.connection();
    let attempted:bool=c.query_row(
        "SELECT EXISTS(SELECT 1 FROM intents WHERE principal=?1 AND target=?2 AND request_key=?3)",
        rusqlite::params![principal,session,key],|r|r.get(0)
    ).map_err(|_|"store_unavailable")?;
    if attempted {
        return Ok(false);
    }
    crate::application::scoped_stop::mcp_stop::stall::cancelled(c, principal, session, key)
        .map(|blocked| !blocked)
        .map_err(|_| "store_unavailable")
}
