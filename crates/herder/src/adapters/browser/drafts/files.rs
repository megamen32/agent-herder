use super::*;

pub(in super::super) fn directory_file(path: &Path, create: bool) -> io::Result<File> {
    let open = || {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)
    };
    match open() {
        Err(e) if create && e.kind() == ErrorKind::NotFound => {
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let parent = directory_file(parent, true)?;
            match DirBuilder::new().mode(0o700).create(path) {
                Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e),
                _ => {}
            }
            parent.sync_all()?;
            open()
        }
        result => result,
    }
}

pub(in super::super) fn owned_directory(
    path: &Path,
    create: bool,
    forbidden_mode: u32,
) -> io::Result<File> {
    let dir = directory_file(path, create)?;
    let meta = dir.metadata()?;
    if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & forbidden_mode != 0 {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "untrusted browser draft directory",
        ));
    }
    Ok(dir)
}

pub(super) fn read_record(dir: &Path, provider: Provider, id: &str) -> io::Result<Record> {
    let bytes = read_owned(&dir.join(filename(id)?))?;
    let record: Record = serde_json::from_slice(&bytes).map_err(|_| invalid_record())?;
    record.validate(provider, id)?;
    Ok(record)
}

/// The bytes of a small private file of this user; a link, a shared or a large file is refused.
pub(super) fn read_owned(path: &Path) -> io::Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.nlink() > 1
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o077 != 0
        || meta.len() > MAX_BYTES as u64
    {
        return Err(invalid_record());
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES {
        return Err(invalid_record());
    }
    Ok(bytes)
}

pub(super) fn save(dir: &Path, guard: &File, record: &Record) -> io::Result<()> {
    let bytes = serde_json::to_vec(record).map_err(io::Error::other)?;
    write_atomic(dir, guard, &dir.join(filename(&record.id)?), &bytes)
}

/// Writes a whole small file through a private temporary one, then syncs it and the directory.
pub(super) fn write_atomic(dir: &Path, guard: &File, path: &Path, bytes: &[u8]) -> io::Result<()> {
    if bytes.len() > MAX_BYTES {
        return Err(invalid_record());
    }
    let temp = dir.join(format!(".{}.tmp", new_uuid()?));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temp, path)?;
        guard.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}
