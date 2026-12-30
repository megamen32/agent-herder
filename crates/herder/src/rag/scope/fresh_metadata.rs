//! Fresh exact-key registration/revision observation, not a read capability.
//! The existing bounded resolver and all production callers remain unchanged.
use super::super::{
    metadata_paging::{
        exact::{CandidatePreparation, ExactRegistrationMetadata},
        MetadataPager,
    },
    SemanticOwner,
};
use super::{check_resolved_binding, current_revision};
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

// The protected-profile alternative now runs through resolve_exact_for_test
// and the shared original resolver strategy. This helper is only for
// isolated fictional revision fixtures, not a second protected resolver.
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
