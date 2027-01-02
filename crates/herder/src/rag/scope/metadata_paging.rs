//! Bounded keyset traversal of registration metadata in one pinned read
//! transaction. Never a source permit: the existing exact binding resolution,
//! workspace/revision checks and fresh authority are still required before
//! any content read or index effect.
use super::{authority::workspace_allowed, supports_semantic, valid_id, REGISTRY_LIMIT};
use crate::{
    application::scoped_stop::registration::ListingProofs,
    domain::address::{InstanceRef, SessionAddress, SessionRef},
};
use rusqlite::{params, Connection, Transaction};
use std::path::PathBuf;

// The existing immutable UNIQUE(node_ref, instance_id, native_session_id)
// binding key supports exclusive range continuation, not a rowid or time
// cursor. Keep exact owner/instance/generation predicates in every page.
const PAGE_SQL: &str = "SELECT b.session_ref,b.native_session_id,b.rowid
    FROM session_bindings b
    JOIN lineage l ON l.session_ref=b.session_ref
    JOIN humanstop_sessions h ON h.session_ref=b.session_ref
    WHERE l.creator_ref=?1 AND b.node_ref=?2 AND b.instance_id=?3
      AND h.authority_generation=?4 AND b.native_session_id>?5
    ORDER BY b.native_session_id LIMIT ?6";
const UNAVAILABLE: &str = "scope_unavailable";
const INVALID_CURSOR: &str = "RAG registration cursor unavailable";

pub(super) type Candidate = (SessionRef, String, i64);

/// Traversal only; callers apply their existing member policy (lexical
/// owner search also supports explicitly enrolled sessions).
pub(super) struct CandidatePager<'a> {
    pub(super) db: &'a Connection,
    pub(super) principal: &'a str,
    pub(super) instance: &'a InstanceRef,
    pub(super) generation: &'a str,
}

/// The caller must already hold the existing verified owner snapshot and its
/// read transaction. Borrowing the transaction keeps all pages/proofs on that
/// snapshot; the pager cannot outlive or commit it. The proof index is loaded
/// once, exactly as for registered_visible, rather than rescanned per page.
#[allow(dead_code)]
pub(super) struct MetadataPager<'a> {
    candidates: CandidatePager<'a>,
    harness: &'a str,
    denied: &'a [PathBuf],
    proofs: ListingProofs<'a>,
}

/// Only this precise pager can supply its exclusive continuation. The token
/// is intentionally not serializable, a caller-provided string or a grant.
pub(super) struct RegistrationCursor<'p, 'a> {
    pager: &'p CandidatePager<'a>,
    after: String,
}

pub(super) enum PageRequest<'c, 'p, 'a> {
    First,
    Continue(Option<&'c RegistrationCursor<'p, 'a>>),
}

pub(super) struct RegistrationPage<'p, 'a, T> {
    /// Registration candidates examined, not a count of visible sessions.
    pub(super) examined: usize,
    /// Raw candidates or projected metadata, never permission to read text.
    pub(super) members: Vec<T>,
    /// Explicit lookahead witness; a missing continuation must not look like the tail.
    pub(super) has_more: bool,
    /// None means tail of this snapshot only, not complete corpus coverage.
    pub(super) next: Option<RegistrationCursor<'p, 'a>>,
}

#[allow(dead_code)]
pub(super) type MetadataPage<'p, 'a> = RegistrationPage<'p, 'a, (SessionRef, SessionAddress)>;

impl<'a> CandidatePager<'a> {
    pub(super) fn page<'p>(
        &'p self,
        request: PageRequest<'_, 'p, 'a>,
        limit: usize,
    ) -> Result<RegistrationPage<'p, 'a, Candidate>, &'static str> {
        if self.db.is_autocommit() {
            return Err(UNAVAILABLE);
        }
        let after = match request {
            PageRequest::First => "",
            PageRequest::Continue(Some(cursor))
                if std::ptr::eq(self, cursor.pager) && !cursor.after.is_empty() =>
            {
                cursor.after.as_str()
            }
            PageRequest::Continue(_) => return Err(INVALID_CURSOR),
        };
        let (candidates, more) = read_candidates(
            self.db,
            self.principal,
            self.instance,
            self.generation,
            after,
            limit,
        )?;
        // Advance on the last examined candidate, never the last accepted
        // member; otherwise an empty proof-filtered page could stall or skip.
        let next = if more {
            let last = candidates.last().ok_or(INVALID_CURSOR)?.1.clone();
            Some(RegistrationCursor {
                pager: self,
                after: last,
            })
        } else {
            None
        };
        Ok(RegistrationPage {
            examined: candidates.len(),
            members: candidates,
            has_more: more,
            next,
        })
    }
}

