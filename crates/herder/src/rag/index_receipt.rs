//! Private durable per-source progression. The separate lock inode survives
//! atomic checkpoint replacement. Pending exact identities precede all writes.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::{fd::AsRawFd, unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt}},
    path::{Path, PathBuf},
};

const RECEIPT_ERROR: &str = "RAG receipt unavailable";
const RECONCILE: &str = "RAG source reconciliation required";
const MAX_STATE_BYTES: u64 = 4 * 1024 * 1024;

pub(super) fn write_status(status: u16) -> bool { matches!(status, 200 | 201) }
pub(super) fn completed_response(status: u16, body: &Value) -> bool {
    write_status(status) && body["status"] == "ok" && body["result"]["status"] == "completed"
}
pub(super) fn count_response(status: u16, body: &Value) -> Option<usize> {
    (status == 200 && body["status"] == "ok").then_some(())?;
    usize::try_from(body["result"]["count"].as_u64()?).ok()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry { pub id: String, pub hash: String }

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pending { pub entries: Vec<Entry>, pub fingerprint: String }

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct State {
    version: u8,
    pub scope: String,
    pub committed: Vec<Entry>,
    pub pending: Option<Pending>,
}
impl State {
    pub fn new(scope: &str) -> Self {
        Self { version: 2, scope: scope.into(), committed: vec![], pending: None }
    }
    pub fn require_prefix(&self, entries: &[Entry]) -> Result<(), &'static str> {
        if self.version != 2 || !entries.starts_with(&self.committed) ||
            self.pending.as_ref().is_some_and(|p|
                !entries[self.committed.len()..].starts_with(&p.entries))
        { return Err(RECONCILE); }
        Ok(())
    }
    pub fn complete(&mut self) -> Result<(), &'static str> {
        let pending = self.pending.take().ok_or(RECONCILE)?;
        self.committed.extend(pending.entries);
        Ok(())
    }
}

pub(super) struct Legacy { pub fingerprint: String, pub count: usize, pub completed: bool }

fn private_file(file: &File) -> Result<(), &'static str> {
    let m = file.metadata().map_err(|_| RECEIPT_ERROR)?;
    if !m.is_file() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 || m.nlink() != 1 {
        return Err(RECEIPT_ERROR);
    }
    Ok(())
}
fn read_private(path: &Path) -> Result<Option<Vec<u8>>, &'static str> {
    let file = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(RECEIPT_ERROR),
    };
    private_file(&file)?;
    let mut bytes = vec![];
    file.take(MAX_STATE_BYTES+1).read_to_end(&mut bytes).map_err(|_| RECEIPT_ERROR)?;
    if bytes.len() as u64 > MAX_STATE_BYTES { return Err(RECEIPT_ERROR); }
    Ok(Some(bytes))
}

