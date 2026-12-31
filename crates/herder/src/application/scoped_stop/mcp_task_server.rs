//! SEP-2663 bridge around the ordinary NativeServer; no independent task store.
pub mod node_list_slots;
use std::sync::Arc;

mod handler;
mod resolver;
mod server;
mod settle;
mod transcript_search_answer;
mod types;
mod working;
#[cfg(test)]
mod task_route_tests;
#[cfg(test)]
mod working_create_tests;

pub use types::{ScopedCreateResolver, ScopedTaskServer};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum QuestionAdapter { Codex, Claude }
pub use working::working_create_result;
#[cfg(test)]
use resolver::task_eligible;
