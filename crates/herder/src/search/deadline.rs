//! The admission deadline of one `search_sessions` call. Synchronous readers
//! spend this same budget rather than starting a fresh timeout for each row.
use std::time::Instant;

tokio::task_local! {
    pub(crate) static SESSION_SEARCH: Instant;
}

pub const TIMEOUT: &str = "owner_read_timeout";

pub fn current() -> Option<Instant> {
    SESSION_SEARCH.try_with(|deadline| *deadline).ok()
}

pub fn expired() -> bool {
    current().is_some_and(|deadline| Instant::now() >= deadline)
}

pub fn checkpoint() -> Result<(), &'static str> {
    if expired() { Err(TIMEOUT) } else { Ok(()) }
}
