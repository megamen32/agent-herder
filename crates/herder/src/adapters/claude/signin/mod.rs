//! Signing a Claude profile in from the owner's web page: the state of every
//! profile herder knows, and Claude Code's own `claude auth login` run in the
//! background with the link it prints and the code the person pastes.
pub mod decide;
mod run;
#[cfg(test)]
mod tests;

pub use decide::{Outcome, Phase, Standing};
pub use run::{CodeError, Settings, Signins, StartError, read_standing};
use serde::Serialize;
use std::path::{Path, PathBuf};

/// One Claude profile as the page shows it. Carries no secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Profile {
    /// The folder name; the page sends it back to name the profile.
    pub id: String,
    pub standing: Standing,
    pub attempt: Option<Phase>,
}

/// Pure: the name of a profile folder.
pub fn profile_id(dir: &Path) -> String {
    dir.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Pure: the folders once each, in the order given, without nameless ones.
pub fn distinct(dirs: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = Vec::new();
    for dir in dirs {
        let id = profile_id(&dir);
        if !id.is_empty() && !seen.iter().any(|known: &PathBuf| known == &dir || profile_id(known) == id) {
            seen.push(dir);
        }
    }
    seen
}

/// The profile folders herder knows on this host and that exist.
pub fn known_dirs() -> Vec<PathBuf> {
    distinct(crate::adapters::limit_resets::logins::claude_dirs().into_iter().filter(|dir| dir.is_dir()).collect())
}

/// Pure: the folder of a profile id. Only known folders can be named, so the
/// page can never point the CLI at a path of its choice.
pub fn find_dir<'a>(dirs: &'a [PathBuf], id: &str) -> Option<&'a Path> {
    dirs.iter().find(|dir| profile_id(dir) == id).map(PathBuf::as_path)
}

pub fn profiles(signins: &Signins, dirs: &[PathBuf], now_ms: i64) -> Vec<Profile> {
    dirs.iter()
        .map(|dir| Profile { id: profile_id(dir), standing: read_standing(dir, now_ms), attempt: signins.phase(dir) })
        .collect()
}
