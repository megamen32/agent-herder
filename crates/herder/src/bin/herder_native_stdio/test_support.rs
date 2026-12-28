//! Test-only executable fixture helpers.
use std::{fs, path::Path};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::process::Command;

/// Write an executable fixture through a child process, so no parent writer fd
/// survives a concurrent test fork.
pub(super) fn write_executable(path: &Path, body: &str) {
    #[cfg(unix)]
    {
        let source = path.with_file_name(format!(
            ".{}.source",
            path.file_name().and_then(|v| v.to_str()).unwrap_or("fixture")
        ));
        fs::write(&source, body).unwrap();
        let status = Command::new("cp")
            .arg("--")
            .arg(&source)
            .arg(path)
            .status()
            .unwrap();
        assert!(status.success(), "cp of executable fixture failed: {status}");
        fs::remove_file(source).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    #[cfg(not(unix))]
    {
        fs::write(path, body).unwrap();
    }
}
