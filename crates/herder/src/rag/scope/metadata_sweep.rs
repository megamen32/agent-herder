//! Bounded registration-metadata sweep. The candidate-row budget includes every lookahead and
//! is not a claim about SQLite's internal scan work. No transcript read,
//! SourcePermit or authority change.
use crate::domain::address::{InstanceRef, SessionRef};
use rusqlite::Connection;

use super::{
    metadata_paging::{CandidatePager, PageRequest, RegistrationPage},
    REGISTRY_LIMIT,
};

const MAX_PAGES: usize = 4;
const MAX_CANDIDATE_ROWS: usize = MAX_PAGES * (REGISTRY_LIMIT + 1);
const INVALID_BUDGET: &str = "invalid RAG metadata sweep budget";
const INVALID_PAGE: &str = "RAG registration page unavailable";

#[derive(Clone, Copy)]
pub(super) struct SweepBudget {
    pub(super) page_size: usize,
    pub(super) max_pages: usize,
    /// Limit on SQL candidate rows returned, including lookahead witnesses.
    pub(super) max_candidate_rows: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum SweepEnd {
    /// Exact tail of this pinned metadata snapshot only, not full index coverage.
    SnapshotTail,
    IncompletePageBudget,
    IncompleteCandidateBudget,
    Unavailable(&'static str),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct MetadataSweep {
    pub(super) pages_attempted: usize,
    pub(super) candidate_rows: usize,
    pub(super) examined: usize,
    pub(super) members: usize,
    pub(super) end: SweepEnd,
}

impl MetadataSweep {
    fn new() -> Self {
        Self {
            pages_attempted: 0,
            candidate_rows: 0,
            examined: 0,
            members: 0,
            end: SweepEnd::Unavailable(INVALID_PAGE),
        }
    }

    /// Do not count any inconsistent page or let a missing cursor imply tail.
    pub(super) fn account_page<T>(
        &mut self,
        page: &RegistrationPage<'_, '_, T>,
        limit: usize,
        remaining: usize,
    ) -> Result<(), &'static str> {
        if page.examined > limit
            || page.members.len() > page.examined
            || page.has_more != page.next.is_some()
            || (page.has_more && page.examined != limit)
        {
            self.end = SweepEnd::Unavailable(INVALID_PAGE);
            return Err(INVALID_PAGE);
        }
        let rows = page.examined + usize::from(page.has_more);
        if rows > remaining {
            self.end = SweepEnd::Unavailable(INVALID_PAGE);
            return Err(INVALID_PAGE);
        }
        self.candidate_rows += rows;
        self.examined += page.examined;
        self.members += page.members.len();
        Ok(())
    }
}

/// Bounded internal driver only. An error stops this sweep; it cannot start
/// again at the first page or yield an apparently complete metadata report.
#[cfg(test)]
pub(super) fn sweep(
    pager: &super::metadata_paging::MetadataPager<'_>,
    budget: SweepBudget,
) -> MetadataSweep {
    sweep_pages(
        budget,
        |request, limit| pager.page(request, limit),
        |_| Ok(()),
    )
}

fn sweep_pages<'p, 'a: 'p, T>(
    budget: SweepBudget,
    mut read_page: impl FnMut(
        PageRequest<'_, 'p, 'a>,
        usize,
    ) -> Result<RegistrationPage<'p, 'a, T>, &'static str>,
    mut visit_page: impl FnMut(Vec<T>) -> Result<(), &'static str>,
) -> MetadataSweep {
    let mut report = MetadataSweep::new();
    if !(1..=REGISTRY_LIMIT).contains(&budget.page_size)
        || !(1..=MAX_PAGES).contains(&budget.max_pages)
        || !(1..=MAX_CANDIDATE_ROWS).contains(&budget.max_candidate_rows)
    {
        report.end = SweepEnd::Unavailable(INVALID_BUDGET);
        return report;
    }
    let mut cursor = None;
    loop {
        if report.pages_attempted == budget.max_pages {
            report.end = SweepEnd::IncompletePageBudget;
            return report;
        }
        let remaining = budget.max_candidate_rows - report.candidate_rows;
        // Reserve a row for lookahead before querying, even if the page
        // ultimately turns out to be the exact tail. No zero-sized page.
        if remaining < 2 {
            report.end = SweepEnd::IncompleteCandidateBudget;
            return report;
        }
        let limit = budget.page_size.min(remaining - 1);
        let request = if report.pages_attempted == 0 {
            PageRequest::First
        } else {
            PageRequest::Continue(cursor.as_ref())
        };
        report.pages_attempted += 1;
        let page = match read_page(request, limit) {
            Ok(page) => page,
            Err(reason) => {
                report.end = SweepEnd::Unavailable(reason);
                return report;
            }
        };
        if let Err(reason) = report.account_page(&page, limit, remaining) {
            report.end = SweepEnd::Unavailable(reason);
            return report;
        }
        if let Err(reason) = visit_page(page.members) {
            report.end = SweepEnd::Unavailable(reason);
            return report;
        }
        if !page.has_more {
            report.end = SweepEnd::SnapshotTail;
            return report;
        }
        cursor = page.next;
    }
}

const STOPPED: &str = "registration_walk_budget";

/// Visit raw registrations on the caller's pinned, authorized read snapshot.
/// The callback must apply membership and exact binding checks; this walk
/// grants nothing. The returned flag means partial (row, page or time budget).
/// The rowid is only a recency hint for refresh ordering, never a cursor.
pub fn walk_registration_candidates(
    db: &Connection,
    principal: &str,
    instance: &InstanceRef,
    generation: &str,
    should_stop: impl Fn() -> bool,
    mut visit: impl FnMut(SessionRef, &str, i64) -> Result<(), &'static str>,
) -> Result<bool, &'static str> {
    let pager = CandidatePager {
        db,
        principal,
        instance,
        generation,
    };
    let report = sweep_pages(
        SweepBudget {
            page_size: REGISTRY_LIMIT,
            max_pages: MAX_PAGES,
            max_candidate_rows: MAX_CANDIDATE_ROWS,
        },
        |request, limit| {
            if should_stop() {
                return Err(STOPPED);
            }
            match pager.page(request, limit) {
                Err("scope_unavailable") if should_stop() => Err(STOPPED),
                other => other,
            }
        },
        |candidates| {
            for (session, native, rowid) in candidates {
                if should_stop() {
                    return Err(STOPPED);
                }
                match visit(session, &native, rowid) {
                    Err("scope_unavailable") if should_stop() => return Err(STOPPED),
                    outcome => outcome?,
                }
            }
            Ok(())
        },
    );
    match report.end {
        SweepEnd::SnapshotTail => Ok(false),
        SweepEnd::IncompletePageBudget
        | SweepEnd::IncompleteCandidateBudget
        | SweepEnd::Unavailable(STOPPED) => Ok(true),
        SweepEnd::Unavailable(reason) => Err(reason),
    }
}
