//! File edge of the coordination channel: one JSONL file per channel under a
//! private root. The store only reads a file, hands the text to a pure
//! decision and appends the line it returns, under an exclusive `flock` so
//! herder writers never interleave. Agents writing by hand may append without
//! the lock; a whole line written with O_APPEND stays a whole line.

use super::channel::{Channel, Outcome, fold, validate_topic};
use std::{io, path::{Path, PathBuf}};
#[cfg(unix)]
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    os::unix::io::AsRawFd,
};

#[cfg(unix)]
#[derive(Clone, Debug)]
pub struct ChannelStore {
    root: PathBuf,
}

#[cfg(unix)]
impl ChannelStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// `$AGENT_HERDER_CHANNEL_DIR`, else `~/.local/state/agent-herder/channels`.
    pub fn from_env() -> Option<Self> {
        std::env::var_os("AGENT_HERDER_CHANNEL_DIR")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::home_dir().map(|home| home.join(".local/state/agent-herder/channels"))
            })
            .filter(|path| path.is_absolute())
            .map(Self::new)
    }

    /// The private secret topic links are derived from, created on first use.
    pub fn link_secret(&self, fresh: &str) -> io::Result<String> {
        let path = self.root.join("link-secret");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.root)?;
        let mut file = open(&path)?;
        let _lock = Lock::exclusive(&file)?;
        let mut secret = String::new();
        file.read_to_string(&mut secret)?;
        if secret.trim().is_empty() {
            append(&mut file, fresh)?;
            reach_disk(&file)?;
            return Ok(fresh.into());
        }
        Ok(secret.trim().into())
    }

    /// The chats known by their marks (`mailbox_marks`), one JSON line each.
    pub fn callers(&self) -> io::Result<String> {
        match fs::read(self.root.join("callers.jsonl")) {
            Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
            Err(error) => Err(error),
        }
    }

    pub fn add_caller(&self, line: &str) -> io::Result<()> {
        let mut file = open(&self.root.join("callers.jsonl"))?;
        let _lock = Lock::exclusive(&file)?;
        append(&mut file, line)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn topic_path(&self, topic: &str) -> Option<PathBuf> {
        validate_topic(topic)
            .ok()
            .map(|topic| self.root.join("topics").join(format!("{topic}.jsonl")))
    }

    /// Topic names that have a file, sorted.
    pub fn topics(&self) -> io::Result<Vec<String>> {
        let mut names = match fs::read_dir(self.root.join("topics")) {
            Ok(dir) => dir
                .filter_map(Result::ok)
                .filter_map(|entry| {
                    entry
                        .file_name()
                        .to_str()?
                        .strip_suffix(".jsonl")
                        .filter(|name| validate_topic(name).is_ok())
                        .map(str::to_owned)
                })
                .collect(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error),
        };
        names.sort();
        Ok(names)
    }

    /// Reads a channel without locking; a missing file is an empty channel.
    pub fn read(&self, path: &Path) -> io::Result<Channel> {
        match fs::read(path) {
            Ok(bytes) => Ok(fold(&String::from_utf8_lossy(&bytes))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Channel::default()),
            Err(error) => Err(error),
        }
    }

    /// Locks the file, folds it, lets `decide` choose a line and appends it.
    /// The file is created only when there is something to write; `decide`
    /// may run twice (once on the empty channel to find that out).
    /// The line is readable when this returns, but it is not waited for on
    /// the disk: a crash of herder loses nothing, a power cut may lose the
    /// last seconds. Waiting here held the topic lock for minutes.
    pub fn transact<R>(
        &self,
        path: &Path,
        decide: impl Fn(&Channel) -> Outcome<R>,
    ) -> io::Result<R> {
        if !path.exists() {
            let probe = decide(&Channel::default());
            if probe.line.is_none() {
                return Ok(probe.result);
            }
            let parent = path
                .parent()
                .ok_or_else(|| io::Error::other("channel path has no parent"))?;
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)?;
        }
        let mut file = open(path)?;
        let _lock = Lock::exclusive(&file)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        // A stray non-UTF-8 byte must cost one line, not the whole topic.
        let content = String::from_utf8_lossy(&bytes);
        let outcome = decide(&fold(&content));
        if let Some(line) = outcome.line {
            // Preserve the separator for a hand-written last line without
            // a newline, in the same append as the new JSONL record.
            file.write_all(&super::channel_records::append_bytes(&content, &line))?;
        }
        Ok(outcome.result)
    }
}

