//! `go --quiet` keeps stdout and the trajectory silent until the turn ends.
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::{
    fs::{self, File},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

const DISCOVERY_INTERVAL: Duration = Duration::from_millis(250);
const SESSION_FILES: [&str; 2] = ["session.json", "history_agent.json"];
type Stamp = Option<(u64, u64, Option<SystemTime>)>;

pub(super) struct SessionActivity {
    sessions: PathBuf,
    pid: u32,
    started: DateTime<Utc>,
    host: Option<String>,
    last_search: Option<Instant>,
    session: Option<PathBuf>,
    previous: [Stamp; SESSION_FILES.len()],
}

impl SessionActivity {
    pub(super) fn new(home: &Path, pid: u32, started: DateTime<Utc>) -> Self {
        Self {
            sessions: home.join("sessions"),
            pid,
            started,
            host: hostname(),
            last_search: None,
            session: None,
            previous: [None; SESSION_FILES.len()],
        }
    }

    pub(super) fn poll(&mut self) -> bool {
        if self.session.is_none()
            && let Some(host) = &self.host
            && self
                .last_search
                .is_none_or(|last| last.elapsed() >= DISCOVERY_INTERVAL)
        {
            self.last_search = Some(Instant::now());
            self.session = find_session(&self.sessions, self.pid, self.started, host);
        }
        let Some(dir) = self.session.as_ref() else {
            return false;
        };
        let current = SESSION_FILES.map(|name| stamp(&dir.join(name)));
        std::mem::replace(&mut self.previous, current) != current
    }
}

fn stamp(path: &Path) -> Stamp {
    let metadata = path.symlink_metadata().ok()?;
    metadata
        .is_file()
        .then(|| (metadata.ino(), metadata.len(), metadata.modified().ok()))
}

fn hostname() -> Option<String> {
    let mut name = [0u8; 256];
    // FastAgent records Python's socket.gethostname() on the lease.
    if unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) } != 0 {
        return None;
    }
    let end = name.iter().position(|byte| *byte == 0)?;
    String::from_utf8(name[..end].to_vec()).ok()
}

#[derive(Deserialize)]
struct Owner {
    pid: u32,
    host: String,
    started_at: DateTime<Utc>,
    surface: String,
}

fn owns(owner: &Owner, pid: u32, started: DateTime<Utc>, host: &str) -> bool {
    owner.pid == pid
        && owner.host == host
        && owner.started_at >= started
        && owner.surface == "harness"
}

// FastAgent names root session leases <id>-<12 hex digits>.owner.json,
// truncating the readable prefix to 48 characters. Generated IDs fit.
fn session_id(filename: &str) -> Option<&str> {
    let (id, hash) = filename.strip_suffix(".owner.json")?.rsplit_once('-')?;
    if id.is_empty()
        || id.starts_with('-')
        || id.len() > 48
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        || hash.len() != 12
        || !hash.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return None;
    }
    // A nested path or truncated ID can share the readable prefix.
    use sha2::{Digest, Sha256};
    let expected: String = Sha256::digest(id.as_bytes())[..6]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    (hash == expected).then_some(id)
}

fn find_session(sessions: &Path, pid: u32, started: DateTime<Utc>, host: &str) -> Option<PathBuf> {
    let locks = sessions.join(".locks");
    if !sessions.symlink_metadata().ok()?.is_dir() || !locks.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    let mut matches = fs::read_dir(locks).ok()?.flatten().filter_map(|entry| {
        let name = entry.file_name();
        let name = name.to_str()?;
        if !name.ends_with(".owner.json") || !entry.file_type().ok()?.is_file() {
            return None;
        }
        let owner: Owner = serde_json::from_reader(File::open(entry.path()).ok()?).ok()?;
        if !owns(&owner, pid, started, host) {
            return None;
        }
        let session = sessions.join(session_id(name)?);
        session.symlink_metadata().ok()?.is_dir().then_some(session)
    });
    let session = matches.next()?;
    matches.next().is_none().then_some(session)
}

#[test]
fn rejects_stale_and_foreign_session_owners() {
    let first = "2026-12-30T09:00:00Z".parse::<DateTime<Utc>>().unwrap();
    let owner = Owner {
        pid: 40,
        host: "test".into(),
        started_at: first,
        surface: "harness".into(),
    };
    assert!(owns(&owner, 40, first, "test"));
    assert!(!owns(&owner, 41, first, "test"));
    assert!(!owns(&owner, 40, first, "other"));
    assert!(!owns(&owner, 40, first + Duration::from_secs(1), "test"));
    assert!(!owns(
        &Owner {
            surface: "acp".into(),
            ..owner
        },
        40,
        first,
        "test"
    ));
}

#[test]
fn only_root_sessions_match_the_lease_filename() {
    assert_eq!(
        session_id("2612301231-Sb9Rxx-a16e53c6b538.owner.json"),
        Some("2612301231-Sb9Rxx")
    );
    for name in [
        "../abc-000000000000.owner.json",
        "2612301231-Sb9Rxx-000000000000.owner.json",
        "2612301231-Sb9Rxx-a16e53c6b538.owner.lock",
    ] {
        assert_eq!(session_id(name), None, "{name}");
    }
}
