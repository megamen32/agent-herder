//! Read-only route lookup for a ChatGPT draft session. A draft's binding never changes, but the
//! draft record learns the chat route once the first message went out. The record is read through
//! the same `DraftStore` that the browser adapter uses, so the file checks stay the same. The
//! binding fields are not needed for the route and are left empty.
use std::{io, path::{Path, PathBuf}};

/// Pure: the draft root a runner with this HOME uses: the override when it is an absolute path, otherwise
/// the default root under HOME. The override is the runner's own `AGENT_HERDER_BROWSER_DRAFT_ROOT`, passed in
/// by the caller (an instance profile value), never read from this process's environment.
pub(crate) fn root_for(home: Option<&Path>, override_root: Option<&str>) -> Option<PathBuf> {
    match override_root.filter(|root| !root.is_empty()) {
        Some(root) => Some(PathBuf::from(root)).filter(|path| path.is_absolute()),
        None => home.map(|home| home.join(super::drafts::DEFAULT_ROOT)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_root_for_uses_the_override_or_the_default_under_the_instance_home() {
        let home = Path::new("/home/roomhacker/herder-artifacts/chatgpt-maha-srv/home");
        let default = home.join(".local/state/agent-herder/browser-chat-drafts");
        let cases: Vec<(Option<&Path>, Option<&str>, Option<PathBuf>)> = vec![
            (Some(home), None, Some(default.clone())),
            (Some(home), Some(""), Some(default)),
            (Some(home), Some("/srv/drafts"), Some("/srv/drafts".into())),
            (Some(home), Some("relative/drafts"), None),
            (None, None, None),
            (None, Some("/srv/drafts"), Some("/srv/drafts".into())),
        ];
        for (home, override_root, expected) in cases {
            assert_eq!(root_for(home, override_root), expected, "home={home:?} override={override_root:?}");
        }
    }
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
