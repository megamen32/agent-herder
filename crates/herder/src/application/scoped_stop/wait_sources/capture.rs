use super::*;

impl DependencySource {
    pub(in super::super) fn capture(
        &self,
        identity: &ConnectionIdentity,
        session: &SessionRef,
        write: bool,
    ) -> Result<SessionProof> {
        self.capture_with_gate_error(identity, session, write, |_| "scope_unavailable")
    }

    pub(in super::super) fn capture_with_gate_error(
        &self,
        identity: &ConnectionIdentity,
        session: &SessionRef,
        write: bool,
        gate_error: fn(super::super::GateError) -> &'static str,
    ) -> Result<SessionProof> {
        let grants = self.grants(identity, session, write)?;
        let (address, generation) = self
            .authority
            .resolve_session_read(identity, &grants, session, &self.instance)
            .map_err(|_| "session_unavailable")?;
        let (_gate, writer) = self.authority.lock().map_err(gate_error)?;
        let proof = SessionProof {
            session_ref: session.0.clone(),
            owner: self.owner(&address),
            authority_ref: self.authority_ref()?,
            authority_generation: self.authority.generation.clone(),
            scope_generation: generation,
            stop_epochs: stop_epochs(writer.connection(), &session.0)?,
            native_turn: None,
        };
        self.validate_locked(&proof, &writer)?;
        Ok(proof)
    }
}
