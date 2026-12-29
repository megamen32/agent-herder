//! The indexing worker's own exclusive right across herder processes.
//! The kernel lock (flock) is the only record: no lease file with times. A
//! crashed or finished holder frees it, and the next sweep of another process
//! takes it. Unrelated to the native adapter ownership claim.
use std::{
    fs::{self, File, OpenOptions},
    os::{fd::AsRawFd, unix::fs::{MetadataExt, OpenOptionsExt}},
    path::{Path, PathBuf},
};

/// What the worker does at one sweep tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Turn {
    /// Switch off or activation invalid: no lock file, no request.
    Wait,
    Release,
    /// Switch on, right not yet held: try the lock before any request.
    Claim,
    /// Right held: a sweep may send requests.
    Sweep,
}

pub(super) fn turn(configured: bool, held: bool) -> Turn {
    match (configured, held) {
        (false, false) => Turn::Wait,
        (false, true) => Turn::Release,
        (true, false) => Turn::Claim,
        (true, true) => Turn::Sweep,
    }
}

/// Status word for the settings view; "elsewhere" is not "paused".
pub(super) fn status(running: bool, started: bool, elsewhere: bool) -> &'static str {
    match (running, started, elsewhere) {
        (true, _, _) => "running",
        (false, true, true) => "elsewhere",
        (false, true, false) => "idle",
        (false, false, _) => "paused",
    }
}

/// One lock file beside the activation file.
pub(super) fn path() -> PathBuf {
    lock_path(&super::path("AGENT_HERDER_RAG_STATE", ".local/state/agent-herder/rag.json"))
}

fn lock_path(state: &Path) -> PathBuf {
    let mut name = state.as_os_str().to_os_string();
    name.push(".worker.lock");
    PathBuf::from(name)
}

/// `Ok(Some)` holds the right until dropped, `Ok(None)` means another
/// process holds it. Never creates the folder; the folder must be ours and
/// writable only by us, the file private.
pub(super) fn try_claim(path: &Path) -> Result<Option<File>, &'static str> {
    const REFUSED: &str = "RAG worker lock not private";
    let uid = unsafe { libc::geteuid() };
    let dir = fs::metadata(path.parent().ok_or(REFUSED)?).map_err(|_| REFUSED)?;
    if !dir.is_dir() || dir.uid() != uid || dir.mode() & 0o022 != 0 {
        return Err(REFUSED);
    }
    let file = OpenOptions::new().read(true).write(true).create(true).mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path).map_err(|_| REFUSED)?;
    let meta = file.metadata().map_err(|_| REFUSED)?;
    if !meta.is_file() || meta.uid() != uid || meta.mode() & 0o077 != 0 || meta.nlink() != 1 {
        return Err(REFUSED);
    }
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(Some(file));
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::EWOULDBLOCK) => Ok(None),
        _ => Err(REFUSED),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn turn_table() {
        for (configured, held, want) in [
            (false, false, Turn::Wait),
            (false, true, Turn::Release),
            (true, false, Turn::Claim),
            (true, true, Turn::Sweep),
        ] {
            assert_eq!(turn(configured, held), want, "{configured} {held}");
        }
    }

    #[test]
    fn status_table() {
        for (running, started, elsewhere, want) in [
            (true, true, false, "running"),
            (false, true, true, "elsewhere"),
            (false, true, false, "idle"),
            (false, false, false, "paused"),
            (false, false, true, "paused"),
        ] {
            assert_eq!(status(running, started, elsewhere), want);
        }
    }

    #[test]
    fn lock_sits_beside_activation_file() {
        assert_eq!(lock_path(Path::new("/s/rag.json")), PathBuf::from("/s/rag.json.worker.lock"));
    }

    #[test]
    fn second_holder_is_busy_until_first_drops_and_folder_is_never_created() {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let lock = dir.path().join("rag.json.worker.lock");
        let first = try_claim(&lock).unwrap().expect("first holder");
        // flock is per open file description, so a second open in the same
        // process behaves like a second process.
        assert!(try_claim(&lock).unwrap().is_none());
        drop(first);
        assert!(try_claim(&lock).unwrap().is_some());
        let missing = dir.path().join("absent").join("rag.json.worker.lock");
        assert!(try_claim(&missing).is_err());
        assert!(!dir.path().join("absent").exists());
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o777)).unwrap();
        assert!(try_claim(&lock).is_err());
    }
}
