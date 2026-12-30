//! Fresh exact-key registration/revision observation, not a read capability.
//! The existing bounded resolver and all production callers remain unchanged.
use super::super::{
    metadata_paging::{
        exact::{CandidatePreparation, ExactRegistrationMetadata, PendingRegistrationCandidate},
        MetadataPager,
    },
    SemanticOwner,
};
use super::{
    check_request, check_resolved_binding, current_revision, instance, opened, opened_matches,
    read_owner_store, verify_binding,
};
use crate::domain::address::SessionAddress;
use rusqlite::Connection;
use std::path::PathBuf;

/// A revision was observed under fresh protected owner and registration
/// evidence. It is not a SourcePermit, Record, callback token or read grant.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct ObservedRevision {
    revision: String,
    partial: bool,
}

/// Re-open the already authorized launcher profile using the exact same
/// private path guard, expected owner identity, database/gate verification,
/// and canonical registry/corpus checks as ordinary resolution. No fallback.
pub(super) fn observe_exact(
    expected: &SemanticOwner<'_>,
    pending: &PendingRegistrationCandidate,
    denied: &[PathBuf],
) -> Result<ObservedRevision, &'static str> {
    let path = expected.profile.ok_or("RAG current project unavailable")?;
    let owner = opened(path, denied)?;
    let address = &pending.registration().address;
    opened_matches(&owner, expected, address)?;
    let harness = expected.harness;
    check_request(&owner, harness, &address.native_session_id)?;
    let instance = instance(&owner);
    let store = read_owner_store(&owner)?;
    let tx = store
        .connection()
        .unchecked_transaction()
        .map_err(|_| "scope_unavailable")?;
    let pager = MetadataPager::new(
        &tx,
        &owner.owner.principal,
        &instance,
        &owner.generation,
        harness,
        denied,
    )?;
    let fresh = match pager.prepare_candidate(&address.native_session_id) {
        CandidatePreparation::PendingFreshResolution(candidate) => candidate,
        CandidatePreparation::Denied => return Err("RAG scope denied"),
        CandidatePreparation::Unavailable(reason) => return Err(reason),
    };
    if &fresh != pending {
        return Err("RAG scope changed");
    }
    let registration = fresh.registration();
    // Same real Writer/SessionRegistry resolution as resolve_with, not the
    // metadata reverse-binding check alone. All reads share the fresh tx.
    verify_binding(&store, &registration.session, &registration.address)?;
    finish_observation(&tx, registration)
}

fn observe_revision(
    db: &Connection,
    registration: &ExactRegistrationMetadata,
    resolved: Option<&SessionAddress>,
) -> Result<ObservedRevision, &'static str> {
    check_resolved_binding(resolved, &registration.address)?;
    finish_observation(db, registration)
}

fn finish_observation(
    db: &Connection,
    registration: &ExactRegistrationMetadata,
) -> Result<ObservedRevision, &'static str> {
    if db.is_autocommit() {
        return Err("RAG source identity mismatch");
    }
    let current = current_revision(db, &registration.session, &registration.address)?;
    if current.project != registration.project {
        return Err("RAG scope changed");
    }
    Ok(ObservedRevision {
        revision: current.revision,
        partial: current.partial,
    })
}

#[cfg(test)]
#[path = "fresh_metadata_tests.rs"]
mod tests;
