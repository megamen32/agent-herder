//! Advisory coordination state. Release and execution ownership stay with resources.

use rusqlite::{Connection, Transaction, TransactionBehavior};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

pub mod channel;
#[cfg(unix)]
pub mod channel_store;
pub mod coordinator;
#[cfg(unix)]
pub mod first_answer;
pub mod first_facts;
pub mod goals;
#[cfg(unix)]
mod wait_questions;
mod goal_tree;
mod goal_brief;
pub mod hand_out;
pub mod hand_out_member;
pub mod harness_lists;
#[cfg(unix)]
pub mod handover;
#[cfg(unix)]
pub mod letter_judge;
pub mod lessons;
pub mod limit_board;
pub mod limit_relay;
pub mod mailbox;
#[cfg(unix)]
pub mod mail_border;
#[cfg(unix)]
pub mod mailbox_address;
pub mod mailbox_cold;
pub mod mailbox_choice;
pub mod mailbox_home;
#[cfg(unix)]
pub mod mailbox_page;
#[cfg(unix)]
pub(crate) mod mailbox_marks;
#[cfg(unix)]
mod mailbox_notice;
#[cfg(unix)]
pub use mailbox_notice::is_letter;
#[cfg(unix)]
pub mod mailbox_said;
pub mod mailbox_session;
pub mod mailbox_view;
#[cfg(unix)]
pub mod mailbox_wake;
#[cfg(unix)]
pub mod pull_reconcile;
#[cfg(unix)]
mod delivery_revision;
#[cfg(unix)]
mod delivery_queue;
#[cfg(unix)]
pub(crate) mod newcomers;
pub mod owner_notices;
pub mod offers;
pub mod memory_check;
#[cfg(unix)]
pub mod memory_cli;
#[cfg(unix)]
pub mod memory_files;
mod memory_format;
#[cfg(unix)]
mod memory_fs;
#[cfg(unix)]
pub(crate) mod memory_tidy;
#[cfg(unix)]
pub mod memory_import;
pub mod memory_record;
pub mod model_results;
#[cfg(unix)]
pub mod model_results_read;
#[cfg(test)]
mod model_results_tests;
pub mod notes;
#[cfg(unix)]
pub mod project_memory;
pub mod refusal;
pub mod take;
pub mod turn_end;
pub mod worker_models;
#[cfg(unix)]
pub mod worker_limits;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub struct Error(pub &'static str);

impl From<rusqlite::Error> for Error {
    fn from(_: rusqlite::Error) -> Self {
        Self("coordination_unavailable")
    }
}

pub struct Store {
    path: PathBuf,
}

impl Store {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn transaction<T>(&self, apply: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let mut db = Connection::open(&self.path)?;
        db.busy_timeout(Duration::from_millis(150))?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = apply(&tx)?;
        tx.commit()?;
        Ok(result)
    }
}

fn now_ms() -> i64 {
    chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).timestamp_millis()
}

/// A moment as the mail files write it.
pub fn timestamp(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .expect("bounded coordination timestamp")
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn decode<T: serde::de::DeserializeOwned>(args: Value) -> Result<T> {
    serde_json::from_value(args).map_err(|_| Error("invalid_arguments"))
}

fn required(value: &str, max: usize) -> Result<&str> {
    let value = value.trim();
    if value.is_empty() || value.encode_utf16().count() > max {
        return Err(Error("invalid_arguments"));
    }
    Ok(value)
}

#[cfg(test)]
fn fixture_path() -> PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    std::env::temp_dir().join(format!(
        "herder-coord-{}-{}-{}.sqlite",
        std::process::id(),
        now_ms(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

pub mod quota_targets;
