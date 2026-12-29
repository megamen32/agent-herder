use super::*;

/// What a session proof is taken for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Purpose {
    /// The proof guards an action (a send, a wake): a stop refuses it.
    Act,
    /// A wait looks at the turn before acting on it: a stop refuses it.
    Watch,
    /// The parent callback only reports what the turn did, and never acts.
    Observe,
}

/// Pure: does a person's stop refuse a proof taken for `purpose`?
pub(super) fn stop_blocks_read(purpose: Purpose) -> bool {
    !matches!(purpose, Purpose::Observe)
}

impl DependencySource {
    pub(in super::super) fn capture(
        &self,
        identity: &ConnectionIdentity,
        session: &SessionRef,
        write: bool,
    ) -> Result<SessionProof> {
        self.capture_inner(identity, session, write, false, Purpose::Act)
    }

    /// Observation for the parent callback: also a stopped session's turn.
    pub(in super::super) fn capture_observation(
        &self,
        identity: &ConnectionIdentity,
        session: &SessionRef,
    ) -> Result<SessionProof> {
        self.capture_inner(identity, session, false, false, Purpose::Observe)
    }

    /// Observation only. The action path revalidates the proof under the gate.
    pub(in super::super) fn capture_watch(
        &self,
        identity: &ConnectionIdentity,
        session: &SessionRef,
    ) -> Result<SessionProof> {
        self.capture_inner(identity, session, true, true, Purpose::Watch)
    }

    fn capture_inner(
        &self,
        identity: &ConnectionIdentity,
        session: &SessionRef,
        write: bool,
        passive: bool,
        purpose: Purpose,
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
        self.validate_with(&proof, &writer, stop_blocks_read(purpose))?;
        Ok(proof)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_only_the_callback_observation_reads_a_stopped_session() {
        for (purpose, blocks) in [(Purpose::Act, true), (Purpose::Watch, true), (Purpose::Observe, false)] {
            assert_eq!(stop_blocks_read(purpose), blocks, "{purpose:?}");
        }
    }
}
