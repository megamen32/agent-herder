//! File edge of the coordination channel: one JSONL file per channel under a
//! private root. The store only reads a file, hands the text to a pure
//! decision and appends the line it returns, under an exclusive `flock` so
//! herder writers never interleave. Agents writing by hand may append without
//! the lock; a whole line written with O_APPEND stays a whole line.

use super::channel::{Channel, Outcome, fold, validate_topic};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    os::unix::io::AsRawFd,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug)]
pub struct ChannelStore {
    root: PathBuf,
}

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

    /// One offer admission at a time across topics and workflow runs.
    pub(super) fn with_member_offers<R>(&self, offer: impl FnOnce() -> R) -> io::Result<R> {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&self.root)?;
        let file = open(&self.root.join("member-offers.lock"))?;
        let _lock = Lock::exclusive(&file)?;
        Ok(offer())
    }

    pub(super) fn read_topics(&self) -> io::Result<Vec<(String, Channel)>> {
        Ok(self.topics()?.into_iter().filter_map(|topic| {
            let channel = self.read(&self.topic_path(&topic)?).ok()?;
            Some((topic, channel))
        }).collect())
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
            if !content.is_empty() && !content.ends_with('\n') {
                // A hand-written last line without a newline must not glue
                // onto ours.
                file.write_all(b"\n")?;
            }
            append(&mut file, &line)?;
        }
        Ok(outcome.result)
    }
}

fn open(path: &Path) -> io::Result<fs::File> {
    OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)
}

fn append(file: &mut fs::File, line: &str) -> io::Result<()> {
    let mut bytes = Vec::with_capacity(line.len() + 1);
    bytes.extend_from_slice(line.as_bytes());
    bytes.push(b'\n');
    file.write_all(&bytes)
}

/// Waits until the file is on the disk: on a saturated disk that takes minutes.
fn reach_disk(file: &fs::File) -> io::Result<()> {
    #[cfg(test)]
    WAITED.with(|waited| waited.set(waited.get() + 1));
    file.sync_data()
}

#[cfg(test)]
thread_local!(pub(crate) static WAITED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });

/// Holds `flock` on a descriptor that outlives it (the file is dropped
/// after the lock, which also releases it if unlock were skipped).
struct Lock(std::os::unix::io::RawFd);

impl Lock {
    fn exclusive(file: &fs::File) -> io::Result<Self> {
        let fd = file.as_raw_fd();
        if unsafe { libc::flock(fd, libc::LOCK_EX) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(fd))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.0, libc::LOCK_UN);
        }
    }
}
