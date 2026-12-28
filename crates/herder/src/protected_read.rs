//! Protected local files: the rules that a trusted launch profile and the owner list file both
//! follow. A same-UID file with no group or other bits, one link, no symlink, and parents that
//! another UID cannot replace.
fn invalid() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::PermissionDenied, "invalid or untrusted scoped launch profile")
}
use std::{
    fs::OpenOptions,
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

fn effective_uid() -> u32 {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    unsafe { geteuid() }
}

/// Checks the directory that holds `path` and returns it canonical.
pub fn protected_parent(path: &Path) -> io::Result<PathBuf> {
    let uid = effective_uid();
    let parent = path.parent().ok_or_else(invalid)?;
    let canonical_parent = parent.canonicalize()?;
    // Root-owned or current-user-owned ancestors must not be replaceable by
    // another user. Same-UID adversaries and concurrent chmod are out of scope.
    for ancestor in canonical_parent.ancestors() {
        let m = std::fs::symlink_metadata(ancestor)?;
        if !m.is_dir() || (m.uid() != uid && m.uid() != 0) || m.mode() & 0o022 != 0 {
            return Err(invalid());
        }
    }
    let dir = parent.metadata()?;
    if !path.is_absolute() || !dir.is_dir() || dir.uid() != uid || dir.mode() & 0o077 != 0 {
        return Err(invalid());
    }
    Ok(canonical_parent)
}

/// Reads a protected file of at most `max` bytes. Symlinks and special files are not followed.
pub fn read_protected(path: &Path, max: usize) -> io::Result<String> {
    let uid = effective_uid();
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.uid() != uid
        || meta.nlink() != 1
        || meta.mode() & 0o077 != 0
        || meta.len() > max as u64
    {
        return Err(invalid());
    }
    let mut text = String::new();
    (&mut file).take(max as u64 + 1).read_to_string(&mut text)?;
    if text.len() > max {
        return Err(invalid());
    }
    Ok(text)
}

/// The text of a protected file, after the parent and file checks. Used for the owner list.
pub fn read_trusted_text(path: &Path, max: usize) -> io::Result<String> {
    protected_parent(path)?;
    read_protected(path, max)
}
