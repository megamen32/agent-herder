use super::*;

pub(crate) struct FileLock {
    pub(crate) file: File,
}
pub(crate) const WORKER_ENVIRONMENT_NAMES: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "TMPDIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    "HERDER_PROCESS_CONFIG",
];
impl Drop for FileLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

pub(crate) fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}
pub(crate) fn conflict(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::AlreadyExists, message.into())
}
pub(crate) fn check_string(value: &str, name: &str) -> io::Result<()> {
    if value.is_empty() || value.len() > 4096 || value.contains('\0') {
        Err(invalid(format!("invalid {name}")))
    } else {
        Ok(())
    }
}
pub(crate) fn verify_directory(path: &Path) -> io::Result<()> {
    let m = fs::symlink_metadata(path)?;
    if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o022 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "execution directory must be owned and not group/world writable",
        ));
    }
    Ok(())
}
pub(crate) fn create_directory(path: &Path) -> io::Result<()> {
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    verify_directory(path)
}
pub(crate) fn open_private(path: &Path, create: bool, append: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
        .append(append)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    verify_private_file(&file, false)?;
    Ok(file)
}
pub(crate) fn verify_private_file(file: &File, allow_unlinked_snapshot: bool) -> io::Result<()> {
    let m = file.metadata()?;
    if !m.is_file()
        || m.nlink() > 1
        || (!allow_unlinked_snapshot && m.nlink() == 0)
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o077 != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "execution file must be private, singly linked and owned",
        ));
    }
    Ok(())
}
pub(crate) fn lock(path: &Path, blocking: bool) -> io::Result<Option<FileLock>> {
    let f = open_private(path, true, false)?;
    let flags = libc::LOCK_EX | if blocking { 0 } else { libc::LOCK_NB };
    if unsafe { libc::flock(f.as_raw_fd(), flags) } != 0 {
        let e = io::Error::last_os_error();
        if !blocking && matches!(e.raw_os_error(), Some(libc::EWOULDBLOCK)) {
            return Ok(None);
        }
        return Err(e);
    }
    let actual = fs::symlink_metadata(path)?;
    let pinned = f.metadata()?;
    if actual.dev() != pinned.dev() || actual.ino() != pinned.ino() {
        return Err(io::Error::other("execution lock identity changed"));
    }
    Ok(Some(FileLock { file: f }))
}
pub(crate) fn lock_is_held(path: &Path) -> io::Result<bool> {
    let f = match open_private(path, false, false) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        unsafe {
            libc::flock(f.as_raw_fd(), libc::LOCK_UN);
        }
        Ok(false)
    } else {
        let e = io::Error::last_os_error();
        if matches!(e.raw_os_error(), Some(libc::EWOULDBLOCK)) {
            Ok(true)
        } else {
            Err(e)
        }
    }
}
pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    let mut f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    // Atomic rename can unlink this already-open immutable snapshot between
    // open and fstat. It remains valid to read; writable/lock files require one
    // link, and hard-linked files are always rejected.
    verify_private_file(&f, true)?;
    if f.metadata()?.len() > 2 * 1024 * 1024 {
        return Err(invalid("execution record too large"));
    }
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes)?;
    serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}
pub(crate) fn atomic_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid("missing parent directory"))?;
    verify_directory(parent)?;
    let name = path
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or_else(|| invalid("invalid filename"))?;
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| io::Error::other("clock unavailable"))?
        .as_nanos();
    let tmp = parent.join(format!(".{name}.{}.{}.tmp", std::process::id(), unique));
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&tmp)?;
    let result = (|| {
        crate::json_file::to_writer(&mut f, value).map_err(io::Error::other)?;
        f.write_all(b"\n")?;
        f.sync_all()?;
        fs::rename(&tmp, path)?;
        File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

pub(crate) fn remove_private_input(directory: &Path) -> io::Result<()> {
    match fs::remove_file(directory.join("input.json")) {
        Ok(()) => File::open(directory)?.sync_all(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}
