//! Message queries and incremental writes over the existing v5 search corpus.
//! Normalization and ACL decisions belong to the caller; this module never reads
//! a native transcript or opens/migrates the authority database.

mod excerpt;
mod global;
mod legacy;
mod ranking;
mod read;
mod revision;
mod types;
mod upsert;

#[path = "messages_query.rs"]
mod query;

#[path = "messages_order.rs"]
mod order;
#[path = "messages_phrase.rs"]
mod phrase;

#[cfg(test)]
#[path = "postreview_storage_tests.rs"]
mod postreview_storage_tests;
#[cfg(test)]
mod tests;

pub use excerpt::dated_excerpt;
pub(crate) use global::global_page;
pub(crate) use legacy::update_legacy_snapshot_outcome;
pub use read::{last_assistant, search};
pub use revision::{ObservationRevision, check_observation_revision, numbering, observation_revision};
pub use types::{Error, IndexUpdate, IndexedMessage, LastAssistant, MessageExcerpt, Numbering, SearchHit};
pub use types::{MAX_AROUND, MAX_LIMIT, SNIPPET_CHARS};
pub use upsert::{upsert_complete_messages, upsert_messages, upsert_observation, upsert_ordered_observation};
pub(crate) use types::COMPLETE_REVISION;
#[cfg(test)]
use global::global_plan;
#[cfg(test)]
use types::QUERY_LIMIT_CODE;
#[cfg(test)]
use legacy::{encode_opaque_revision, legacy_update_action, opaque_source_matches};
#[cfg(test)]
use ranking::{Tokenizer, message_rank_expression};
#[cfg(test)]
pub(crate) use tests::test_connection;
