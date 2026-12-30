//! Private bounded registration-metadata sweep over one existing pager.
//! Counts only member/project-qualified metadata, not visible, indexed or
//! refused sessions. The candidate-row budget includes every lookahead and
//! is not a claim about SQLite's internal scan work. No transcript read,
//! SourcePermit, indexing or public coverage/authority change.
use super::{
    metadata_paging::{MetadataPage, MetadataPager, PageRequest},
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
    pub(super) fn account_page(
        &mut self,
        page: &MetadataPage<'_, '_>,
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
pub(super) fn sweep(pager: &MetadataPager<'_>, budget: SweepBudget) -> MetadataSweep {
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
        let page = match pager.page(request, limit) {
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
        if !page.has_more {
            report.end = SweepEnd::SnapshotTail;
            return report;
        }
        cursor = page.next;
    }
}
