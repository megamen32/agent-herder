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
    // Version 4 records only one homogeneous <=16-ID mutation batch's
    // exact post-state. Older full-source pending receipts are not adopted.
    pub pending: Option<Points>,
}
impl State {
    pub fn new(scope: &str) -> Self {
        Self { version: 4, scope: scope.into(), committed: Points::new(), source_fingerprint: None, pending: None }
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
    pub fn load(&self, scope: &str) -> Result<(State,bool), &'static str> {
        let Some(bytes) = read_private(&self.path)? else {return Ok((State::new(scope),false));};
        let state: State = serde_json::from_slice(&bytes).map_err(|_| RECEIPT_ERROR)?;
        if state.version != 4 || state.scope != scope || state.source_fingerprint.as_ref().is_some_and(|digest|
            state.pending.is_some() || digest.len()!=64 || !digest.bytes().all(|b| b.is_ascii_hexdigit())) {return Err(RECONCILE);}
        Ok((state,true))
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