pub(super) struct Checkpoint {
    dir: PathBuf,
    path: PathBuf,
    legacy: PathBuf,
    _lock: File,
}
impl Checkpoint {
    pub fn open(dir: &Path, key: &str) -> Result<Self, &'static str> {
        if key.len()!=64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) { return Err(RECEIPT_ERROR); }
        match fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(_) => return Err(RECEIPT_ERROR),
        }
        let m = fs::symlink_metadata(dir).map_err(|_| RECEIPT_ERROR)?;
        if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 {
            return Err(RECEIPT_ERROR);
        }
        let lock = OpenOptions::new().read(true).write(true).create(true).mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(dir.join(format!("{key}.lock")))
            .map_err(|_| RECEIPT_ERROR)?;
        private_file(&lock)?;
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err("RAG source indexing already active");
        }
        Ok(Self{dir:dir.into(),path:dir.join(format!("{key}.v2.json")),
            legacy:dir.join(format!("{key}.jsonl")),_lock:lock})
    }
    pub fn load(&self, scope: &str) -> Result<State, &'static str> {
        let Some(bytes) = read_private(&self.path)? else {return Ok(State::new(scope));};
        let state: State = serde_json::from_slice(&bytes).map_err(|_| RECEIPT_ERROR)?;
        if state.version != 2 || state.scope != scope {return Err(RECONCILE);}
        Ok(state)
    }
    pub fn legacy(&self) -> Result<Option<Legacy>, &'static str> {
        // Read old marker's exact fingerprint only. Never delete or bypass it
        // until current prefix and authoritative vector count agree.
        if read_private(&self.path)?.is_some() {return Ok(None);}
        let Some(bytes)=read_private(&self.legacy)? else {return Ok(None);};
        let mut lines=bytes.split(|b|*b==b'\n').filter(|l| !l.is_empty());
        let first: Value=serde_json::from_slice(lines.next().ok_or(RECONCILE)?).map_err(|_| RECONCILE)?;
        let fingerprint=first["source_fingerprint"].as_str().ok_or(RECONCILE)?.to_owned();
        let count=usize::try_from(first["points"].as_u64().ok_or(RECONCILE)?).map_err(|_|RECONCILE)?;
        if first["state"]!="pending" || count==0 || fingerprint.len()!=64 {return Err(RECONCILE);}
        let completed=if let Some(line)=lines.next() {
            let end: Value=serde_json::from_slice(line).map_err(|_|RECONCILE)?;
            if end["state"]!="completed" || end["points"].as_u64()!=Some(count as u64) || lines.next().is_some(){return Err(RECONCILE);}
            true
        } else {false};
        Ok(Some(Legacy{fingerprint,count,completed}))
    }
    pub fn save(&self, state: &State) -> Result<(), &'static str> {
        let bytes=serde_json::to_vec(state).map_err(|_|RECEIPT_ERROR)?;
        if bytes.len() as u64 > MAX_STATE_BYTES {return Err(RECEIPT_ERROR);}
        let mut temp=tempfile::NamedTempFile::new_in(&self.dir).map_err(|_|RECEIPT_ERROR)?;
        private_file(temp.as_file())?;
        temp.write_all(&bytes).and_then(|_|temp.as_file().sync_all()).map_err(|_|RECEIPT_ERROR)?;
        temp.persist(&self.path).map_err(|_|RECEIPT_ERROR)?;
        File::open(&self.dir).and_then(|d|d.sync_all()).map_err(|_|RECEIPT_ERROR)?;
        File::open(self.dir.parent().ok_or(RECEIPT_ERROR)?).and_then(|d|d.sync_all()).map_err(|_|RECEIPT_ERROR)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn exact_ack_and_count_only() {
        for status in [202,206] {
            assert!(!completed_response(status,&json!({"status":"ok","result":{"status":"completed"}})));
            assert_eq!(count_response(status,&json!({"status":"ok","result":{"count":3}})),None);
        }
        assert!(!completed_response(200,&json!({"result":{"status":"completed"}})));
        assert!(completed_response(200,&json!({"status":"ok","result":{"status":"completed"}})));
        assert_eq!(count_response(200,&json!({"status":"ok","result":{"count":3}})),Some(3));
    }
    fn entry(id:&str) -> Entry {Entry{id:id.into(),hash:id.into()}}
    #[test]
    fn durable_pending_restart_and_append_only_progression() {
        let tmp=tempfile::tempdir().unwrap();
        let dir=tmp.path().join("receipts");
        let key="a".repeat(64);
        let lock=Checkpoint::open(&dir,&key).unwrap();
        let mut state=lock.load("scope").unwrap();
        state.pending=Some(Pending{entries:vec![entry("a")],fingerprint:"fp".into()});
        lock.save(&state).unwrap();
        assert!(Checkpoint::open(&dir,&key).is_err());
        drop(lock);
        let lock=Checkpoint::open(&dir,&key).unwrap();
        let mut state=lock.load("scope").unwrap();
        assert!(state.require_prefix(&[entry("a"),entry("b")]).is_ok());
        assert!(state.require_prefix(&[entry("b")]).is_err());
        assert!(lock.load("other").is_err());
        state.complete().unwrap();
        lock.save(&state).unwrap();
        drop(lock);
        let lock=Checkpoint::open(&dir,&key).unwrap();
        let state=lock.load("scope").unwrap();
        assert_eq!(state.committed,vec![entry("a")]);
        assert!(state.pending.is_none());
        assert!(state.require_prefix(&[entry("a"),entry("b")]).is_ok());
    }
    #[test]
    fn legacy_pending_and_completed_have_distinct_recovery_claims() {
        let tmp=tempfile::tempdir().unwrap();
        let dir=tmp.path().join("receipts");
        let key="b".repeat(64);
        let lock=Checkpoint::open(&dir,&key).unwrap();
        let mut old=OpenOptions::new().create_new(true).write(true).mode(0o600)
            .open(dir.join(format!("{key}.jsonl"))).unwrap();
        let fingerprint="c".repeat(64);
        writeln!(old,"{}",json!({"state":"pending","points":2,"source_fingerprint":fingerprint})).unwrap();
        old.sync_all().unwrap();
        let pending=lock.legacy().unwrap().unwrap();
        assert_eq!(pending.count,2);
        assert_eq!(pending.fingerprint,fingerprint);
        assert!(!pending.completed);
        writeln!(old,"{}",json!({"state":"completed","points":2})).unwrap();
        old.sync_all().unwrap();
        assert!(lock.legacy().unwrap().unwrap().completed);
    }

}
