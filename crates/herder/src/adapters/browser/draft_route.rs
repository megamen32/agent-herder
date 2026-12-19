//! Read-only route lookup for a ChatGPT draft session. A draft's binding never changes, but the
//! draft record learns the chat route once the first message went out. The record is read through
//! the same `DraftStore` that the browser adapter uses, so the root override and the file checks
//! stay the same. The binding fields are not needed for the route and are left empty.
use std::{io, path::Path};

/// Effect: the chat route stored in the draft record `draft_key` (`draft:<uuid>`) of one account.
/// None while the draft has not been sent yet. A missing or untrusted record is an error.
#[cfg(unix)]
pub(crate) fn remote_route(home: &Path, account_scope: &str, draft_key: &str) -> io::Result<Option<String>> {
    let store = super::drafts::DraftStore::new(home, "chatgpt", account_scope, "", "", "", "");
    store.get(draft_key).map(|draft| draft.remote_id)
}

/// Without the unix draft store there is no draft record to read, so no route is known.
#[cfg(not(unix))]
pub(crate) fn remote_route(_home: &Path, _account_scope: &str, _draft_key: &str) -> io::Result<Option<String>> {
    Ok(None)
}
