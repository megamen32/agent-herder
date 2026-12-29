//! Persisted, channel-agnostic notices for the owner.
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    io,
    path::{Path, PathBuf},
    os::unix::io::AsRawFd,
    time::Duration,
};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeKind {
    Question,
    FinishedSession,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeState {
    Open,
    Answered,
    Closed,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Notice {
    pub id: String,
    pub kind: NoticeKind,
    pub body: String,
    pub state: NoticeState,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
struct Persisted {
    notices: Vec<Notice>,
    deliveries: BTreeSet<String>,
}

pub fn delivery_key(notice_id: &str, channel: &str, device: &str) -> String {
    format!("{notice_id}\u{1f}{channel}\u{1f}{device}")
}

pub fn finished_session_eligible(
    finished: bool,
    has_final_result: bool,
    unresolved_question: bool,
    already_announced: bool,
) -> bool {
    finished && has_final_result && !unresolved_question && !already_announced
}

fn read_persisted(path: &Path) -> io::Result<Persisted> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Persisted::default()),
        Err(error) => Err(error),
    }
}

struct FileLock(std::os::unix::io::RawFd);

impl FileLock {
    fn exclusive(file: &fs::File) -> io::Result<Self> {
        let fd = file.as_raw_fd();
        if unsafe { libc::flock(fd, libc::LOCK_EX) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(fd))
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        unsafe { libc::flock(self.0, libc::LOCK_UN); }
    }
}

pub struct NoticeStore {
    path: PathBuf,
    data: Persisted,
}

