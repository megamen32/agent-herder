use super::Row;
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, SystemTime},
};

const REFRESH: Duration = Duration::from_secs(15);

fn stale(modified: SystemTime, now: SystemTime) -> bool {
    now.duration_since(modified)
        .is_ok_and(|age| age > REFRESH * 2)
}

fn same_generation(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

fn conflict() -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        "cadence lease or revision changed",
    )
}

// Rust serializes directory mutations and check+rename on the permanent sentinel.
// proper-lockfile ignores flock: TS can still intervene between check and syscall.
fn gate(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)?;
    file.lock()?;
    Ok(file)
}

struct Lease {
    sentinel: PathBuf,
    path: PathBuf,
    // Pin the inode even after rmdir so a successor cannot reuse it.
    directory: File,
    modified: SystemTime,
}

impl Lease {
    fn acquire(data: &Path) -> io::Result<Self> {
        let sentinel = data.with_added_extension("lock");
        let path = sentinel.with_added_extension("lock");
        for attempt in 0..=60 {
            let guard = gate(&sentinel)?;
            match fs::create_dir(&path) {
                Ok(()) => {
                    let directory = File::open(&path)?;
                    let modified = directory.metadata()?.modified()?;
                    return Ok(Self {
                        sentinel,
                        path,
                        directory,
                        modified,
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    match fs::symlink_metadata(&path) {
                        Ok(meta) if meta.is_dir() && stale(meta.modified()?, SystemTime::now()) => {
                            let current = fs::symlink_metadata(&path)?;
                            if same_generation(&meta, &current)
                                && meta.modified()? == current.modified()?
                            {
                                fs::remove_dir(&path)?;
                            }
                            continue;
                        }
                        Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                        Err(e) => return Err(e),
                        _ => (),
                    }
                }
                Err(e) => return Err(e),
            }
            drop(guard);
            if attempt < 60 {
                thread::sleep(Duration::from_millis((10_u64 << attempt.min(4)).min(100)));
            }
        }
        Err(conflict())
    }

    fn check(&self) -> io::Result<()> {
        let meta = fs::symlink_metadata(&self.path).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                conflict()
            } else {
                e
            }
        })?;
        if !same_generation(&self.directory.metadata()?, &meta)
            || meta.modified()? != self.modified
            || stale(self.modified, SystemTime::now())
        {
            return Err(conflict());
        }
        Ok(())
    }

    fn refresh(&mut self) -> io::Result<()> {
        let _guard = gate(&self.sentinel)?;
        self.check()?;
        self.directory.set_modified(SystemTime::now())?;
        self.modified = self.directory.metadata()?.modified()?;
        self.check()
    }

    fn release(&self) -> io::Result<()> {
        let _guard = gate(&self.sentinel)?;
        self.check()?;
        fs::remove_dir(&self.path)
    }
}

pub struct Store {
    path: PathBuf,
}

impl Store {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    fn revision(&self) -> io::Result<Option<Vec<u8>>> {
        match fs::read(&self.path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn transaction<T>(
        &self,
        operation: impl FnOnce(&mut Vec<Row>) -> io::Result<T>,
        write: bool,
    ) -> io::Result<T> {
        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
        let mut lease = Lease::acquire(&self.path)?;
        let result = (|| {
            let (revision, value, temp) = thread::scope(|scope| {
                let (stop, rx) = mpsc::channel::<()>();
                let active = &mut lease;
                let heartbeat = scope.spawn(move || -> io::Result<()> {
                    while rx.recv_timeout(REFRESH) == Err(mpsc::RecvTimeoutError::Timeout) {
                        active.refresh()?;
                    }
                    Ok(())
                });
                let _stop_on_exit = stop;
                let revision = self.revision()?;
                let mut rows = serde_json::from_slice(revision.as_deref().unwrap_or(b"[]"))?;
                let value = operation(&mut rows)?;
                let temp = if write {
                    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
                    temp.write_all(&serde_json::to_vec_pretty(&rows)?)?;
                    temp.write_all(b"\n")?;
                    temp.as_file().sync_all()?;
                    Some(temp)
                } else {
                    None
                };
                drop(_stop_on_exit);
                heartbeat
                    .join()
                    .map_err(|_| io::Error::other("cadence heartbeat panicked"))??;
                Ok::<_, io::Error>((revision, value, temp))
            })?;
            let _guard = gate(&lease.sentinel)?;
            if self.revision()? != revision {
                return Err(conflict());
            }
            lease.check()?;
            if let Some(temp) = temp {
                temp.persist(&self.path).map_err(|e| e.error)?;
                File::open(parent)?.sync_all()?;
            }
            Ok(value)
        })();
        let released = lease.release();
        let value = result?;
        released?;
        Ok(value)
    }

    pub fn load(&self) -> io::Result<Vec<Row>> {
        self.transaction(|rows| Ok(std::mem::take(rows)), false)
    }

    pub fn update<T>(
        &self,
        operation: impl FnOnce(&mut Vec<Row>) -> io::Result<T>,
    ) -> io::Result<T> {
        self.transaction(operation, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cadence_revision_change_aborts_even_with_same_lock() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("data");
        let result = Store::new(&path).update(|_| fs::write(&path, b"[ ]"));
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert_eq!(fs::read(path)?, b"[ ]");
        Ok(())
    }

    #[test]
    fn cadence_expiry_is_strict() {
        let t = SystemTime::UNIX_EPOCH;
        assert!(!stale(t, t + Duration::from_secs(30)));
        assert!(stale(t, t + Duration::from_secs(31)));
        assert!(!stale(t + REFRESH, t));
    }

    #[test]
    fn cadence_refresh_only_touches_original_generation() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let mut lease = Lease::acquire(&dir.path().join("data"))?;
        lease.refresh()?;
        let pinned = lease.directory.metadata()?;
        assert!(same_generation(&pinned, &fs::metadata(&lease.path)?));
        fs::remove_dir(&lease.path)?;
        fs::create_dir(&lease.path)?;
        assert!(!same_generation(&pinned, &fs::metadata(&lease.path)?));
        assert!(lease.refresh().is_err());
        assert!(lease.release().is_err());
        Ok(())
    }
}
