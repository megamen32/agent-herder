//! Fresh exact-key registration/revision observation, not a read capability.
//! The existing bounded resolver and all production callers remain unchanged.
use super::super::{
    corpus,
    metadata_paging::{
        exact::{CandidatePreparation, ExactRegistrationMetadata, PendingRegistrationCandidate},
        MetadataPager,
    },
    SemanticOwner,
};
use super::{instance, opened, opened_matches, SessionRegistry};
use crate::{domain::address::SessionAddress, search::index::canonical_session_ref};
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
    if !super::super::supports_semantic(harness)
        || !super::super::super::indexing::enabled(harness)
        || !super::super::valid_id(&address.native_session_id)
    {
        return Err("RAG scope denied");
    }
    let instance = instance(&owner);
    let store = owner
        .authority
        .read_snapshot()
        .map_err(|_| "scope_unavailable")?;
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
    let resolved = store
        .resolve(&registration.session)
        .map_err(|_| "scope_unavailable")?;
    observe_revision(&tx, registration, resolved.as_ref())
}

fn observe_revision(
    db: &Connection,
    registration: &ExactRegistrationMetadata,
    resolved: Option<&SessionAddress>,
) -> Result<ObservedRevision, &'static str> {
    if db.is_autocommit() || resolved != Some(&registration.address) {
        return Err("RAG source identity mismatch");
    }
    corpus::schema_ready(db)?;
    let key = canonical_session_ref(&registration.address).map_err(|_| "scope_unavailable")?;
    let (revision, partial) = corpus::revision(db, &key)?.ok_or(corpus::NO_TEXT)?;
    Ok(ObservedRevision { revision, partial })
}

#[cfg(test)]
#[path = "fresh_metadata_tests.rs"]
mod tests;