impl NoticeStore {
    pub fn open(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        let data = read_persisted(&path)?;
        Ok(Self { path, data })
    }
    pub fn publish(&mut self, notice: Notice) -> io::Result<bool> {
        self.with_lock(|data| {
            if data.notices.iter().any(|known| known.id == notice.id) {
                return Ok((false, false));
            }
            data.notices.push(notice);
            Ok((true, true))
        })
    }
    pub fn answer(&mut self, id: &str) -> io::Result<bool> {
        self.with_lock(|data| {
            let Some(notice) = data.notices.iter_mut().find(|notice| notice.id == id) else {
                return Ok((false, false));
            };
            if notice.kind != NoticeKind::Question || notice.state != NoticeState::Open {
                return Ok((false, false));
            }
            notice.state = NoticeState::Answered;
            Ok((true, true))
        })
    }
    pub fn close(&mut self, id: &str) -> io::Result<bool> {
        self.with_lock(|data| {
            let Some(notice) = data.notices.iter_mut().find(|notice| notice.id == id) else {
                return Ok((false, false));
            };
            if notice.state == NoticeState::Closed {
                return Ok((false, false));
            }
            notice.state = NoticeState::Closed;
            Ok((true, true))
        })
    }
    pub fn claim_delivery(&mut self, notice_id: &str, channel: &str, device: &str) -> io::Result<bool> {
        self.with_lock(|data| {
            let key = delivery_key(notice_id, channel, device);
            if !data
                .notices
                .iter()
                .any(|notice| notice.id == notice_id && notice.state == NoticeState::Open)
                || !data.deliveries.insert(key)
            {
                return Ok((false, false));
            }
            Ok((true, true))
        })
    }
    pub fn release_delivery(&mut self, notice_id: &str, channel: &str, device: &str) -> io::Result<bool> {
        self.with_lock(|data| {
            let key = delivery_key(notice_id, channel, device);
            if !data.deliveries.remove(&key) {
                return Ok((false, false));
            }
            Ok((true, true))
        })
    }
    fn with_lock<T>(&mut self, f: impl FnOnce(&mut Persisted) -> io::Result<(T, bool)>) -> io::Result<T> {
        let parent = self.path.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;
        let lock_path = self.path.with_extension("lock");
        let lock_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(&lock_path)?;
        let _lock = FileLock::exclusive(&lock_file)?;
        let result = (|| {
            self.data = read_persisted(&self.path)?;
            let (value, changed) = f(&mut self.data)?;
            if changed {
                self.save()?;
            }
            Ok(value)
        })();
        result
    }
    pub fn notices(&self) -> impl Iterator<Item = &Notice> {
        self.data.notices.iter()
    }
    fn save(&self) -> io::Result<()> {
        let parent = self.path.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;
        let tmp = self.path.with_extension("tmp");
        let bytes = serde_json::to_vec(&self.data)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        fs::write(&tmp, bytes)?;
        fs::rename(tmp, &self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn path() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("owner-notices.json");
        (dir, file)
    }
    fn question(id: &str) -> Notice {
        Notice {
            id: id.into(),
            kind: NoticeKind::Question,
            body: "choose".into(),
            state: NoticeState::Open,
        }
    }
    #[test]
    fn lifecycle_is_persisted_and_duplicate_publish_is_idempotent() {
        let (_dir, file) = path();
        let mut store = NoticeStore::open(&file).unwrap();
        assert!(store.publish(question("q1")).unwrap());
        assert!(!store.publish(question("q1")).unwrap());
        assert!(store.answer("q1").unwrap());
        assert!(!store.answer("q1").unwrap());
        drop(store);
        let store = NoticeStore::open(&file).unwrap();
        assert_eq!(store.notices().next().unwrap().state, NoticeState::Answered);
        let _ = fs::remove_file(file);
    }
    #[test]
    fn one_notice_is_claimed_once_per_channel_and_device() {
        let (_dir, file) = path();
        let mut store = NoticeStore::open(&file).unwrap();
        store.publish(question("q1")).unwrap();
        assert!(store.claim_delivery("q1", "telegram", "phone").unwrap());
        assert!(!store.claim_delivery("q1", "telegram", "phone").unwrap());
        assert!(store.claim_delivery("q1", "web", "phone").unwrap());
        assert!(store.claim_delivery("q1", "telegram", "laptop").unwrap());
        let _ = fs::remove_file(file);
    }
    #[test]
    fn answered_notice_cannot_be_claimed_for_delivery() {
        let (_dir, file) = path();
        let mut store = NoticeStore::open(&file).unwrap();
        store.publish(question("q1")).unwrap();
        assert!(store.answer("q1").unwrap());
        assert!(!store.claim_delivery("q1", "telegram", "phone").unwrap());
        let _ = fs::remove_file(file);
    }
    #[test]
    fn finished_session_requires_final_result_and_no_open_question() {
        assert!(finished_session_eligible(true, true, false, false));
        for input in [
            (false, true, false, false),
            (true, false, false, false),
            (true, true, true, false),
            (true, true, false, true),
        ] {
            assert!(!finished_session_eligible(
                input.0, input.1, input.2, input.3
            ));
        }
    }
    #[test]
    fn stale_lock_file_does_not_block_first_mutation() {
        let (_dir, file) = path();
        fs::write(file.with_extension("lock"), b"stale").unwrap();
        let mut store = NoticeStore::open(&file).unwrap();
        assert!(store.publish(question("q1")).unwrap());
    }

    #[test]
    fn restart_deduplicates_delivery_and_preserves_answer() {
        let (_dir, file) = path();
        {
            let mut store = NoticeStore::open(&file).unwrap();
            store.publish(question("q1")).unwrap();
            assert!(store.claim_delivery("q1", "telegram", "phone").unwrap());
            store.answer("q1").unwrap();
        }
        let mut restarted = NoticeStore::open(&file).unwrap();
        assert!(!restarted.claim_delivery("q1", "telegram", "phone").unwrap());
        assert_eq!(
            restarted.notices().next().unwrap().state,
            NoticeState::Answered
        );
        let _ = fs::remove_file(file);
    }
    #[test]
    fn failed_delivery_retry_and_concurrent_update_preserve_both() {
        let (_dir, file) = path();
        let mut worker = NoticeStore::open(&file).unwrap();
        worker.publish(question("q1")).unwrap();
        assert!(worker.claim_delivery("q1", "telegram", "phone").unwrap());
        assert!(worker.release_delivery("q1", "telegram", "phone").unwrap());
        let mut callback = NoticeStore::open(&file).unwrap();
        assert!(callback.claim_delivery("q1", "telegram", "phone").unwrap());
        assert!(callback.answer("q1").unwrap());
        assert!(worker.release_delivery("q1", "telegram", "phone").unwrap());
        let mut restarted = NoticeStore::open(&file).unwrap();
        assert_eq!(restarted.notices().next().unwrap().state, NoticeState::Answered);
        assert!(!restarted.claim_delivery("q1", "telegram", "phone").unwrap());
    }

}
