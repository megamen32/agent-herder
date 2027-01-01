//! On Linux the writer opens a marker after SQLite has committed. inotify
//! reports the open across processes without another write to the disk.
//! The background lane keeps filesystem stalls outside SQLite's locks.
use super::Topic;
use std::{
    ffi::OsString,
    fs::OpenOptions,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{OnceLock, mpsc},
};

pub(super) fn marker(db: &Path, topic: Topic) -> PathBuf {
    let mut name = OsString::from(db.as_os_str());
    name.push(".herder-commit-");
    name.push(topic.setting_scope());
    name.into()
}

#[test]
fn the_marker_is_distinct_from_sqlite_files() {
    assert_eq!(
        marker(Path::new("/authority/state.db"), Topic::Callbacks),
        Path::new("/authority/state.db.herder-commit-completion-outbox-v1")
    );
}

pub(super) fn prepare(db: &Path, topic: Topic) -> std::io::Result<()> {
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(marker(db, topic))
    {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

pub(in crate::store) fn committed(db: &rusqlite::Connection, topic: Topic) {
    if !db.is_autocommit() {
        return;
    }
    let Some(path) = db.path().filter(|path| !path.is_empty()) else {
        return;
    };
    static QUEUE: OnceLock<Option<mpsc::SyncSender<PathBuf>>> = OnceLock::new();
    if let Some(tx) = QUEUE.get_or_init(|| start().ok()) {
        // Saturation is safe: journal hints and the backstop cover a lost pulse.
        let _ = tx.try_send(marker(Path::new(path), topic));
    }
}

fn start() -> std::io::Result<mpsc::SyncSender<PathBuf>> {
    let (tx, rx) = mpsc::sync_channel::<PathBuf>(64);
    std::thread::Builder::new()
        .name("store-commit-signal".into())
        .spawn(move || {
            for path in rx {
                let _ = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
                    .open(path);
            }
        })?;
    Ok(tx)
}
