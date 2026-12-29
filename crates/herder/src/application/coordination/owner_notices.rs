//! Persisted, channel-agnostic notices for the owner.
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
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
    #[serde(default)]
    answers: BTreeMap<String, String>,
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

pub struct NoticeStore {
    path: PathBuf,
    data: Persisted,
}

impl NoticeStore {
    pub fn open(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        let data = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Persisted::default(),
            Err(error) => return Err(error),
        };
        Ok(Self { path, data })
    }
    pub fn publish(&mut self, notice: Notice) -> io::Result<bool> {
        if self.data.notices.iter().any(|known| known.id == notice.id) {
            return Ok(false);
        }
        self.data.notices.push(notice);
        self.save()?;
        Ok(true)
    }
    pub fn answer(&mut self, id: &str) -> io::Result<bool> {
        let Some(notice) = self.data.notices.iter_mut().find(|notice| notice.id == id) else {
            return Ok(false);
        };
        if notice.kind != NoticeKind::Question || notice.state != NoticeState::Open {
            return Ok(false);
        }
        notice.state = NoticeState::Answered;
        self.save()?;
        Ok(true)
    }
    pub fn answer_with_value(&mut self, id: &str, value: &str) -> io::Result<bool> {
        let Some(notice) = self.data.notices.iter_mut().find(|notice| notice.id == id) else {
            return Ok(false);
        };
        if notice.kind != NoticeKind::Question || notice.state != NoticeState::Open {
            return Ok(false);
        }
        notice.state = NoticeState::Answered;
        self.data.answers.insert(id.to_owned(), value.to_owned());
        self.save()?;
        Ok(true)
    }
    pub fn answer_value(&self, id: &str) -> Option<&str> {
        self.data.answers.get(id).map(String::as_str)
    }
    pub fn close(&mut self, id: &str) -> io::Result<bool> {
        let Some(notice) = self.data.notices.iter_mut().find(|notice| notice.id == id) else {
            return Ok(false);
        };
        if notice.state == NoticeState::Closed {
            return Ok(false);
        }
        notice.state = NoticeState::Closed;
        self.save()?;
        Ok(true)
    }
    pub fn claim_delivery(
        &mut self,
        notice_id: &str,
        channel: &str,
        device: &str,
    ) -> io::Result<bool> {
        let key = delivery_key(notice_id, channel, device);
        if !self
            .data
            .notices
            .iter()
            .any(|notice| notice.id == notice_id)
            || !self.data.deliveries.insert(key)
        {
            return Ok(false);
        }
        self.save()?;
        Ok(true)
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
    use std::time::{SystemTime, UNIX_EPOCH};
    fn path() -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("owner-notices-{nonce}.json"))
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
        let file = path();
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
        let file = path();
        let mut store = NoticeStore::open(&file).unwrap();
        store.publish(question("q1")).unwrap();
        assert!(store.claim_delivery("q1", "telegram", "phone").unwrap());
        assert!(!store.claim_delivery("q1", "telegram", "phone").unwrap());
        assert!(store.claim_delivery("q1", "web", "phone").unwrap());
        assert!(store.claim_delivery("q1", "telegram", "laptop").unwrap());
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
    fn restart_deduplicates_delivery_and_preserves_answer() {
        let file = path();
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
    fn answer_with_value_persists_the_owner_reply() {
        let file = path();
        let mut store = NoticeStore::open(&file).unwrap();
        store.publish(question("q1")).unwrap();
        assert!(store.answer_with_value("q1", "Синий").unwrap());
        drop(store);
        let restarted = NoticeStore::open(&file).unwrap();
        let notice = restarted.notices().next().unwrap();
        assert_eq!(restarted.answer_value("q1"), Some("Синий"));
        let _ = fs::remove_file(file);
    }

}
