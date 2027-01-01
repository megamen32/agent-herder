use super::*;

/// How many of our own registered sessions one answer looks at.
pub(in super::super) const REGISTRY_LIMIT: usize = herder::rag::scope::REGISTRY_LIMIT;
/// How many rows a harness, or the search index, is asked for at once.
pub(in super::super) const NATIVE_PAGE: usize = 256;
pub(in super::super) const PAGE_SIZE: usize = 50;
pub(in super::super) const REFRESH_LIMIT: usize = 4;
/// A search answers within 20 s, and one long remote transcript takes 7 of them.
pub(in super::super) const REFRESH_TIME: std::time::Duration = std::time::Duration::from_secs(3);
pub(in super::super) const SEARCH_TEXT_LIMIT: usize = 1024 * 1024;
pub(in super::super) type ReadResult<T> = Result<T, &'static str>;
pub(in super::super) struct SearchFailurePolicy {
    pub(in super::super) retry_literal: bool,
    pub(in super::super) code: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum IndexEnrichment {
    Applied,
    RevisionConflict,
    Unavailable,
}

/// A successful native inventory or a typed adapter failure. Registry and
/// projection failures remain ordinary ReadResult errors.
pub(in super::super) enum ListObservation {
    Rows(BTreeMap<String, Value>),
    Failed(ReadFailure),
}
impl From<BTreeMap<String, Value>> for ListObservation {
    fn from(rows: BTreeMap<String, Value>) -> Self { Self::Rows(rows) }
}

pub(super) struct SearchMetadata {
    pub(super) rows: BTreeMap<String, Value>,
    pub(super) complete: bool,
}

pub(super) const SEARCH_METADATA_LIMITATION: &str =
    "Some authorized sessions have no metadata observation; title and project matches may be incomplete.";

pub(in super::super) struct Corpus {
    pub(in super::super) sessions: Vec<(SessionRef, SessionAddress)>,
    pub(in super::super) truncated: bool,
}
pub(in super::super) struct SearchSnapshot {
    pub(in super::super) id: String,
    pub(in super::super) content: String,
    pub(in super::super) opaque_content: String,
    pub(in super::super) truncated: bool,
}
