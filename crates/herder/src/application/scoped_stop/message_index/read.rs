use super::access::{authorize, binding, failure, v5};
use crate::{
    auth::identity::{ConnectionIdentity, Grant},
    domain::address::{InstanceRef, SessionRef},
    mcp::catalog,
    search::{index::canonical_session_ref, messages},
};
use crate::application::scoped_stop::{ScopedAuthority, Writer};
use rmcp::model::CallToolResult;
use rusqlite::{Connection, OptionalExtension};
use serde_json::json;

impl ScopedAuthority {
    pub(crate) fn needs_completion_observation(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
    ) -> bool {
        (|| {
            authorize(identity, grants, session).ok()?;
            let writer = self.read_snapshot().ok()?;
            let address = binding(&writer, session, instance, &self.generation).ok()?;
            v5(writer.connection()).ok()?;
            let key = canonical_session_ref(&address).ok()?;
            writer.connection().query_row("SELECT NOT is_final FROM session_search_messages WHERE session_ref=?1 AND role='assistant' AND message_no>0 ORDER BY message_no DESC LIMIT 1", [key], |row| row.get::<_, bool>(0)).optional().ok().flatten()
        })().unwrap_or(false)
    }

    /// All content comes from one indexed store. Authorization and content share
    /// one read transaction, including checks after a concurrent revocation.
    pub fn indexed_session_call(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        instance: &InstanceRef,
        request: &catalog::Request,
    ) -> Option<CallToolResult> {
        self.indexed_session_call_with_membership(identity, grants, instance, request, |_, _| {
            Ok(true)
        })
    }

    /// Trusted owner membership/provenance is rechecked on the content snapshot.
    pub fn indexed_session_call_with_membership(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        instance: &InstanceRef,
        request: &catalog::Request,
        membership: impl FnOnce(&Connection, &SessionRef) -> rusqlite::Result<bool>,
    ) -> Option<CallToolResult> {
        let (reference, query) = match request {
            catalog::Request::Session(catalog::Session::Search {
                session_ref,
                query,
                limit,
                around,
            }) => (
                session_ref,
                Some((query.as_str(), *limit as usize, *around as usize)),
            ),
            catalog::Request::Session(catalog::Session::LastAssistant { session_ref }) => {
                (session_ref, None)
            }
            _ => return None,
        };
        let session = SessionRef(reference.clone());
        let result = (|| {
            authorize(identity, grants, &session)?;
            let writer = self.read_snapshot().map_err(|_| "session_unavailable")?;
            writer
                .connection()
                .execute_batch("BEGIN DEFERRED")
                .map_err(|_| "index_unavailable")?;
            Writer::validate_scoped_schema(writer.connection())
                .map_err(|_| "session_unavailable")?;
            let address = binding(&writer, &session, instance, &self.generation)?;
            if !membership(writer.connection(), &session).map_err(|_| "session_unavailable")? {
                return Err("session_unavailable");
            }
            v5(writer.connection())?;
            let key = canonical_session_ref(&address).map_err(|_| "index_unavailable")?;
            if let Some((query, limit, around)) = query {
                let hits = messages::search(writer.connection(), &key, query, limit, around)
                    .map_err(|e| e.code())?;
                let partial = writer
                    .connection()
                    .query_row(
                        "SELECT content_truncated FROM session_search_state WHERE session_ref=?1",
                        [&key],
                        |row| row.get::<_, bool>(0),
                    )
                    .optional()
                    .map_err(|_| "index_unavailable")?
                    .unwrap_or(true);
                Ok(
                    json!({"session_ref":reference,"matches":hits,"coverage":if partial {"partial"} else {"complete"},"numbering":if partial {"observed"} else {"transcript"}}),
                )
            } else {
                let answer = messages::last_assistant(writer.connection(), &key)
                    .map_err(|e| e.code())?
                    .ok_or("no_completed_assistant")?;
                serde_json::to_value(answer).map_err(|_| "index_unavailable")
            }
        })();
        Some(match result {
            Ok(value) => CallToolResult::structured(value),
            Err(code) => failure(code),
        })
    }
}
