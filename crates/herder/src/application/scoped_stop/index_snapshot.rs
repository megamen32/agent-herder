//! Derived search data uses the same fenced authority as session resolution.
use super::*;
use crate::{application::target::SessionRegistry, domain::address::InstanceRef, search::index};
#[path = "index_outcome.rs"] mod outcome;

impl ScopedAuthority {
    /// Index an observed transcript only for an exactly bound, readable session.
    /// A v3 store must be explicitly migrated by its provisioner, never by a read.
    pub fn index_transcript_snapshot(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
        snapshot_id: &str,
        content: &str,
        truncated: bool,
    ) -> Result<index::IndexOutcome, GateError> {
        self.index_transcript_snapshot_inner(
            identity,
            grants,
            session,
            instance,
            snapshot_id,
            content,
            truncated,
            None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn index_transcript_snapshot_at(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
        snapshot_id: &str,
        content: &str,
        truncated: bool,
        expected: &crate::search::messages::ObservationRevision,
    ) -> Result<index::IndexOutcome, GateError> {
        self.index_transcript_snapshot_inner(
            identity,
            grants,
            session,
            instance,
            snapshot_id,
            content,
            truncated,
            None,
            Some(expected),
        )
    }

    /// Keep a bounded opaque prefix separate from complete native records.
    /// Only the record content is eligible for normalized message observation.
    #[allow(clippy::too_many_arguments)]
    pub fn index_transcript_snapshot_parts_at(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
        snapshot_id: &str,
        normalized_content: &str,
        opaque_content: &str,
        truncated: bool,
        expected: &crate::search::messages::ObservationRevision,
    ) -> Result<index::IndexOutcome, GateError> {
        self.index_transcript_snapshot_inner(
            identity, grants, session, instance, snapshot_id, normalized_content,
            truncated, Some(opaque_content), Some(expected),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn index_transcript_snapshot_inner(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
        snapshot_id: &str,
        content: &str,
        truncated: bool,
        opaque_content: Option<&str>,
        expected: Option<&crate::search::messages::ObservationRevision>,
    ) -> Result<index::IndexOutcome, GateError> {
        identity
            .authorize(
                grants,
                &PrivateResource::Session(session.clone()),
                Action::Read,
            )
            .map_err(|_| GateError::Invalid)?;
        let wait = if let Some(deadline) = crate::search::deadline::current() {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Err(GateError::Busy);
            }
            left.min(Self::INDEX_WAIT)
        } else {
            Self::INDEX_WAIT
        };
        let (_gate, mut writer) = self.lock_bounded(wait)?;
        let address = writer
            .resolve(session)
            .map_err(|_| GateError::Unavailable)?
            .ok_or(GateError::Invalid)?;
        if &address.instance != instance || snapshot_id.is_empty() {
            return Err(GateError::Invalid);
        }
        let valid: bool = writer.connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM humanstop_sessions WHERE session_ref=?1 AND authority_generation=?2)",
            params![session.0, self.generation], |r| r.get(0))
            .map_err(|_| GateError::Store)?;
        let version: i64 = writer
            .connection()
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .map_err(|_| GateError::Store)?;
        if !valid || !matches!(version, 4 | 5) {
            return Err(GateError::Invalid);
        }
        let key = index::canonical_session_ref(&address).map_err(|_| GateError::Store)?;
        if let Some(expected) = expected {
            crate::search::messages::check_observation_revision(
                writer.connection(),
                &key,
                expected,
            )
            .map_err(|_| GateError::Store)?;
        }
        if version == 5 {
            let observed = crate::search::observation::transcript_observation_with_truncation(
                content.as_bytes(),
                truncated,
            );
            let has_safe_rows =
                !truncated || observed.messages.iter().any(|row| !row.positional_id);
            if observed.recognized && has_safe_rows {
                // ACL, binding, schema and generation were verified while
                // holding this exact gate. Keep it through the indexed commit.
                return Self::observe_messages_locked(
                    &mut writer,
                    &key,
                    &observed.messages,
                    !truncated,
                    false,
                    expected,
                )
                .map(|changed| outcome::snapshot_outcome(observed.messages.len(), &changed))
                .map_err(|_| GateError::Store);
            }
        }
        index::update_session(
            writer.connection_mut(),
            &address,
            snapshot_id,
            opaque_content.unwrap_or(content),
            truncated,
        )
        .map_err(|_| GateError::Store)
    }
}
