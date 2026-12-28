//! Session-scoped incremental SQLite full-text indexing.
//!
//! V5 stores share incremental message rows with session_search and last_assistant.
//! V4 compatibility: the caller supplies the complete searchable text and its `snapshot_id` for
//! one canonical session identity. The snapshot ID is a revision of the
//! complete searchable snapshot, not a native pagination cursor. Equal IDs
//! avoid rewriting an unchanged session; a changed ID replaces only that
//! session's FTS document and saved snapshot ID in the same transaction.

use crate::domain::address::SessionAddress;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use std::num::NonZeroUsize;
mod coverage;
mod page;
mod types;
mod update;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;

pub use page::search_page;
pub use types::{IndexOutcome, SearchCoverage, SearchHit, SearchPage};
pub use update::{canonical_session_ref, update_session};
#[cfg(test)]
use page::search_page_with_hook;
use coverage::*;
