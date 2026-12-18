use super::*;

impl DependencySource {
    pub(in super::super) fn capture(
        &self,
        identity: &ConnectionIdentity,
        session: &SessionRef,
        write: bool,
    ) -> Result<SessionProof> {
        self.capture_inner(identity, session, write, false)
    }

    /// Observation only. The action path revalidates the proof under the gate.
    pub(in super::super) fn capture_watch(
        &self,
        identity: &ConnectionIdentity,
        session: &SessionRef,
    ) -> Result<SessionProof> {
        self.capture_inner(identity, session, true, true)
    }

    fn capture_inner(
        &self,
        identity: &ConnectionIdentity,
        session: &SessionRef,
        write: bool,
        passive: bool,
    ) -> Result<SessionProof> {
        let grants = self.grants(identity, session, write)?;
        let (address, generation) = self
            .authority
            .resolve_session_read(identity, &grants, session, &self.instance)
            .map_err(|_| "session_unavailable")?;
        let (_gate, writer) = if passive {
            let reader = self.authority.read_snapshot().map_err(|_| "scope_unavailable")?;
            reader.connection().execute_batch("BEGIN").map_err(|_| "store_unavailable")?;
            (None, reader)
        } else {
            let (gate, writer) = self.authority.lock().map_err(|_| "scope_unavailable")?;
            (Some(gate), writer)
        };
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
