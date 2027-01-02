use super::*;
use crate::{
    application::target::SessionRegistry,
    domain::address::{InstanceRef, SessionAddress},
};

/// Kept only for one synchronous pass. A fresh pass follows native observation.
pub(crate) struct ListRead<'a> {
    authority: &'a ScopedAuthority,
    writer: Writer,
}

impl ScopedAuthority {
    #[cfg(test)]
    pub(crate) fn pool_stats(&self) -> Option<crate::store::authority::Stats> {
        use crate::store::authority::AuthorityStore;
        crate::store::authority::store(&self.db).stats()
    }

    /// Serving admission, not a best-effort callback setup. A standalone client
    /// may open a live authority, but a second serving owner cannot claim it.
    pub(crate) fn enable_wal(&self) -> Result<(), String> {
        let (_guard, writer) = self
            .lock_bounded(std::time::Duration::from_secs(5))
            .map_err(|error| format!(
                "Cannot start the authority writer at {}: {error:?}; check the authority and its gate, then retry.",
                self.db.display()
            ))?;
        let file = std::fs::symlink_metadata(&self.db).map_err(|error| format!(
            "Cannot inspect authority at {}: {error}", self.db.display()
        ))?;
        // Keep the validated gate until register claims serving ownership and
        // enables WAL on the long-lived connection. Do not change journal mode
        // through a standalone client before obtaining that claim.
        drop(writer);
        crate::store::authority::register(&self.db, (file.dev(), file.ino())).map_err(|error| {
            format!("Cannot start the authority writer at {}: {error}", self.db.display())
        })
    }

    pub(crate) fn list_read(&self) -> Result<ListRead<'_>, GateError> {
        let writer = self.read_snapshot()?;
        writer
            .connection()
            .execute_batch("BEGIN")
            .map_err(|_| GateError::Store)?;
        Ok(ListRead {
            authority: self,
            writer,
        })
    }
}

impl ListRead<'_> {
    // A pending SQLite commit can block a second reader behind our own snapshot.
    pub(crate) fn connection(&self) -> &rusqlite::Connection {
        self.writer.connection()
    }

    pub(crate) fn resolve(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
    ) -> Result<(SessionAddress, String), GateError> {
        identity
            .authorize(
                grants,
                &PrivateResource::Session(session.clone()),
                Action::Read,
            )
            .map_err(|_| GateError::Invalid)?;
        let address = self
            .writer
            .resolve(session)
            .map_err(|_| GateError::Store)?
            .ok_or(GateError::Unavailable)?;
        if address.instance != *instance {
            return Err(GateError::Invalid);
        }
        let generation: Option<String> = self.writer.connection().query_row(
            "SELECT scope_generation FROM humanstop_sessions WHERE session_ref=?1 AND authority_generation=?2",
            params![session.0, self.authority.generation], |row| row.get(0),
        ).optional().map_err(|_|GateError::Store)?;
        Ok((address, generation.ok_or(GateError::Unavailable)?))
    }

    pub(crate) fn human_stop_held(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
    ) -> Result<bool, GateError> {
        let (address, generation) = self.resolve(identity, grants, session, instance)?;
        let Caller::Principal(principal) = identity.caller() else {
            return Err(GateError::Invalid);
        };
        let binding = ReceiptBinding {
            intent_id: "human-stop-read",
            principal: &principal.id.0,
            target_ref: &session.0,
            request_key: "human-stop-read",
            address: &address,
        };
        let db = self.writer.connection();
        if !scope_identity_valid(db, &binding, &generation, &self.authority.generation)? {
            return Err(GateError::Unavailable);
        }
        scope_held(db, &binding)
    }
}
