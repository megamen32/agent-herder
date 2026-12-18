use super::access::{authorize, binding};
use crate::{
    auth::identity::{ConnectionIdentity, Grant},
    domain::address::{InstanceRef, SessionRef},
    search::{
        index::canonical_session_ref,
        messages::{self, IndexedMessage},
        observation,
    },
};
use crate::application::scoped_stop::ScopedAuthority;

impl ScopedAuthority {
    /// Cache an observed page, never fetch a provider or change an old tool's result.
    pub fn observe_session_messages(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
        rows: &[IndexedMessage],
        complete: bool,
    ) -> Result<usize, &'static str> {
        let rows: Vec<_> = rows
            .iter()
            .cloned()
            .map(|message| observation::ObservedMessage {
                message,
                finality_known: true,
                positional_id: false,
            })
            .collect();
        self.observe_messages_inner(
            identity, grants, session, instance, &rows, complete, false, None,
        )
    }

    pub fn observe_message_observations(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
        rows: &[observation::ObservedMessage],
        complete: bool,
    ) -> Result<usize, &'static str> {
        self.observe_messages_inner(
            identity, grants, session, instance, rows, complete, false, None,
        )
    }

    /// Capture the exact index revision before native I/O. Reads do not hold
    /// the writer gate; the subsequent write compares this token under its gate.
    pub fn message_observation_revision(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
    ) -> Result<messages::ObservationRevision, &'static str> {
        authorize(identity, grants, session)?;
        let writer = self.read_snapshot().map_err(|_| "index_unavailable")?;
        writer
            .connection()
            .execute_batch("BEGIN DEFERRED")
            .map_err(|_| "index_unavailable")?;
        let address = binding(&writer, session, instance, &self.generation)?;
        let version: i64 = writer
            .connection()
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(|_| "index_unavailable")?;
        if !matches!(version, 4 | 5) {
            return Err("index_unavailable");
        }
        let key = canonical_session_ref(&address).map_err(|_| "index_unavailable")?;
        messages::observation_revision(writer.connection(), &key).map_err(|error| error.code())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn observe_message_observations_at(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
        rows: &[observation::ObservedMessage],
        complete: bool,
        expected: &messages::ObservationRevision,
    ) -> Result<usize, &'static str> {
        self.observe_messages_inner(
            identity,
            grants,
            session,
            instance,
            rows,
            complete,
            false,
            Some(expected),
        )
    }

    /// Add terminal metadata from bounded native turns, retaining native IDs.
    /// A proven later answer may extend a sparse observation with partial coverage.
    pub fn enrich_session_messages(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
        rows: &[IndexedMessage],
    ) -> Result<usize, &'static str> {
        let rows: Vec<_> = rows
            .iter()
            .cloned()
            .map(|message| observation::ObservedMessage {
                message,
                finality_known: true,
                positional_id: false,
            })
            .collect();
        self.observe_messages_inner(
            identity, grants, session, instance, &rows, false, true, None,
        )
    }

    /// Commit optional enrichment only if its before-I/O revision still holds.
    #[allow(clippy::too_many_arguments)]
    pub fn enrich_session_messages_at(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
        rows: &[IndexedMessage],
        expected: &messages::ObservationRevision,
    ) -> Result<usize, &'static str> {
        let rows: Vec<_> = rows
            .iter()
            .cloned()
            .map(|message| observation::ObservedMessage {
                message,
                finality_known: true,
                positional_id: false,
            })
            .collect();
        self.observe_messages_inner(
            identity,
            grants,
            session,
            instance,
            &rows,
            false,
            true,
            Some(expected),
        )
    }

    pub fn observe_transcript(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
        bytes: &[u8],
        complete: bool,
    ) -> Result<usize, &'static str> {
        let observed = observation::transcript_observation_with_truncation(bytes, !complete);
        if !observed.recognized {
            return Ok(0);
        }
        self.observe_message_observations(
            identity,
            grants,
            session,
            instance,
            &observed.messages,
            complete,
        )
    }
}
