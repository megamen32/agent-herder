use super::*;

pub(super) struct WakeLock(File);
impl Drop for WakeLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}
pub(super) fn wake_lock(authority: &ScopedAuthority, rule_ref: &str) -> Result<Option<WakeLock>> {
    let root = authority
        .db
        .parent()
        .ok_or("wake_gate_unavailable")?
        .join("automation-wakes");
    match fs::DirBuilder::new().mode(0o700).create(&root) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err("wake_gate_unavailable"),
    }
    let d = fs::symlink_metadata(&root).map_err(|_| "wake_gate_unavailable")?;
    if !d.is_dir() || d.uid() != unsafe { libc::geteuid() } || d.mode() & 0o077 != 0 {
        return Err("wake_gate_unavailable");
    }
    let suffix = rule_ref
        .strip_prefix("wait-rule:")
        .ok_or("invalid_rule_ref")?;
    if suffix.len() != 64 || !suffix.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid_rule_ref");
    }
    let path = root.join(format!("{suffix}.lock"));
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
        .map_err(|_| "wake_gate_unavailable")?;
    let m = file.metadata().map_err(|_| "wake_gate_unavailable")?;
    let named = fs::symlink_metadata(&path).map_err(|_| "wake_gate_unavailable")?;
    if !m.is_file()
        || m.uid() != unsafe { libc::geteuid() }
        || m.nlink() != 1
        || m.mode() & 0o077 != 0
        || (m.dev(), m.ino()) != (named.dev(), named.ino())
    {
        return Err("wake_gate_unavailable");
    }
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let e = io::Error::last_os_error();
        return if e.raw_os_error() == Some(libc::EWOULDBLOCK) {
            Ok(None)
        } else {
            Err("wake_gate_unavailable")
        };
    }
    Ok(Some(WakeLock(file)))
}
