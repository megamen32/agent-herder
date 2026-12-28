use std::{io, os::unix::fs::MetadataExt, path::Path};

/// Reject symlinks and any executable path component writable by another UID.
pub(super) fn trusted_executable(path: &Path) -> io::Result<()> {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    let uid = unsafe { geteuid() };
    if !path.is_absolute() || path.canonicalize()? != path {
        return Err(invalid());
    }
    for (index, component) in path.ancestors().enumerate() {
        let m = std::fs::symlink_metadata(component)?;
        // Rootless bwrap maps read-only host bind owners outside the user
        // namespace to overflow uid 65534. They remain trusted here only for
        // the namespace's euid 0; a normal host user never accepts that uid.
        let trusted_owner = m.uid() == uid || m.uid() == 0 || (uid == 0 && m.uid() == 65534);
        if !trusted_owner
            || m.mode() & 0o022 != 0
            || (index == 0 && !m.is_file())
            || (index > 0 && !m.is_dir())
        {
            return Err(invalid());
        }
    }
    Ok(())
}
pub(super) fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "invalid or untrusted scoped launch profile",
    )
}
