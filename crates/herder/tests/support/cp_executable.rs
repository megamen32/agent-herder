//! Shared integration-test helper for executable fixtures.
use std::{fs, path::Path, process::Command};

pub fn write_executable(path: &Path, body: impl AsRef<[u8]>) {
    let source = path.with_extension("source");
    fs::write(&source, body).unwrap();
    let status = Command::new("cp")
        .args(["-p", "--"])
        .arg(&source)
        .arg(path)
        .status()
        .unwrap();
    assert!(status.success(), "cp of executable fixture failed: {status}");
    fs::remove_file(source).unwrap();
}