#[cfg(unix)]
fn open(path: &Path) -> io::Result<fs::File> {
    OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)
}

#[cfg(unix)]
fn append(file: &mut fs::File, line: &str) -> io::Result<()> {
    let mut bytes = Vec::with_capacity(line.len() + 1);
    bytes.extend_from_slice(line.as_bytes());
    bytes.push(b'\n');
    file.write_all(&bytes)
}

/// Waits until the file is on the disk: on a saturated disk that takes minutes.
#[cfg(unix)]
fn reach_disk(file: &fs::File) -> io::Result<()> {
    #[cfg(test)]
    WAITED.with(|waited| waited.set(waited.get() + 1));
    file.sync_data()
}

#[cfg(all(test, unix))]
thread_local!(pub(crate) static WAITED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });

/// Holds `flock` on a descriptor that outlives it (the file is dropped
/// after the lock, which also releases it if unlock were skipped).
#[cfg(unix)]
struct Lock(std::os::unix::io::RawFd);

#[cfg(unix)]
impl Lock {
    fn exclusive(file: &fs::File) -> io::Result<Self> {
        let fd = file.as_raw_fd();
        if unsafe { libc::flock(fd, libc::LOCK_EX) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(fd))
    }
}

#[cfg(unix)]
impl Drop for Lock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.0, libc::LOCK_UN);
        }
    }
}

// This is the same ChannelStore decision API, not a second coordination
// protocol. Windows accepts an already checked owner directory only; there
// is deliberately no environment/path constructor or root path escape.
#[cfg(windows)]
#[path = "../../windows_private_fs.rs"]
mod windows_private_fs;

#[cfg(windows)]
#[derive(Clone)]
pub struct ChannelStore {
    root: std::sync::Arc<windows_private_fs::PrivateDir>,
    storage_id: String,
}

#[cfg(windows)]
impl std::fmt::Debug for ChannelStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChannelStore").finish_non_exhaustive()
    }
}

#[cfg(windows)]
impl ChannelStore {
    /// Only an owner-selected, verified and preprovisioned root is accepted.
    /// Verify its exact versioned child binding before returning a store.
    /// The native transaction repeats this check under the stable lock.
    pub(crate) fn from_verified_root(
        root: windows_private_fs::PrivateDir,
        storage_id: String,
    ) -> io::Result<Self> {
        use std::ffi::OsStr;
        let guard = root.try_lock_store(OsStr::new("channels.lock"))?;
        let child = guard.open_marked_child(OsStr::new("topics"), OsStr::new("topics.json"), &storage_id)?;
        drop(child);
        drop(guard);
        Ok(Self { root: std::sync::Arc::new(root), storage_id })
    }

    /// A logical topic selector, not a path to open outside the verified
    /// native root. Keep the existing ChannelStore topic/read/transact shape.
    pub fn topic_path(&self, topic: &str) -> Option<PathBuf> {
        validate_topic(topic).ok().map(|topic| Path::new("topics").join(format!("{topic}.jsonl")))
    }

    fn topic<'a>(&self, path: &'a Path) -> io::Result<&'a str> {
        let topic = path.file_name().and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".jsonl"))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid channel topic"))?;
        if !self.topic_path(topic).is_some_and(|expected| expected.as_os_str() == path.as_os_str()) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid channel topic"));
        }
        Ok(topic)
    }

    pub fn read(&self, path: &Path) -> io::Result<Channel> {
        let records = windows_private_fs::WindowsTopicRecords::new(&self.root, &self.storage_id);
        Ok(fold(&records.read(self.topic(path)?)?))
    }

    pub fn transact<R>(
        &self,
        path: &Path,
        decide: impl Fn(&Channel) -> Outcome<R>,
    ) -> io::Result<R> {
        use windows_private_fs::AppendOutcome;
        let records = windows_private_fs::WindowsTopicRecords::new(&self.root, &self.storage_id);
        match records.transact(self.topic(path)?, |content| {
            let outcome = decide(&fold(content));
            (outcome.result, outcome.line)
        })? {
            AppendOutcome::Unchanged(result) | AppendOutcome::AppendVerified(result) => Ok(result),
            // No successful receipt before native same-handle readback.
            // This path cannot return a grant or retry a possibly applied effect.
            AppendOutcome::AppendUnconfirmed { error, .. } => Err(io::Error::other(
                format!("channel append outcome unconfirmed: {error}")
            )),
        }
    }

    // A future product owner binding must add these real native contracts;
    // unavailable is not an empty listing, no callers, or a minted secret.
    fn unsupported<T>() -> io::Result<T> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "verified Windows channel metadata unavailable"))
    }
    pub fn topics(&self) -> io::Result<Vec<String>> { Self::unsupported() }
    pub fn link_secret(&self, _fresh: &str) -> io::Result<String> { Self::unsupported() }
    pub fn callers(&self) -> io::Result<String> { Self::unsupported() }
    pub fn add_caller(&self, _line: &str) -> io::Result<()> { Self::unsupported() }
}

