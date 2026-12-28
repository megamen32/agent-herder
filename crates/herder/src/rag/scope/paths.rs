//! Metadata-only path checks precede any source body read. No aliases or symlinks.
use std::{
    fs::{self, File, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path},
};

pub(super) fn absolute(path: &Path) -> bool {
    path.is_absolute()
        && path.components().any(|c| matches!(c, Component::Normal(_)))
        && !path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
}
pub(super) fn lexically_exact(path: &Path) -> bool {
    absolute(path)
        && path
            .components()
            .collect::<std::path::PathBuf>()
            .as_os_str()
            == path.as_os_str()
}
fn exact_canonical(path: &Path) -> bool {
    // Refuse aliases before following them, including directory components.
    if !lexically_exact(path) {
        return false;
    }
    let mut prefix = std::path::PathBuf::new();
    for component in path.components() {
        prefix.push(component);
        if !fs::symlink_metadata(&prefix).is_ok_and(|m| !m.file_type().is_symlink()) {
            return false;
        }
    }
    path.canonicalize()
        .is_ok_and(|canonical| canonical.as_os_str() == path.as_os_str())
}

pub(super) fn canonical_dir(path: &Path) -> Result<(), &'static str> {
    if !absolute(path) || !exact_canonical(path) || !path.is_dir() {
        return Err("RAG path not verified");
    }
    Ok(())
}
fn trusted_ancestors(path: &Path) -> Result<(), &'static str> {
    let uid = unsafe { libc::geteuid() };
    let parent = path.parent().ok_or("RAG path not verified")?;
    canonical_dir(parent)?;
    for component in parent.ancestors() {
        let meta = fs::symlink_metadata(component).map_err(|_| "RAG path not verified")?;
        if !meta.is_dir() || (meta.uid() != uid && meta.uid() != 0) || meta.mode() & 0o022 != 0 {
            return Err("RAG path not verified");
        }
    }
    Ok(())
}
fn nofollow(path: &Path) -> Result<File, &'static str> {
    if !absolute(path) || !exact_canonical(path) {
        return Err("RAG path not verified");
    }
    trusted_ancestors(path)?;
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| "RAG source unavailable")
}
pub(super) fn private_manifest(path: &Path) -> Result<File, &'static str> {
    let file = nofollow(path)?;
    let uid = unsafe { libc::geteuid() };
    let meta = file.metadata().map_err(|_| "RAG path not verified")?;
    let parent = path
        .parent()
        .ok_or("RAG path not verified")?
        .metadata()
        .map_err(|_| "RAG path not verified")?;
    if !meta.is_file()
        || meta.uid() != uid
        || meta.nlink() != 1
        || meta.mode() & 0o077 != 0
        || parent.uid() != uid
        || parent.mode() & 0o077 != 0
    {
        return Err("RAG scope not private");
    }
    Ok(file)
}
/// Detect an in-place changed rollout after the authorized scan. SQLite uses
/// its own transaction snapshot instead, so unrelated DB activity need not be frozen.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Stamp(u64, i64, i64, i64, i64);
pub(super) fn stamp(file: &File) -> Result<Stamp, &'static str> {
    let meta = file
        .metadata()
        .map_err(|_| "RAG source identity mismatch")?;
    Ok(Stamp(
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
    ))
}

pub(super) fn open_source(path: &Path, device: u64, inode: u64) -> Result<File, &'static str> {
    let file = nofollow(path)?;
    verify_source(path, &file, device, inode)?;
    Ok(file)
}
pub(super) fn verify_source(
    path: &Path,
    file: &File,
    device: u64,
    inode: u64,
) -> Result<(), &'static str> {
    if !exact_canonical(path) {
        return Err("RAG source identity mismatch");
    }
    trusted_ancestors(path)?;
    let uid = unsafe { libc::geteuid() };
    let named = fs::symlink_metadata(path).map_err(|_| "RAG source identity mismatch")?;
    let pinned = file
        .metadata()
        .map_err(|_| "RAG source identity mismatch")?;
    for meta in [named, pinned] {
        if !meta.is_file()
            || meta.uid() != uid
            || meta.nlink() != 1
            || meta.mode() & 0o022 != 0
            || meta.dev() != device
            || meta.ino() != inode
        {
            return Err("RAG source identity mismatch");
        }
    }
    Ok(())
}