#[allow(dead_code)]
impl<'a> MetadataPager<'a> {
    pub(super) fn new(
        snapshot: &'a Transaction<'_>,
        principal: &'a str,
        instance: &'a InstanceRef,
        generation: &'a str,
        harness: &'a str,
        denied: &'a [PathBuf],
    ) -> Result<Self, &'static str> {
        let db: &'a Connection = snapshot;
        if db.is_autocommit() {
            return Err(UNAVAILABLE);
        }
        if !supports_semantic(harness) {
            return Err("RAG scope denied");
        }
        let proofs = ListingProofs::load(db, principal, instance, generation, harness)
            .map_err(|_| UNAVAILABLE)?;
        Ok(Self {
            candidates: CandidatePager {
                db,
                principal,
                instance,
                generation,
            },
            harness,
            denied,
            proofs,
        })
    }

    pub(super) fn page<'p>(
        &'p self,
        request: PageRequest<'_, 'p, 'a>,
        limit: usize,
    ) -> Result<MetadataPage<'p, 'a>, &'static str> {
        let RegistrationPage {
            examined,
            members: candidates,
            has_more: more,
            next,
        } = self.candidates.page(request, limit)?;
        let mut members = Vec::new();
        for (session, native, _) in candidates {
            if !self.proofs.member(&session).map_err(|_| UNAVAILABLE)?
                || !valid_id(&native)
                || !workspace_allowed(self.candidates.db, &session, self.denied)?
            {
                continue;
            }
            members.push((
                session,
                SessionAddress {
                    instance: self.candidates.instance.clone(),
                    native_session_id: native,
                },
            ));
        }
        Ok(RegistrationPage {
            examined,
            members,
            has_more: more,
            next,
        })
    }
}

/// A bounded metadata query only. The extra row is a tail witness, not a
/// member. Refuse non-increasing/malformed keys (even in the lookahead row)
/// rather than advancing through an ambiguous binding.
fn read_candidates(
    db: &Connection,
    principal: &str,
    instance: &InstanceRef,
    generation: &str,
    after: &str,
    limit: usize,
) -> Result<(Vec<Candidate>, bool), &'static str> {
    if !(1..=REGISTRY_LIMIT).contains(&limit) {
        return Err(INVALID_CURSOR);
    }
    let bound = i64::try_from(limit + 1).map_err(|_| INVALID_CURSOR)?;
    let mut statement = db.prepare_cached(PAGE_SQL).map_err(|_| UNAVAILABLE)?;
    let mut rows = statement
        .query_map(
            params![
                principal,
                instance.node.0,
                instance.instance_id,
                generation,
                after,
                bound
            ],
            |r| Ok((SessionRef(r.get(0)?), r.get::<_, String>(1)?, r.get(2)?)),
        )
        .map_err(|_| UNAVAILABLE)?
        .collect::<rusqlite::Result<Vec<Candidate>>>()
        .map_err(|_| UNAVAILABLE)?;
    let mut previous = after;
    for (_, native, _) in &rows {
        if native.as_str() <= previous {
            return Err(INVALID_CURSOR);
        }
        previous = native;
    }
    let more = rows.len() > limit;
    rows.truncate(limit);
    Ok((rows, more))
}

// Exact key metadata lookup reuses the pinned scope and proofs.
#[allow(dead_code)]
#[path = "metadata_exact.rs"]
pub(super) mod exact;

#[cfg(test)]
#[path = "metadata_paging_tests.rs"]
mod tests;
