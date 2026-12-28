use super::*;

#[cfg(test)]
pub(super) const FAIL_BEFORE_RENAME: u8 = 1;
#[cfg(test)]
pub(super) const FAIL_AFTER_RENAME: u8 = 2;
#[cfg(test)]
pub(super) const FAIL_BEFORE_DIRECTORY_SYNC: u8 = 3;
#[cfg(test)]
pub(super) const FAIL_AFTER_DIRECTORY_SYNC: u8 = 4;
#[cfg(test)]
pub(super) const FAIL_BEFORE_OWNER_UNLINK: u8 = 5;
#[cfg(test)]
pub(super) const FAIL_AFTER_OWNER_UNLINK: u8 = 6;

#[cfg(test)]
thread_local! {
    pub(super) static OWNER_WRITE_FAILPOINT: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn inject_owner_write_failure(point: u8) -> io::Result<()> {
    OWNER_WRITE_FAILPOINT.with(|failpoint| {
        if failpoint.get() == point {
            failpoint.set(0);
            Err(io::Error::other(format!(
                "injected owner write failure at {point}"
            )))
        } else {
            Ok(())
        }
    })
}

pub(super) fn write_owner_atomic(resource_dir: &Path, owner: &OwnerRecord) -> io::Result<()> {
    static TEMP_ID: AtomicU64 = AtomicU64::new(0);
    let bytes =
        serde_json::to_vec(owner).map_err(|_| invalid_data("owner record cannot encode"))?;
    let temp = resource_dir.join(format!(
        ".owner-{}-{}.tmp",
        std::process::id(),
        TEMP_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        #[cfg(test)]
        inject_owner_write_failure(FAIL_BEFORE_RENAME)?;
        fs::rename(&temp, resource_dir.join("owner.json"))?;
        #[cfg(test)]
        inject_owner_write_failure(FAIL_AFTER_RENAME)?;
        #[cfg(test)]
        inject_owner_write_failure(FAIL_BEFORE_DIRECTORY_SYNC)?;
        File::open(resource_dir)?.sync_all()?;
        #[cfg(test)]
        inject_owner_write_failure(FAIL_AFTER_DIRECTORY_SYNC)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Remove abandoned owner temp files only while the caller holds guard.lock.
pub(super) fn cleanup_owner_temps(resource_dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(resource_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(".owner-") && name.ends_with(".tmp") {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

pub(super) fn invalid_data(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
