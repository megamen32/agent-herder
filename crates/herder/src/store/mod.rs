use rusqlite::{Connection, Result, functions::FunctionFlags, params};
use std::path::Path;
use authority::AuthorityStore;

pub mod intents;
pub(crate) mod authority;
pub(crate) mod authority_identity;
#[cfg(any(test, windows))]
mod authority_identity_candidate;
#[cfg(windows)]
#[path = "../windows_private_fs.rs"]
mod windows_private_fs;
#[cfg(windows)]
mod authority_identity_windows;
#[cfg(windows)]
pub use authority_identity_windows::{bootstrap_windows_owner, verify_windows_bootstrap_authority};
pub mod lineage;
mod session_bindings;

const WRITER_VERSION: i32 = 1;
const SCHEMA: &str = include_str!("schema.sql");

/// A fenced v1 SQLite writer.
pub struct Writer {
    connection: authority::Lease,
}

/// The reference schema for one store version: every expected object and the
/// total object count. A pure function of `version` (compile-time DDL and
/// migrations), so it is built once per process. Rebuilding it on every open
/// cost ~10ms, and one delivery opens the store more than ten times under the
/// canonical gate. The file is still compared object by object on every open;
/// only the reference is reused.
struct Reference {
    rows: Vec<(String, String, Option<String>)>,
    expected: i64,
}

pub(crate) mod durability;
mod lifecycle;
mod migrate;
mod validate;
#[cfg(test)]
mod test_support;
#[cfg(test)]
pub(crate) use test_support::{count_steps, unfenced_schema};
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
pub(crate) use test_support::v4_fixture;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
pub(crate) mod slow_disk;
#[cfg(test)]
mod tests;

