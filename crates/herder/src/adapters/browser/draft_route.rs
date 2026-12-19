//! Read-only route lookup for a ChatGPT draft session. A draft's binding never changes, but the
//! draft record learns the chat route once the first message went out. The record is read through
//! the same `DraftStore` that the browser adapter uses, so the file checks stay the same. The
//! binding fields are not needed for the route and are left empty.
use std::{io, path::{Path, PathBuf}};

/// Effect: the draft root of one herder home, honouring the root override the browser adapter reads.
pub(crate) fn root_in(home: &Path) -> PathBuf {
    super::drafts::root_in(home)
}

/// Effect: the chat route stored in the draft record `draft_key` (`draft:<uuid>`) of one account
/// under `root`. None while the draft has not been sent yet. A missing or untrusted record is an error.
#[cfg(unix)]
pub(crate) fn remote_route(root: &Path, account_scope: &str, draft_key: &str) -> io::Result<Option<String>> {
    let store = super::drafts::DraftStore::at_root(root.to_path_buf(), "chatgpt", account_scope, "", "", "", "");
    store.get(draft_key).map(|draft| draft.remote_id)
}

/// Without the unix draft store there is no draft record to read, so no route is known.
#[cfg(not(unix))]
pub(crate) fn remote_route(_root: &Path, _account_scope: &str, _draft_key: &str) -> io::Result<Option<String>> {
    Ok(None)
}
