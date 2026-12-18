//! Session resolution and HumanStop hold lookups for the scoped gate.
use super::*;

impl ScopedAuthority {
    /// Resolve only fresh, scope-provisioned sessions through this authority.
    pub fn resolve_session(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &crate::domain::address::InstanceRef,
    ) -> Result<(crate::domain::address::SessionAddress, String), GateError> {
        self.resolve_session_for_action(identity, grants, session, instance, Action::Write)
    }

    /// Read authorization is independent of write authorization and still
    /// requires a verified scoped binding in the authoritative store.
    pub fn resolve_session_read(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &crate::domain::address::InstanceRef,
    ) -> Result<(crate::domain::address::SessionAddress, String), GateError> {
        self.resolve_session_for_action(identity, grants, session, instance, Action::Read)
    }

    /// Read the authoritative HumanStop state for one exact authorized session.
    /// Native status is intentionally irrelevant: only the pinned store's
    /// global, inherited and session scopes determine `held`.
    pub fn human_stop_held(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &crate::domain::address::InstanceRef,
    ) -> Result<bool, GateError> {
        identity
            .authorize(
                grants,
                &PrivateResource::Session(session.clone()),
                Action::Read,
            )
            .map_err(|_| GateError::Invalid)?;
        self.list_read()?
            .human_stop_held(identity, grants, session, instance)
    }

    pub(super) fn resolve_session_for_action(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &crate::domain::address::InstanceRef,
        action: Action,
    ) -> Result<(crate::domain::address::SessionAddress, String), GateError> {
        identity
            .authorize(grants, &PrivateResource::Session(session.clone()), action)
            .map_err(|_| GateError::Invalid)?;
        // Resolving a binding is a read. It never contends with the exclusive
        // write gate, so a slow adapter in a native handoff cannot make an
        // unrelated session unreadable. The mutation rechecks under the gate.
        let writer = self.read_snapshot()?;
        use crate::application::target::SessionRegistry;
        let address = writer
            .resolve(session)
            .map_err(|_| GateError::Unavailable)?
            .ok_or(GateError::Invalid)?;
        if &address.instance != instance {
            return Err(GateError::Invalid);
        }
        let scope: Option<String> = writer.connection().query_row("SELECT scope_generation FROM humanstop_sessions WHERE session_ref=?1 AND authority_generation=?2", params![session.0,self.generation], |r|r.get(0)).optional().map_err(|_|GateError::Store)?;
        Ok((address, scope.ok_or(GateError::Invalid)?))
    }
}
