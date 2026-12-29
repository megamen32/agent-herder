//! Private durable per-source progression. The separate lock inode survives
//! atomic checkpoint replacement. Pending exact identities precede all writes.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::{fd::AsRawFd, unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt}},
    path::{Path, PathBuf},
    collections::BTreeMap,
};

const RECEIPT_ERROR: &str = "RAG receipt unavailable";
const RECONCILE: &str = "RAG source reconciliation required";
const MAX_STATE_BYTES: u64 = 4 * 1024 * 1024;

pub(super) fn completed_response(status: u16, body: &Value) -> bool {
    matches!(status, 200 | 201) && body["status"] == "ok" && body["result"]["status"] == "completed"
}
pub(super) fn count_response(status: u16, body: &Value) -> Option<usize> {
    (status == 200 && body["status"] == "ok").then_some(())?;
    usize::try_from(body["result"]["count"].as_u64()?).ok()
}

pub(super) type Points = BTreeMap<String,String>;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct State {
    version: u8,
    pub scope: String,
    pub committed: Points,
    // Only a fully reconciled source revision may suppress its next read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_complete_ms: Option<i64>,
    // Version 4 records only one homogeneous <=16-ID mutation batch's
    // exact post-state. Older full-source pending receipts are not adopted.
    pub pending: Option<Points>,
}
impl State {
    pub fn new(scope: &str) -> Self {
        Self { version: 4, scope: scope.into(), committed: Points::new(), source_fingerprint: None, last_complete_ms: None, pending: None }
    }
}

/// An unresolved recipient can contain either exact old or intended values
/// for each known ID. No foreign value, disappearance of an unchanged point,
/// or other point identity may be accepted, even when the total count agrees.
pub(super) fn valid_intermediate(old:&Points,target:&Points,observed:&Points)->bool {
    old.keys().chain(target.keys()).all(|id| {
        let (before,after,actual)=(old.get(id),target.get(id),observed.get(id));
        actual==before||actual==after
    }) && observed.keys().all(|id|old.contains_key(id)||target.contains_key(id))
}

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

fn load_state(path:&Path,scope:&str)->Result<Option<State>, &'static str> {
    let Some(bytes)=read_private(path)? else {return Ok(None);};
    let state:State=serde_json::from_slice(&bytes).map_err(|_|RECEIPT_ERROR)?;
    if state.version!=4 || state.scope!=scope || state.source_fingerprint.as_ref().is_some_and(|digest|
        state.pending.is_some() || digest.len()!=64 || !digest.bytes().all(|b|b.is_ascii_hexdigit()))
        || state.last_complete_ms.is_some_and(|time|time<0 || state.pending.is_some()) {return Err(RECONCILE);}
    Ok(Some(state))
}

