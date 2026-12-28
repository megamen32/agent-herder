use super::*;

/// Result of applying one session's current source snapshot to the index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexOutcome {
    /// The saved snapshot ID already matched; no FTS or state row changed.
    Unchanged,
    /// Only the specified session's document and snapshot ID were replaced.
    Updated,
    /// An opaque source cannot replace an existing normalized observation.
    Skipped,
}

/// Completeness of the ACL-visible indexed corpus for a search page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchCoverage {
    Complete,
    Partial,
}

/// One authorized session match for a browser search feed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SearchHit {
    pub session: SessionAddress,
    pub excerpt: String,
}

/// A bounded page whose hit count and pagination are scoped to the ACL allowlist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SearchPage {
    pub hits: Vec<SearchHit>,
    /// Exact for complete coverage; a lower bound when coverage is partial.
    pub total_hits: usize,
    pub next_offset: Option<usize>,
    pub coverage: SearchCoverage,
}
