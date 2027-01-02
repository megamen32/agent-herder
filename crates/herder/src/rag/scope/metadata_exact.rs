//! Exact immutable registration-key metadata lookup; not a source permit.
//! Reuse the already-pinned pager and its existing scoped ListingProofs.
//! No ordered candidate scan, additional proof-index load, native transcript,
//! word-index body or revision admission here.
use super::super::{
    authority::{workspace_allowed, workspace_project},
    valid_id, Record,
};
use super::{MetadataPager, UNAVAILABLE};
use crate::domain::address::{InstanceRef, SessionAddress, SessionRef};
use rusqlite::{params, Connection};
use std::path::PathBuf;

const DENIED: &str = "RAG scope denied";
const MISMATCH: &str = "RAG source identity mismatch";

// Existing immutable UNIQUE(node_ref, instance_id, native_session_id) key;
// same owner/generation predicates as the current bounded candidate query.
// Second row would indicate malformed storage, never another permitted hit.
const EXACT_SQL: &str = "SELECT b.session_ref,b.native_session_id
    FROM session_bindings b
    JOIN lineage l ON l.session_ref=b.session_ref
    JOIN humanstop_sessions h ON h.session_ref=b.session_ref
    WHERE l.creator_ref=?1 AND b.node_ref=?2 AND b.instance_id=?3
      AND h.authority_generation=?4 AND b.native_session_id=?5 LIMIT 2";
const REVERSE_SQL: &str = "SELECT node_ref,instance_id,native_session_id
    FROM session_bindings WHERE session_ref=?1 LIMIT 2";

/// Scoped registration metadata only. In particular, this is not Record,
/// DiscoveredSource or SourcePermit, and carries no corpus revision witness.
#[derive(Debug, PartialEq, Eq)]
pub(in super::super) struct ExactRegistrationMetadata {
    pub(in super::super) session: SessionRef,
    pub(in super::super) address: SessionAddress,
    pub(in super::super) project: PathBuf,
}

/// Candidate metadata bound to the exact pager scope. No owner profile,
/// revision witness, source permit, or read capability is carried here.
#[derive(Debug, PartialEq, Eq)]
pub(in super::super) struct PendingRegistrationCandidate {
    principal: String,
    generation: String,
    harness: String,
    metadata: ExactRegistrationMetadata,
}

/// This comparison alone can never authorize or complete a candidate.
#[derive(Debug, PartialEq, Eq)]
pub(in super::super) enum CandidateIdentity {
    MetadataMatchesOnly,
    Changed,
}

impl PendingRegistrationCandidate {
    pub(in super::super) fn registration(&self) -> &ExactRegistrationMetadata {
        &self.metadata
    }

