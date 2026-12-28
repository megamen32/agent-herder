use super::*;

/// A separate OS lock covers a single wake across asynchronous native I/O.
/// CAS protects the durable state; the lock proves a crashed dispatcher is gone.
pub(super) struct WakeLock(File);
impl Drop for WakeLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}
pub(super) fn wake_lock(path: &Path) -> io::Result<Option<WakeLock>> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    let metadata = file.metadata()?;
    let named = std::fs::symlink_metadata(path)?;
    if !metadata.is_file()
        || metadata.nlink() != 1
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
        || (named.dev(), named.ino()) != (metadata.dev(), metadata.ino())
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "invalid wake gate",
        ));
    }
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let e = io::Error::last_os_error();
        return if e.raw_os_error() == Some(libc::EWOULDBLOCK) {
            Ok(None)
        } else {
            Err(e)
        };
    }
    Ok(Some(WakeLock(file)))
}
