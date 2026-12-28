//! Files that a test writes and then runs.
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

/// A program written by this process stays open for writing in every child that
/// another test forks at that moment, and Linux then refuses to start it
/// (ETXTBSY). `cp` writes in its own process, so no writer survives here.
pub(crate) fn write_executable(path: &Path, body: impl AsRef<[u8]>) {
    let source = path.with_extension("source");
    fs::write(&source, body).unwrap();
    fs::set_permissions(&source, fs::Permissions::from_mode(0o700)).unwrap();
    let status = Command::new("cp").args(["-p", "--"]).args([&source, path]).status().unwrap();
    assert!(status.success(), "cp of a test program failed: {status}");
    fs::remove_file(source).unwrap();
}