    /// Compare only the metadata identity with the result of the ordinary
    /// fresh resolver. Its existing protected owner-profile, current store,
    /// canonical binding, revision and path checks are still indispensable.
    /// No resolver success or permit is manufactured here.
    pub(in super::super) fn compare_fresh_identity(
        &self,
        current: &Record,
        generation: &str,
    ) -> CandidateIdentity {
        if self.principal == current.principal
            && self.generation == generation
            && self.harness == current.harness
            && self.metadata.address.native_session_id == current.source
            && self.metadata.address == current.address
            && self.metadata.session == current.session_ref
            && self.metadata.project == current.project
        {
            CandidateIdentity::MetadataMatchesOnly
        } else {
            CandidateIdentity::Changed
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(in super::super) enum CandidatePreparation {
    PendingFreshResolution(PendingRegistrationCandidate),
    Denied,
    Unavailable(&'static str),
}

impl MetadataPager<'_> {
    /// Prepare one exact-key candidate without scanning the bounded newest
    /// page. Even a verified beyond-page binding remains pending; the current
    /// resolver can still deny it. Never call this in place of resolve_with.
    pub(in super::super) fn prepare_candidate(&self, native: &str) -> CandidatePreparation {
        match self.exact_metadata(native) {
            Ok(Some(metadata)) => {
                CandidatePreparation::PendingFreshResolution(PendingRegistrationCandidate {
                    principal: self.candidates.principal.to_owned(),
                    generation: self.candidates.generation.to_owned(),
                    harness: self.harness.to_owned(),
                    metadata,
                })
            }
            Ok(None) | Err(DENIED) => CandidatePreparation::Denied,
            Err(reason) => CandidatePreparation::Unavailable(reason),
        }
    }

    /// Resolve only the requested literal native binding key under this same
    /// pager's owner/instance/generation/harness and workspace exclusions.
    /// No alias parsing, registration adoption or fallback to another owner.
    /// Missing or unproved bindings return None; malformed identity/store
    /// errors are explicit failures. A later real SourcePermit must retain
    /// its existing fresh store identity, exact resolution and revision gates.
    pub(in super::super) fn exact_metadata(
        &self,
        native_id: &str,
    ) -> Result<Option<ExactRegistrationMetadata>, &'static str> {
        if self.candidates.db.is_autocommit() {
            return Err(UNAVAILABLE);
        }
        if !valid_id(native_id) {
            return Err(DENIED);
        }
        let Some(session) = exact_candidate(
            self.candidates.db,
            self.candidates.principal,
            self.candidates.instance,
            self.candidates.generation,
            native_id,
        )?
        else {
            return Ok(None);
        };
        // Same exact proof object as the pager and same project filters as
        // existing semantic discovery; no alternative grant predicate.
        if !self.proofs.member(&session).map_err(|_| UNAVAILABLE)?
            || !workspace_allowed(self.candidates.db, &session, self.denied)?
        {
            return Ok(None);
        }
        let address = SessionAddress {
            instance: self.candidates.instance.clone(),
            native_session_id: native_id.to_owned(),
        };
        // This is a metadata round-trip, not a replacement for Writer::resolve
        // (which additionally verifies the real store schema on fresh reads).
        check_reverse_binding(self.candidates.db, &session, &address)?;
        let project = workspace_project(self.candidates.db, &session)?;
        Ok(Some(ExactRegistrationMetadata {
            session,
            address,
            project,
        }))
    }
}

pub(in super::super) fn exact_candidate(
    db: &Connection,
    principal: &str,
    instance: &InstanceRef,
    generation: &str,
    native_id: &str,
) -> Result<Option<SessionRef>, &'static str> {
    let mut statement = db.prepare(EXACT_SQL).map_err(|_| UNAVAILABLE)?;
    let mut rows = statement
        .query(params![
            principal,
            instance.node.0,
            instance.instance_id,
            generation,
            native_id
        ])
        .map_err(|_| UNAVAILABLE)?;
    let Some(row) = rows.next().map_err(|_| UNAVAILABLE)? else {
        return Ok(None);
    };
    let session: String = row.get(0).map_err(|_| UNAVAILABLE)?;
    let native: String = row.get(1).map_err(|_| UNAVAILABLE)?;
    if rows.next().map_err(|_| UNAVAILABLE)?.is_some() || !valid_id(&session) || native != native_id
    {
        return Err(MISMATCH);
    }
    Ok(Some(SessionRef(session)))
}

fn check_reverse_binding(
    db: &Connection,
    session: &SessionRef,
    address: &SessionAddress,
) -> Result<(), &'static str> {
    let mut statement = db.prepare(REVERSE_SQL).map_err(|_| UNAVAILABLE)?;
    let mut rows = statement.query([&session.0]).map_err(|_| UNAVAILABLE)?;
    let Some(row) = rows.next().map_err(|_| UNAVAILABLE)? else {
        return Err(MISMATCH);
    };
    let node: String = row.get(0).map_err(|_| UNAVAILABLE)?;
    let instance: String = row.get(1).map_err(|_| UNAVAILABLE)?;
    let native: String = row.get(2).map_err(|_| UNAVAILABLE)?;
    if rows.next().map_err(|_| UNAVAILABLE)?.is_some()
        || ![&node, &instance, &native]
            .into_iter()
            .all(|key| valid_id(key))
        || node != address.instance.node.0
        || instance != address.instance.instance_id
        || native != address.native_session_id
    {
        return Err(MISMATCH);
    }
    Ok(())
}

#[cfg(test)]
#[path = "metadata_exact_tests.rs"]
pub(in super::super) mod tests;
