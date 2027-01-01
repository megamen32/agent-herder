//! Reads the unfinished work each local harness stores. One module per harness knows
//! its file format; callers see only `Source`. Every read is read-only: no harness is
//! started and no session gets a message.
mod claude;
pub use claude::{diagnostics as claude_diagnostics, record_hook as record_claude_hook};
mod codex;
mod openchamber;
pub use openchamber::project_folders;
mod opencode;
pub(super) mod root;
mod shelf;
mod sqlite;
mod zcode;

use crate::domain::unfinished::{Evidence, Unfinished, row};
pub use shelf::here;
use std::path::Path;

pub type Read = Result<Vec<Evidence>, &'static str>;

/// The unfinished work of one harness on this machine.
pub struct Source {
    pub harness: &'static str,
    read: Box<dyn Fn() -> Read + Send + Sync>,
}

impl Source {
    pub fn new(harness: &'static str, read: impl Fn() -> Read + Send + Sync + 'static) -> Self {
        Self { harness, read: Box::new(read) }
    }

    /// Blocking: the stores are files. A harness that is not installed has no rows.
    pub fn read(&self) -> Result<Vec<Unfinished>, &'static str> {
        let evidence = (self.read)()?;
        let rooted = |row: Unfinished| Unfinished { root: row.cwd.as_deref().and_then(root::of), ..row };
        Ok(evidence.into_iter().filter_map(|e| row(self.harness, e)).map(rooted).collect())
    }
}

/// The harnesses that keep goals or to-do items in the home folder `home`.
pub fn local(home: &Path) -> Vec<Source> {
    let codex_home = home.join(".codex");
    let zcode_db = home.join(".zcode/cli/db/db.sqlite");
    let opencode_db = home.join(".local/share/opencode/opencode.db");
    let openchamber = home.join(".config/openchamber");
    let objectives = openchamber.join("goals");
    let home = home.to_owned();
    vec![
        Source::new("codex", move || codex::read(&codex_home)),
        Source::new("zcode", move || zcode::read(&zcode_db)),
        Source::new("opencode", move || opencode::read(&opencode_db, &objectives)),
        Source::new("claude", move || claude::read(&home)),
        Source::new("openchamber", move || openchamber::read(&openchamber)),
    ]
}

/// Resolve a local session's working folder to its project checkout. The
/// caller must first establish that this path belongs to an authorized local
/// instance; a remote cwd is never interpreted on this machine.
pub fn main_session_home(cwd: &str, home: &std::path::Path) -> Option<String> {
    let path = std::fs::canonicalize(cwd).ok()?;
    let home = std::fs::canonicalize(home).ok()?;
    let allowed = |path: &std::path::Path| {
        path != home && !path.starts_with("/tmp") && !path.starts_with("/var/tmp")
    };
    if !allowed(&path) { return None; }
    let checkout = std::fs::canonicalize(root::of(path.to_str()?)?).ok()?;
    if !allowed(&checkout) || !checkout.join(".git").is_dir() { return None; }
    crate::application::coordination::channel::topic_for_workspace(checkout.to_str()?)
}