pub(super) struct Checkpoint {
    dir: PathBuf,
    path: PathBuf,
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
        Ok(Self{dir:dir.into(),path:dir.join(format!("{key}.checkpoint.json")),_lock:lock})
    }
    /// A private atomic checkpoint read only; no directory, lock or state
    /// creation on a discovery sweep. The actual writer reloads under lock.
    pub fn peek(dir:&Path,key:&str,scope:&str)->Result<Option<State>, &'static str> {
        if key.len()!=64 || !key.bytes().all(|b|b.is_ascii_hexdigit()) {return Err(RECEIPT_ERROR);}
        let m=match fs::symlink_metadata(dir) {
            Ok(m)=>m,
            Err(e) if e.kind()==std::io::ErrorKind::NotFound=>return Ok(None),
            Err(_)=>return Err(RECEIPT_ERROR),
        };
        if !m.is_dir() || m.uid()!=unsafe{libc::geteuid()} || m.mode()&0o077!=0 {return Err(RECEIPT_ERROR);}
        load_state(&dir.join(format!("{key}.checkpoint.json")),scope)
    }
    pub fn load(&self, scope: &str) -> Result<(State,bool), &'static str> {
        Ok(match load_state(&self.path,scope)? {Some(state)=>(state,true),None=>(State::new(scope),false)})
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

    #[test]
    fn discovery_peek_never_creates_receipt_or_lock_and_reads_completion() {
        let tmp=tempfile::tempdir().unwrap();
        let dir=tmp.path().join("receipts");
        let key="d".repeat(64);
        assert!(Checkpoint::peek(&dir,&key,"scope").unwrap().is_none());
        assert!(!dir.exists());
        let lock=Checkpoint::open(&dir,&key).unwrap();
        let mut state=State::new("scope");
        state.last_complete_ms=Some(123);
        lock.save(&state).unwrap();
        let before=fs::metadata(&lock.path).unwrap();
        let seen=Checkpoint::peek(&dir,&key,"scope").unwrap().unwrap();
        let after=fs::metadata(&lock.path).unwrap();
        assert_eq!(seen.last_complete_ms,Some(123));
        assert_eq!((before.ino(),before.mtime(),before.mtime_nsec(),before.ctime(),before.ctime_nsec()),
            (after.ino(),after.mtime(),after.mtime_nsec(),after.ctime(),after.ctime_nsec()));
        assert!(Checkpoint::peek(&dir,&key,"foreign").is_err());
        state.pending=Some(Points::new());
        lock.save(&state).unwrap();
        assert!(Checkpoint::peek(&dir,&key,"scope").is_err());
    }

    #[test]
    fn only_a_completed_v4_receipt_can_retain_a_source_fingerprint() {
        let tmp=tempfile::tempdir().unwrap();
        let dir=tmp.path().join("receipts");
        let lock=Checkpoint::open(&dir,&"b".repeat(64)).unwrap();
        let mut state=State::new("scope");
        // Old v4 JSON omits the optional field; it never suppresses the first read.
        lock.save(&state).unwrap();
        assert!(lock.load("scope").unwrap().0.source_fingerprint.is_none());
        let digest="c".repeat(64);
        state.source_fingerprint=Some(digest.clone());
        lock.save(&state).unwrap();
        assert_eq!(lock.load("scope").unwrap().0.source_fingerprint,Some(digest));
        state.pending=Some(Points::new());
        lock.save(&state).unwrap();
        assert!(lock.load("scope").is_err());
        state.pending=None;
        state.source_fingerprint=Some("bad".into());
        lock.save(&state).unwrap();
        assert!(lock.load("scope").is_err());
    }

    #[test]
    fn durable_pending_restart_retains_exact_old_and_new_identities() {
        let tmp=tempfile::tempdir().unwrap();
        let dir=tmp.path().join("receipts");
        let key="a".repeat(64);
        let lock=Checkpoint::open(&dir,&key).unwrap();
        let (mut state,exists)=lock.load("scope").unwrap();
        assert!(!exists);
        state.committed=Points::from([("a".into(),"old".into()),("b".into(),"same".into())]);
        state.pending=Some(Points::from([("a".into(),"edited".into()),("b".into(),"same".into()),("c".into(),"new".into())]));
        lock.save(&state).unwrap();
        assert!(Checkpoint::open(&dir,&key).is_err());
        drop(lock);
        let lock=Checkpoint::open(&dir,&key).unwrap();
        let (state,exists)=lock.load("scope").unwrap();
        assert!(exists);
        assert!(lock.load("different").is_err());
        let target=state.pending.unwrap();
        assert!(valid_intermediate(&state.committed,&target,&Points::from([("a".into(),"edited".into()),("b".into(),"same".into())])));
        assert!(valid_intermediate(&state.committed,&target,&target));
        assert!(!valid_intermediate(&state.committed,&target,&Points::from([("a".into(),"foreign".into())])));
        assert!(!valid_intermediate(&state.committed,&target,&Points::new()));
        assert!(!valid_intermediate(&state.committed,&target,&Points::from([("a".into(),"old".into()),("unknown".into(),"x".into())])));
        let mut old_format=State::new("scope");
        old_format.version=3;
        lock.save(&old_format).unwrap();
        assert!(lock.load("scope").is_err(),"full-source v3 receipt cannot be adopted as one batch");
    }
}
