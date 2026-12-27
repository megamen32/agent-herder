//! Opt-in supervisor boundary. One profile reservation covers all native sessions,
//! including operations whose native id isn't known yet. Never expire a writer.
use super::lease_queue;
use crate::adapters::external_registry::Backend;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

pub mod claim;
mod http;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Phase {
    Draining,
    Stopping,
    Stopped,
    Starting,
    Reading,
    Active,
    PanelActive,
    Failed,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Journal {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    http_start: Option<(u64, String)>,
    resource: String,
    pub generation: u64,
    revision: u64,
    pub owner: Backend,
    pub phase: Phase,
    pub cursor: u64,
    #[serde(default)]
    pub delivered: BTreeMap<String, std::collections::BTreeSet<String>>,
    pub aliases: BTreeMap<String, String>,
    pub sessions: BTreeMap<String, String>,
    pub receipts: BTreeMap<String, String>,
    pub pending: Option<String>,
}

pub fn session_owner(j: &Journal, session: &str, generation: u64) -> Option<Backend> {
    (j.phase == Phase::Active
        && j.generation == generation
        && j.pending.is_none()
        && j.aliases.contains_key(session))
    .then_some(j.owner)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Step {
    /// Trusted in-process binding, not a standalone single-session AHAP reader.
    PanelBound,
    /// The HTTP runtime, background tasks and native handles have exited.
    PanelExited,
    /// The Rust writer that held the exclusive writer lock is gone. Only the owner
    /// that just acquired that lock may report it, so it is proof of exit, not a guess.
    WriterExited,
    /// The Rust runner answered its startup handshake and advertises the writer contract.
    /// Opens the journal for sends; only the Starting Rust writer may report it.
    WriterReady,
    Delivered {
        native: String,
        message: String,
    },
    FreshReader,
    ReaderExited,
    RejectedReaderExited,
    ExactRead {
        native: String,
    },
    /// Native history has definitively excluded delivery, not merely timed out.
    ConfirmedAbsent {
        input: String,
    },
    Drain,
    Drained {
        turn_idle: bool,
        permissions_clear: bool,
        queue_empty: bool,
        cursor: u64,
    },
    Stopped {
        unsubscribed: bool,
        exited: bool,
        children_gone: bool,
        tab_released: bool,
    },
    Checked {
        capabilities: bool,
        exact_read: bool,
        subscriptions: usize,
    },
    Failed,
    Bind {
        native: String,
        aliases: Vec<String>,
    },
    /// Only after observing the exact inputId in native history or a definite result.
    Reconciled {
        input: String,
        receipt: String,
    },
    /// Closes the pending key of a create whose outcome stayed unknown. The key stays recorded,
    /// so it is never repeated, and stops blocking the lease. Only `create:` keys take it.
    Closed {
        input: String,
        receipt: String,
    },
}

/// Receipt of a create whose outcome stayed unknown.
pub const CREATE_UNKNOWN: &str = "create-unknown";

/// Closes the pending create of a writer that is gone: its outcome stays unknown and it is never
/// repeated. A pending send is left alone, because native history can still prove its admission.
/// `generation` is the caller's own: a runner of an older generation settles nothing.
pub fn abandoned_create(j: &Journal, generation: u64) -> Option<Step> {
    let input = j
        .pending
        .as_ref()
        .filter(|input| j.generation == generation && input.starts_with("create:"))?;
    Some(Step::Closed { input: input.clone(), receipt: CREATE_UNKNOWN.into() })
}

enum Action {
    Lifecycle,
    History,
    Observe(Step),
    Start(Backend),
    Send(String, String),
    Event,
}

fn decide(current: &Journal, expected: &Journal, action: Action) -> io::Result<Journal> {
    use Action::*;
    use Step::*;
    let denied = || io::Error::other("stale or closed adapter lease");
    if current != expected {
        return Err(denied());
    }
    let mut next = current.clone();
    next.revision = current.revision.checked_add(1).ok_or_else(denied)?;
    if let Some(id) = &current.pending {
        if matches!(action, History) {
            return Ok(current.clone());
        }
        if let Observe(ConfirmedAbsent { input }) = &action
            && input == id
        {
            next.sessions.remove(id);
            next.pending = None;
            return Ok(next);
        }
        if let Observe(Closed { input, receipt }) = &action
            && id == input
            && input.starts_with("create:")
            && !receipt.trim().is_empty()
        {
            next.receipts.insert(input.clone(), receipt.clone());
            next.pending = None;
            return Ok(next);
        }

        if let Observe(Reconciled { input, receipt }) = action
            && id == &input
            && !receipt.trim().is_empty()
        {
            next.receipts.insert(input, receipt);
            next.pending = None;
            return Ok(next);
        }
        return Err(denied());
    }
    match (current.phase, action) {
        (Phase::Starting, Observe(PanelBound)) if current.owner == Backend::Rust => {
            next.http_start = None;
            next.phase = Phase::PanelActive;
        }
        (Phase::Starting | Phase::PanelActive, Observe(PanelExited)) if current.owner == Backend::Rust => {
            next.http_start = None;
            next.phase = Phase::Stopped;
        }
        (Phase::Active, Observe(Delivered { native, message }))
            if current.aliases.get(&native) == Some(&native) && !message.trim().is_empty() =>
        {
            if !next.delivered.entry(native).or_default().insert(message) {
                return Err(denied());
            }
            next.cursor = current.cursor.checked_add(1).ok_or_else(denied)?;
        }
        (Phase::Starting | Phase::Active | Phase::Failed, Observe(WriterExited)) if current.owner == Backend::Rust => {
            next.phase = Phase::Stopped;
        }
        (Phase::Starting, Observe(WriterReady)) if current.owner == Backend::Rust => {
            next.phase = Phase::Active;
        }
        (Phase::Draining, Observe(FreshReader)) if current.generation == 0 && current.revision == 0 => {
            next.phase = Phase::Stopped;
        }
        (Phase::Reading, Observe(ReaderExited)) => next.phase = Phase::Stopped,
        (Phase::Starting, Observe(RejectedReaderExited)) => next.phase = Phase::Stopped,
        (
            Phase::Active
            | Phase::PanelActive
            | Phase::Reading
            | Phase::Starting
            | Phase::Stopping
            | Phase::Draining
            | Phase::Failed,
            Lifecycle,
        ) => return Ok(current.clone()),
        (Phase::Starting, Observe(ExactRead { native }))
            if !native.trim().is_empty() && current.aliases.get(&native).is_none_or(|id| id == &native) =>
        {
            next.aliases.insert(native.clone(), native);
            next.phase = Phase::Reading;
        }
        (Phase::Active | Phase::Reading | Phase::Failed | Phase::Starting, Observe(Drain)) => {
            next.phase = Phase::Draining
        }
        (
            Phase::Draining,
            Observe(Drained {
                turn_idle: true,
                permissions_clear: true,
                queue_empty: true,
                cursor,
            }),
        ) if cursor >= current.cursor => {
            next.cursor = cursor;
            next.phase = Phase::Stopping;
        }
        (
            Phase::Stopping,
            Observe(Stopped {
                unsubscribed: true,
                exited: true,
                children_gone: true,
                tab_released: true,
            }),
        ) => next.phase = Phase::Stopped,
        (Phase::Stopped, Start(owner)) => {
            next.http_start = None;
            next.generation = current.generation.checked_add(1).ok_or_else(denied)?;
            next.owner = owner;
            next.phase = Phase::Starting;
        }
        (
            Phase::Starting,
            Observe(Checked {
                capabilities: true,
                exact_read: true,
                subscriptions: 1,
            }),
        ) => next.phase = Phase::Active,
        (Phase::Starting, Observe(Checked { .. } | Failed)) | (Phase::Active, Observe(Failed)) => {
            next.phase = Phase::Failed
        }
        (Phase::Active, Observe(Bind { native, mut aliases })) if !native.trim().is_empty() => {
            aliases.push(native.clone());
            for alias in aliases {
                if alias.trim().is_empty() || next.aliases.get(&alias).is_some_and(|old| old != &native) {
                    return Err(denied());
                }
                next.aliases.insert(alias, native.clone());
            }
        }
        (Phase::Active, Send(session, input))
            if !session.trim().is_empty()
                && !input.trim().is_empty()
                && !current.sessions.contains_key(&input) =>
        {
            next.sessions.insert(
                input.clone(),
                current.aliases.get(&session).cloned().unwrap_or(session),
            );
            next.pending = Some(input);
        }
        (Phase::Active, Event) => (),
        _ => return Err(denied()),
    }
    Ok(next)
}

pub struct Store {
    dir: PathBuf,
    resource: String,
}

impl Store {
    /// Opaque adapter hash, without the private directory or profile names.
    pub fn journal_name(&self) -> &str {
        &self.resource
    }

    /// Use a pre-provisioned, durable lease directory and canonical native account.
    pub fn new(dir: &Path, host: &str, profile: &str) -> io::Result<Self> {
        let dir = dir.canonicalize()?;
        Ok(Self {
            dir,
            resource: key(host, profile)?,
        })
    }

    fn locked<T>(&self, f: impl FnOnce(Journal) -> io::Result<T>) -> io::Result<T> {
        let lock = lease_queue::open_lock(&self.dir, &self.resource)?;
        crate::application::lock_blip::try_lock(&lock).map_err(|error| match error {
            std::fs::TryLockError::WouldBlock => io::ErrorKind::WouldBlock.into(),
            std::fs::TryLockError::Error(other) => other,
        })?;
        let path = self.dir.join(&self.resource);
        let journal: Journal = match fs::File::open(path) {
            Ok(file) => serde_json::from_reader(file)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Journal {
                http_start: None,
                resource: self.resource.clone(),
                generation: 0,
                revision: 0,
                owner: Backend::Ts,
                phase: Phase::Draining,
                cursor: 0,
                delivered: BTreeMap::new(),
                pending: None,
                aliases: BTreeMap::new(),
                sessions: BTreeMap::new(),
                receipts: BTreeMap::new(),
            },
            Err(e) => return Err(e),
        };
        if journal.resource != self.resource {
            return Err(io::Error::other("wrong adapter journal"));
        }
        f(journal)
    }

    fn save(&self, journal: &Journal) -> io::Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
        crate::json_file::to_writer(&mut file, journal)?;
        file.as_file().sync_all()?;
        file.persist(self.dir.join(&self.resource))?;
        fs::File::open(&self.dir)?.sync_all().map_err(|e| {
            io::Error::other(format!(
                "journal published; durability unknown, reload and reconcile: {e}"
            ))
        })
    }

    pub fn load(&self) -> io::Result<Journal> {
        self.locked(Ok)
    }

    /// Publish under the journal lock only after saving PanelActive. An error must mean no publication.
    pub fn bind_panel(&self, expected: &Journal, publish: impl FnOnce() -> io::Result<()>) -> io::Result<Journal> {
        self.bind_panel_with(expected, |next| self.save(next), publish)
    }

    fn bind_panel_with(
        &self,
        expected: &Journal,
        save: impl FnOnce(&Journal) -> io::Result<()>,
        publish: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<Journal> {
        self.locked(|old| {
            let next = decide(&old, expected, Action::Observe(Step::PanelBound))?;
            if let Err(error) = save(&next) {
                // A directory sync failure can leave the rename visible under this lock.
                let current: Journal = serde_json::from_reader(fs::File::open(self.dir.join(&self.resource))?)?;
                if current == next {
                    self.save(&old)?;
                }
                return Err(error);
            }
            // The admission callback returns an error only before publishing any owner.
            if let Err(error) = publish() {
                self.save(&old)?;
                return Err(error);
            }
            Ok(next)
        })
    }

    /// Observe native state inside the fence. Pending sends block lifecycle effects.
    pub fn lifecycle(
        &self,
        expected: &Journal,
        observe: impl FnOnce() -> io::Result<Step>,
    ) -> io::Result<Journal> {
        self.observe(expected, Action::Lifecycle, observe)
    }

    pub fn reconcile(
        &self,
        expected: &Journal,
        history: impl FnOnce() -> io::Result<Step>,
    ) -> io::Result<Journal> {
        self.observe(expected, Action::History, history)
    }

    fn observe(
        &self,
        expected: &Journal,
        action: Action,
        observe: impl FnOnce() -> io::Result<Step>,
    ) -> io::Result<Journal> {
        self.locked(|old| {
            decide(&old, expected, action)?;
            let next = decide(&old, expected, Action::Observe(observe()?))?;
            self.save(&next)?;
            Ok(next)
        })
    }

    /// Path of the exclusive writer lock. It is separate from the short journal fence:
    /// the owner hands this descriptor to the runner, which keeps it for its whole life.
    pub fn writer_lock(&self) -> io::Result<fs::File> {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(self.dir.join(format!("{}.writer.lock", self.resource)))
    }

    /// Persist the claim before spawning. Even an ambiguous spawn leaves Starting closed.
    pub fn start(
        &self,
        expected: &Journal,
        owner: Backend,
        spawn: impl FnOnce(&Journal) -> io::Result<()>,
    ) -> io::Result<Journal> {
        self.locked(|old| {
            let next = decide(&old, expected, Action::Start(owner))?;
            self.save(&next)?;
            spawn(&next)?;
            Ok(next)
        })
    }

    pub fn send(
        &self,
        expected: &Journal,
        session: &str,
        input: &str,
        effect: impl FnOnce() -> io::Result<String>,
    ) -> io::Result<Journal> {
        self.locked(|old| {
            let pending = decide(&old, expected, Action::Send(session.into(), input.into()))?;
            self.save(&pending)?;
            let receipt = effect()?;
            let settled = decide(
                &pending,
                &pending,
                Action::Observe(Step::Reconciled {
                    input: input.into(),
                    receipt,
                }),
            )?;
            self.save(&settled)?;
            Ok(settled)
        })
    }

    pub fn event(&self, expected: &Journal, deliver: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        self.locked(|old| {
            decide(&old, expected, Action::Event)?;
            deliver()
        })
    }
}

fn key(host: &str, profile: &str) -> io::Result<String> {
    if host.trim().is_empty() || profile.trim().is_empty() {
        return Err(io::Error::other("missing native profile"));
    }
    let digest = Sha256::digest(serde_json::to_vec(&(host, profile))?);
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!("adapter-{hex}"))
}
