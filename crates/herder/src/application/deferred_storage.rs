//! Rust-owned inbox storage. The legacy TS writer must be stopped before use.
use super::deferred::{
    ActiveInput, ActiveState, ActiveTurn, DeferredMessage, Inbox, State, Storage,
};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize)]
struct Snapshot {
    version: u8,
    revision: u64,
    inbox: Inbox,
}

#[derive(Deserialize)]
struct Legacy {
    version: u8,
    messages: Vec<LegacyRow>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyRow {
    id: String,
    session_id: String,
    message: String,
    created_at: String,
    harness: Option<String>,
    task_options: Option<serde_json::Map<String, serde_json::Value>>,
    active_turn: Option<LegacyActive>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyActive {
    harness: String,
    identity: String,
    input_id: String,
    digest: String,
    expires_at: u64,
    state: String,
    #[serde(default)]
    deferred_ids: Vec<String>,
}

fn invalid(message: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_string())
}

fn digest(hex: &str) -> io::Result<[u8; 32]> {
    if hex.len() != 64 || !hex.is_ascii() {
        return Err(invalid("invalid digest length"));
    }
    let mut result = [0; 32];
    for (i, byte) in result.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(invalid)?;
    }
    Ok(result)
}

fn decode(data: &[u8]) -> io::Result<(u64, Inbox)> {
    let value: serde_json::Value = serde_json::from_slice(data).map_err(invalid)?;
    match value.get("version").and_then(|v| v.as_u64()) {
        Some(2) => {
            let snapshot: Snapshot = serde_json::from_value(value).map_err(invalid)?;
            Ok((snapshot.revision, snapshot.inbox))
        }
        Some(1) => {
            let legacy: Legacy = serde_json::from_value(value).map_err(invalid)?;
            debug_assert_eq!(legacy.version, 1);
            let mut inbox = Inbox::default();
            for row in legacy.messages {
                let created_at = chrono::DateTime::parse_from_rfc3339(&row.created_at)
                    .map_err(invalid)?
                    .timestamp_millis()
                    .try_into()
                    .map_err(invalid)?;
                if let Some(active) = row.active_turn {
                    let state = match active.state.as_str() {
                        "pending" => ActiveState::Pending,
                        "offered" => ActiveState::Offered,
                        "hook_returned" => ActiveState::HookReturned,
                        "expired" => ActiveState::Expired,
                        _ => return Err(invalid("invalid active state")),
                    };
                    inbox.active.push(ActiveTurn {
                        input: ActiveInput {
                            id: row.id,
                            harness: active.harness,
                            session_id: row.session_id,
                            identity: active.identity,
                            input_id: active.input_id,
                            message: row.message,
                            deferred_ids: active.deferred_ids,
                        },
                        created_at,
                        expires_at: active.expires_at,
                        digest: digest(&active.digest)?,
                        state,
                    });
                } else {
                    inbox.messages.push(DeferredMessage {
                        id: row.id,
                        session_id: row.session_id,
                        harness: row.harness,
                        message: row.message,
                        created_at,
                        task_options: row.task_options,
                        state: State::Pending,
                    });
                }
            }
            Ok((0, inbox))
        }
        _ => Err(invalid("unsupported deferred inbox version")),
    }
}

pub struct FileStorage {
    path: PathBuf,
}

impl FileStorage {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    fn parent(&self) -> &Path {
        self.path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
    }

    fn lock(&self) -> io::Result<File> {
        fs::create_dir_all(self.parent())?;
        let mut name = self.path.as_os_str().to_os_string();
        name.push(".lock");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(name)?;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(file)
    }

    fn read(&self) -> io::Result<(u64, Inbox)> {
        match fs::read(&self.path) {
            Ok(data) => decode(&data),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok((0, Inbox::default())),
            Err(e) => Err(e),
        }
    }
}

impl Storage for FileStorage {
    type Error = io::Error;

    fn load(&self) -> io::Result<(u64, Inbox)> {
        let _lock = self.lock()?;
        self.read()
    }

    fn compare_exchange(&self, revision: u64, next: &Inbox) -> io::Result<bool> {
        let _lock = self.lock()?;
        if self.read()?.0 != revision {
            return Ok(false);
        }
        let new_revision = revision
            .checked_add(1)
            .ok_or_else(|| invalid("revision overflow"))?;
        let data = serde_json::to_vec(&Snapshot {
            version: 2,
            revision: new_revision,
            inbox: next.clone(),
        })
        .map_err(invalid)?;
        let mut temp = tempfile::NamedTempFile::new_in(self.parent())?;
        temp.write_all(&data)?;
        temp.as_file().sync_all()?;
        if let Err(error) = temp.persist(&self.path) {
            // Rename may have succeeded even when its result was lost.
            if self.read().ok().as_ref() != Some(&(new_revision, next.clone())) {
                return Err(error.error);
            }
        }
        if let Err(error) = File::open(self.parent()).and_then(|dir| dir.sync_all()) {
            // A readback proves visibility, not durability after a power failure.
            let _readback = self.read();
            return Err(error);
        }
        Ok(true)
    }
}

#[cfg(test)]
#[path = "deferred_storage_tests.rs"]
mod tests;
