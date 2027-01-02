//! Notices kept on disk, surviving a restart. One JSON file written whole
//! through a temp file and a rename. Each channel's sends are remembered per
//! device, so nothing goes out twice per channel and device.
use super::model::{Choice, Kind, Notice, State};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs, io,
    io::Write,
    path::{Path, PathBuf},
};

/// Notices that are no longer open are forgotten after this long.
pub const KEEP_SECONDS: i64 = 7 * 24 * 60 * 60;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Data {
    #[serde(default)]
    pub notices: Vec<Notice>,
    /// Keys of what went out, see [`key`].
    #[serde(default)]
    pub sent: BTreeSet<String>,
    /// Sessions the owner called «Не моя».
    #[serde(default)]
    pub silenced: BTreeSet<String>,
}

/// What went out: a ring or a close of one notice, on one channel and device.
pub fn key(what: &str, notice: &str, channel: &str, device: &str) -> String {
    format!("{what}\u{1f}{notice}\u{1f}{channel}\u{1f}{device}")
}

pub struct Store {
    path: PathBuf,
    data: Data,
}

impl Store {
    pub fn open(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        let data = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Data::default(),
            Err(e) => return Err(e),
        };
        Ok(Self { path, data })
    }
    pub fn data(&self) -> &Data {
        &self.data
    }
    pub fn notice(&self, id: &str) -> Option<&Notice> {
        self.data.notices.iter().find(|n| n.id == id)
    }
    /// A new notice is kept; a known id keeps what it has (one turn, one
    /// notice). A question of a silenced session is never kept. Returns
    /// whether it was new.
    pub fn publish(&mut self, notice: Notice) -> io::Result<bool> {
        if self.notice(&notice.id).is_some()
            || (notice.kind == Kind::Question && self.data.silenced.contains(&notice.session))
        {
            return Ok(false);
        }
        self.data.notices.push(notice);
        if let Err(e) = self.save() {
            self.data.notices.pop();
            return Err(e);
        }
        Ok(true)
    }
    /// Answered on any device, or gone from its source: no longer open.
    pub fn settle(&mut self, id: &str, state: State) -> io::Result<bool> {
        let Some(pos) = self.data.notices.iter().position(|n| n.id == id && n.state == State::Open
            && state != State::Open) else {
            return Ok(false);
        };
        self.data.notices[pos].state = state;
        if let Err(err) = self.save() {
            self.data.notices[pos].state = State::Open;
            return Err(err);
        }
        Ok(true)
    }
    /// «Не моя»: the session is silent for good, its open notices close.
    pub fn silence(&mut self, session: &str) -> io::Result<()> {
        self.data.silenced.insert(session.to_owned());
        for n in self
            .data
            .notices
            .iter_mut()
            .filter(|n| n.session == session && n.state == State::Open)
        {
            n.state = State::Closed;
        }
        self.save()
    }
    /// Reserve a single option durably. An open notice with a choice is
    /// awaiting the delivery receipt; it is not answered merely by a tap.
    pub fn choose(&mut self, id: &str, index: usize) -> io::Result<Option<Choice>> {
        let Some(pos) = self.data.notices.iter().position(|n| {
            n.id == id && n.kind == Kind::Finished && n.state == State::Open
                && n.chosen.is_none() && index < n.options.len()
        }) else {
            return Ok(None);
        };
        let choice = self.data.notices[pos].options[index].clone();
        self.data.notices[pos].chosen = Some(index);
        if let Err(err) = self.save() {
            self.data.notices[pos].chosen = None;
            return Err(err);
        }
        Ok(Some(choice))
    }
    /// Release only the still-current option after its durable receipt proves
    /// that no input was sent. The caller must still check its key on a new tap.
    pub fn release_choice(&mut self, id: &str, index: usize) -> io::Result<bool> {
        let Some(pos) = self.data.notices.iter().position(|n| {
            n.id == id && n.kind == Kind::Finished && n.state == State::Open
                && n.chosen == Some(index)
        }) else {
            return Ok(false);
        };
        self.data.notices[pos].chosen = None;
        if let Err(err) = self.save() {
            self.data.notices[pos].chosen = Some(index);
            return Err(err);
        }
        Ok(true)
    }
    /// Take a send before it goes out. False: it went out already.
    pub fn claim(&mut self, sent_key: &str) -> io::Result<bool> {
        if !self.data.sent.insert(sent_key.to_owned()) {
            return Ok(false);
        }
        if let Err(e) = self.save() {
            self.data.sent.remove(sent_key);
            return Err(e);
        }
        Ok(true)
    }
    /// The send failed: give it back, the next look tries again.
    pub fn release(&mut self, sent_key: &str) -> io::Result<()> {
        if self.data.sent.remove(sent_key) && let Err(e) = self.save() {
            self.data.sent.insert(sent_key.to_owned());
            return Err(e);
        }
        Ok(())
    }
    /// The line of a notice that came without one.
    pub fn set_text(&mut self, id: &str, text: String) -> io::Result<()> {
        if let Some(n) = self.data.notices.iter_mut().find(|n| n.id == id) {
            n.text = text;
            self.save()?;
        }
        Ok(())
    }
    /// Forget settled notices and ends of sessions (nobody settles those)
    /// older than [`KEEP_SECONDS`], and their sends.
    pub fn prune(&mut self, now: i64) -> io::Result<()> {
        let old = |n: &Notice| {
            (n.state != State::Open || n.kind == Kind::Finished)
                && now.saturating_sub(n.at) > KEEP_SECONDS
        };
        let gone: BTreeSet<String> = self
            .data
            .notices
            .iter()
            .filter(|n| old(n))
            .map(|n| n.id.clone())
            .collect();
        if gone.is_empty() {
            return Ok(());
        }
        self.data.notices.retain(|n| !gone.contains(&n.id));
        self.data
            .sent
            .retain(|k| k.split('\u{1f}').nth(1).is_none_or(|id| !gone.contains(id)));
        self.save()
    }
    fn save(&self) -> io::Result<()> {
        let parent = self.path.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;
        let tmp = self.path.with_extension("tmp");
        let bytes = serde_json::to_vec(&self.data)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(tmp, &self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::super::model::Whose;
    use super::*;

    fn question(id: &str, session: &str) -> Notice {
        Notice {
            id: id.into(),
            kind: Kind::Question,
            session: session.into(),
            title: "Release".into(),
            text: "Ship it?".into(),
            address: format!("/questions?question={id}"),
            at: 100,
            state: State::Open,
            whose: Whose::Owner,
            project: None,
            ring_at: Some(100),
            options: vec![],
            chosen: None,
        }
    }

    #[test]
    fn a_restart_repeats_nothing_and_keeps_the_answer() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("notices.json");
        {
            let mut store = Store::open(&file).unwrap();
            assert!(store.publish(question("q1", "s")).unwrap());
            assert!(!store.publish(question("q1", "s")).unwrap());
            assert!(store
                .claim(&key("ring", "q1", "web_push", "phone"))
                .unwrap());
            assert!(store.settle("q1", State::Answered).unwrap());
        }
        let mut again = Store::open(&file).unwrap();
        assert!(!again.publish(question("q1", "s")).unwrap());
        assert!(!again
            .claim(&key("ring", "q1", "web_push", "phone"))
            .unwrap());
        assert!(again
            .claim(&key("ring", "q1", "web_push", "laptop"))
            .unwrap());
        assert_eq!(again.notice("q1").unwrap().state, State::Answered);
        assert!(
            !again.settle("q1", State::Closed).unwrap(),
            "a settled notice stays as it is"
        );
    }

    #[test]
    fn not_mine_silences_the_session_for_good() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("n.json")).unwrap();
        store.publish(question("q1", "s")).unwrap();
        store.silence("s").unwrap();
        assert_eq!(store.notice("q1").unwrap().state, State::Closed);
        assert!(
            !store.publish(question("q2", "s")).unwrap(),
            "a later question of it is never kept"
        );
        let store = Store::open(dir.path().join("n.json")).unwrap();
        assert!(store.data().silenced.contains("s"));
    }

    #[test]
    fn a_chosen_option_is_reserved_once_and_stays_open_until_settled() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("n.json")).unwrap();
        let mut n = question("finished:s:t", "s");
        n.kind = Kind::Finished;
        n.options = vec![Choice {
            label: "Дальше".into(),
            text: "Продолжай".into(),
        }];
        store.publish(n).unwrap();
        assert_eq!(
            store.choose("finished:s:t", 1).unwrap(),
            None,
            "no such option"
        );
        assert_eq!(
            store.choose("finished:s:t", 0).unwrap().unwrap().text,
            "Продолжай"
        );
        assert_eq!(store.choose("finished:s:t", 0).unwrap(), None);
        assert_eq!(store.notice("finished:s:t").unwrap().state, State::Open);
        let mut store = Store::open(dir.path().join("n.json")).unwrap();
        assert_eq!(
            store.choose("finished:s:t", 0).unwrap(),
            None,
            "not again after a restart"
        );
        assert_eq!(store.notice("finished:s:t").unwrap().chosen, Some(0));
        assert_eq!(store.notice("finished:s:t").unwrap().state, State::Open);
        assert!(!store.release_choice("finished:s:t", 1).unwrap());
        assert!(store.release_choice("finished:s:t", 0).unwrap());
        assert!(!store.release_choice("finished:s:t", 0).unwrap());
        let mut store = Store::open(dir.path().join("n.json")).unwrap();
        assert_eq!(store.notice("finished:s:t").unwrap().chosen, None);
        assert!(store.choose("finished:s:t", 0).unwrap().is_some());
        assert!(store.settle("finished:s:t", State::Answered).unwrap());
        assert!(!store.release_choice("finished:s:t", 0).unwrap());
        assert_eq!(store.notice("finished:s:t").unwrap().state, State::Answered);
    }

    #[test]
    fn prune_forgets_old_settled_notices_and_their_sends() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("n.json")).unwrap();
        store.publish(question("old", "s")).unwrap();
        store.publish(question("open", "s")).unwrap();
        store
            .publish(Notice {
                kind: Kind::Finished,
                ..question("finished:s:t", "s")
            })
            .unwrap();
        store
            .claim(&key("ring", "old", "web_push", "phone"))
            .unwrap();
        store.settle("old", State::Answered).unwrap();
        store.prune(100 + KEEP_SECONDS + 1).unwrap();
        assert!(store.notice("old").is_none());
        assert!(
            store.notice("open").is_some(),
            "an open question is kept however old"
        );
        assert!(
            store.notice("finished:s:t").is_none(),
            "nobody settles the end of a session, so it goes by age"
        );
        assert!(store.data().sent.is_empty());
    }
}