#[cfg(all(windows, test))]
mod windows_contract {
    use super::*;
    use super::super::channel::{Code, Kind, Post, PostDecision, PostInput, decide_post};

    fn post(
        store: &ChannelStore,
        topic: &Path,
        from: &str,
        text: &str,
        nonce: &str,
        reply_to: Option<u64>,
        new_id: &str,
    ) -> io::Result<Result<Post, Code>> {
        store.transact(topic, |channel| {
            let decision = decide_post(channel, PostInput {
                from, text, kind: Kind::Message, tag: None, to: vec![], reply_to,
                paths: vec![], ttl_ms: None, nonce: Some(nonce), via: None, verified: false,
            }, 0, "1970-01-01T00:00:00Z", new_id);
            match decision {
                Ok(PostDecision::Append { post, line }) => Outcome { result: Ok(post), line: Some(line) },
                Ok(PostDecision::Duplicate(post)) => Outcome { result: Ok(post), line: None },
                Err(code) => Outcome { result: Err(code), line: None },
            }
        })
    }

    #[test]
    fn native_channel_store_replays_real_mail_nonce_and_reply_receipts() {
        let (_wrong_fixture, wrong) = windows_private_fs::marked_topic_fixture("other-store");
        assert!(ChannelStore::from_verified_root(wrong, "exact-store".into()).is_err());
        let (_fixture, root) = windows_private_fs::marked_topic_fixture("exact-store");
        let store = ChannelStore::from_verified_root(root, "exact-store".into()).unwrap();
        let topic = store.topic_path("fixture-mail").unwrap();
        assert!(store.read(&topic).unwrap().posts.is_empty());
        // Existing pure decision: same nonce/content returns exact original
        // receipt, while a different content under the same nonce is refused.
        let first = post(&store, &topic, "sender", "fixture request", "one", None, "m-one").unwrap().unwrap();
        let retry = post(&store.clone(), &topic, "sender", "fixture request", "one", None, "m-retry").unwrap().unwrap();
        assert_eq!(retry, first);
        assert_eq!(post(&store, &topic, "sender", "different", "one", None, "m-conflict").unwrap(),
            Err("idempotency_conflict"));
        let reply = post(&store, &topic, "receiver", "fixture response", "two", Some(first.seq), "m-two").unwrap().unwrap();
        let reply_retry = post(&store, &topic, "receiver", "fixture response", "two", Some(first.seq), "m-two-retry").unwrap().unwrap();
        assert_eq!(reply_retry, reply);
        assert_eq!(reply.reply_to, Some(first.seq));
        let readback = store.read(&topic).unwrap();
        assert_eq!(readback.posts, vec![first, reply]);
        assert!(store.topic_path("../outside").is_none());
        assert!(store.read(Path::new("outside.jsonl")).is_err());
        assert!(store.read(&Path::new("topics").join("..").join("outside.jsonl")).is_err());
        assert_eq!(store.topics().unwrap_err().kind(), io::ErrorKind::Unsupported);
        assert_eq!(store.link_secret("unused").unwrap_err().kind(), io::ErrorKind::Unsupported);
        assert_eq!(store.callers().unwrap_err().kind(), io::ErrorKind::Unsupported);
        assert_eq!(store.add_caller("unused").unwrap_err().kind(), io::ErrorKind::Unsupported);
    }
}
