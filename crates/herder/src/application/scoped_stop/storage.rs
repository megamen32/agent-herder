use super::*;
use crate::store::authority::{self, AuthorityStore, Wait};

impl ScopedAuthority {
    #[track_caller]
    pub(super) fn lock(&self) -> Result<(PinnedTargetGateGuard, Writer), GateError> {
        self.lock_inner(false, |_| GateError::Unavailable)
    }
    #[track_caller]
    pub(super) fn lock_wait(&self) -> Result<(PinnedTargetGateGuard, Writer), GateError> {
        self.lock_inner(true, |_| GateError::Unavailable)
    }
    /// Wait a bounded time for the exclusive gate instead of failing at once.
    /// Concurrent operations on the same instance queue behind each other
    /// rather than reporting a false unknown outcome.
    #[track_caller]
    pub fn lock_bounded(
        &self,
        wait: std::time::Duration,
    ) -> Result<(PinnedTargetGateGuard, Writer), GateError> {
        self.lock_bounded_with(wait, |_| GateError::Unavailable)
    }

    pub(super) fn lock_bounded_with(
        &self,
        wait: std::time::Duration,
        store_error: fn(rusqlite::Error) -> GateError,
    ) -> Result<(PinnedTargetGateGuard, Writer), GateError> {
        if wait.is_zero() {
            return self.lock();
        }
        let deadline = std::time::Instant::now() + wait;
        loop {
            match self.lock_queued(Wait::Until(deadline), store_error) {
                Err(GateError::Busy) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                other => return other,
            }
        }
    }
    /// A read snapshot of the pinned authoritative store. It never takes the
    /// exclusive write gate, so one adapter inside a native handoff cannot make
    /// an unrelated session unreadable. The pinned gate and database identity
    /// are still verified exactly as for a write.
    #[track_caller]
    pub fn read_snapshot(&self) -> Result<Writer, GateError> {
        let gm = std::fs::symlink_metadata(&self.gate).map_err(|_| GateError::Unavailable)?;
        let dm = std::fs::symlink_metadata(&self.db).map_err(|_| GateError::Unavailable)?;
        let db_parent = self.db.parent().and_then(|path| path.canonicalize().ok());
        let gate_parent = self.gate.parent().and_then(|path| path.canonicalize().ok());
        if !dm.is_file()
            || dm.nlink() != 1
            || dm.mode() & 0o077 != 0
            || dm.uid() != gm.uid()
            || db_parent.is_none()
            || db_parent != gate_parent
        {
            return Err(GateError::Unavailable);
        }
        let writer = Writer::open_read_only(&self.db).map_err(|_| GateError::Unavailable)?;
        let row: Option<(String,i64,i64,i64,i64)> = writer.connection().query_row("SELECT generation,gate_device,gate_inode,database_device,database_inode FROM humanstop_authority WHERE singleton=1", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional().map_err(|_| GateError::Unavailable)?;
        let expected = (
            self.generation.clone(),
            i64::try_from(gm.dev()).map_err(|_| GateError::Unavailable)?,
            i64::try_from(gm.ino()).map_err(|_| GateError::Unavailable)?,
            i64::try_from(dm.dev()).map_err(|_| GateError::Unavailable)?,
            i64::try_from(dm.ino()).map_err(|_| GateError::Unavailable)?,
        );
        if row != Some(expected) {
            return Err(GateError::Unavailable);
        }
        Ok(writer)
    }
    #[track_caller]
    pub(super) fn lock_inner<E: From<GateError>>(
        &self,
        wait: bool,
        store_error: fn(rusqlite::Error) -> E,
    ) -> Result<(PinnedTargetGateGuard, Writer), E> {
        self.lock_queued(if wait { Wait::Forever } else { Wait::Try }, store_error)
    }
    #[track_caller]
    pub(super) fn lock_queued<E: From<GateError>>(
        &self,
        wait: Wait,
        store_error: fn(rusqlite::Error) -> E,
    ) -> Result<(PinnedTargetGateGuard, Writer), E> {
        let slot = authority::store(&self.db)
            .writer(wait)
            .map_err(|_| GateError::Busy)?;
        let gm = std::fs::symlink_metadata(&self.gate).map_err(|_| GateError::Unavailable)?;
        let acquire = if matches!(wait, Wait::Forever) {
            acquire_pinned_wait
        } else {
            acquire_pinned
        };
        let guard = acquire(&self.gate, gm.dev(), gm.ino()).map_err(|e| {
            if e.kind() == std::io::ErrorKind::WouldBlock {
                GateError::Busy
            } else {
                GateError::Unavailable
            }
        })?;
        let dm = std::fs::symlink_metadata(&self.db).map_err(|_| GateError::Unavailable)?;
        let db_parent = self.db.parent().and_then(|path| path.canonicalize().ok());
        let gate_parent = self.gate.parent().and_then(|path| path.canonicalize().ok());
        if !dm.is_file()
            || dm.nlink() != 1
            || dm.mode() & 0o077 != 0
            || dm.uid() != gm.uid()
            || db_parent.is_none()
            || db_parent != gate_parent
        {
            return Err(GateError::Unavailable.into());
        }
        let writer = slot.open(&self.db).map_err(store_error)?;
        let row: Option<(String,i64,i64,i64,i64)> = writer.connection().query_row("SELECT generation,gate_device,gate_inode,database_device,database_inode FROM humanstop_authority WHERE singleton=1", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional().map_err(store_error)?;
        let expected = (
            self.generation.clone(),
            i64::try_from(gm.dev()).map_err(|_| GateError::Unavailable)?,
            i64::try_from(gm.ino()).map_err(|_| GateError::Unavailable)?,
            i64::try_from(dm.dev()).map_err(|_| GateError::Unavailable)?,
            i64::try_from(dm.ino()).map_err(|_| GateError::Unavailable)?,
        );
        if row != Some(expected) {
            return Err(GateError::Unavailable.into());
        }
        Ok((guard, writer))
    }
}
