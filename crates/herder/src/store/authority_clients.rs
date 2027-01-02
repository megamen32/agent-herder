//! Distinguish another serving owner from an ordinary SQLite client. Clients
//! may write, but may neither checkpoint on close nor enter during recovery.
use super::files::{beside, check_recovery_marker, failure, io, Files};
use rusqlite::{ffi, Result};
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::Path;

const OWNER: &str = ".herder-writer.lock";
const RECOVERY: &str = ".herder-recovery.lock";

fn open(path: &Path, suffix: &str, create: bool) -> Result<Option<File>> {
    match OpenOptions::new()
        .read(true)
        .write(create)
        .create(create)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(beside(path, suffix))
    {
        Ok(file) => Ok(Some(file)),
        Err(error) if !create && error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io(error)),
    }
}

// These are companion files: closing unrelated fds to the DB itself would
// release the process's POSIX SQLite locks.
fn try_lock(file: &File, mode: libc::c_int) -> Result<bool> {
    // SAFETY: the File owns this descriptor throughout the call.
    if unsafe { libc::flock(file.as_raw_fd(), mode | libc::LOCK_NB) } == 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    if error.kind() == ErrorKind::WouldBlock {
        Ok(false)
    } else {
        Err(io(error))
    }
}

pub(super) struct Owner(File);

impl Owner {
    pub(super) fn claim(path: &Path) -> Result<Self> {
        // Make the fence visible before exposing a serving owner to clients.
        open(path, RECOVERY, true)?;
        let file = open(path, OWNER, true)?.expect("create returns a file");
        if !try_lock(&file, libc::LOCK_EX)? {
            return Err(failure(
                ffi::SQLITE_BUSY,
                format!(
                    "Another herder owns the authority at {}; use read-only access or stop its writer first.",
                    path.display()
                ),
            ));
        }
        check_recovery_marker(path)?;
        // An older owner may have left its record. While starting, clients
        // should retry rather than opening a DB we have not pinned yet.
        file.set_len(0).map_err(io)?;
        Ok(Self(file))
    }

    pub(super) fn publish(&self, files: Files) -> Result<()> {
        let bytes = serde_json::to_vec(&files)
            .map_err(|error| failure(ffi::SQLITE_IOERR, error.to_string()))?;
        self.0.set_len(0).map_err(io)?;
        self.0.write_all_at(&bytes, 0).map_err(io)
    }
}

pub(super) fn recovery_lock(path: &Path) -> Result<File> {
    let file = open(path, RECOVERY, true)?.expect("create returns a file");
    if try_lock(&file, libc::LOCK_EX)? {
        Ok(file)
    } else {
        Err(super::busy())
    }
}

pub(super) struct Client {
    _fence: Option<File>,
    expected: Option<Files>,
}

fn changing(path: &Path) -> rusqlite::Error {
    failure(
        ffi::SQLITE_BUSY,
        format!(
            "Authority files at {} are changing; retry after its owner has finished recovery or startup.",
            path.display()
        ),
    )
}

impl Client {
    pub(super) fn open(path: &Path, read: bool) -> Result<Self> {
        // A read of an isolated copy never creates companion lock files.
        let fence = open(path, RECOVERY, !read)?;
        if let Some(file) = &fence {
            if !try_lock(file, libc::LOCK_SH)? {
                return Err(changing(path));
            }
        }
        check_recovery_marker(path)?;
        let expected = match open(path, OWNER, false)? {
            Some(file) if !try_lock(&file, libc::LOCK_SH)? => {
                let mut bytes = Vec::new();
                (&file).take(1024).read_to_end(&mut bytes).map_err(io)?;
                Some(
                    serde_json::from_slice::<Files>(&bytes)
                        .ok()
                        .filter(|files| files.complete())
                        .ok_or_else(|| changing(path))?,
                )
            }
            // No current owner: ignore any pin left by a previous process.
            _ => None,
        };
        let client = Self { _fence: fence, expected };
        client.check_paths(path)?;
        Ok(client)
    }

    pub(super) fn check_paths(&self, path: &Path) -> Result<()> {
        if self.expected.is_some_and(|files| files != Files::read(path)) {
            return Err(changing(path));
        }
        Ok(())
    }
}
