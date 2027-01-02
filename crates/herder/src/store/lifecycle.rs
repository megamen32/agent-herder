use super::*;

impl Writer {
    pub(super) fn configure(connection: Connection, version: i32) -> Result<Connection> {
        connection.pragma_update(None, "foreign_keys", true)?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        connection.create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            move |_| Ok(version),
        )?;
        Ok(connection)
    }

    /// Create a new file only. Never overwrite or bootstrap an existing database.
    pub fn create_file(path: &Path) -> std::result::Result<Self, Box<dyn std::error::Error>> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        drop(options.open(path)?);
        let connection = Self::configure(
            Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?,
            WRITER_VERSION,
        )?;
        connection.execute_batch(&format!("BEGIN EXCLUSIVE;\n{SCHEMA}\nCOMMIT;"))?;
        Ok(Self { connection: connection.into() })
    }

    /// Open an existing supported database without creating or migrating it.
    #[track_caller]
    pub fn open_file(path: &Path) -> Result<Self> {
        authority::store(path).writer(authority::Wait::bounded(std::time::Duration::from_secs(5)))?.open(path)
    }

    /// A native outcome already exists; queue the receipt without retrying delivery.
    #[track_caller]
    pub(crate) fn for_settlement(path: &Path) -> Result<Self> {
        authority::store(path).writer(authority::Wait::Forever)?.open(path)
    }

    /// Open an existing supported database for reading only. A read snapshot
    /// never needs the exclusive write gate, so it stays available while one
    /// adapter is inside a native handoff.
    #[track_caller]
    pub fn open_read_only(path: &Path) -> Result<Self> {
        let started = std::time::Instant::now();
        let end = started + std::time::Duration::from_secs(5);
        let end = match crate::application::session_search_budget::current() {
            Some(budget) => end.min(started + budget.remaining().unwrap_or_default()),
            None => end,
        };
        authority::store(path).reader(path, authority::Wait::Until(end))
    }

    pub(crate) fn holder_site(&self) -> Option<&'static std::panic::Location<'static>> {
        self.connection.site()
    }

    pub(crate) fn into_lease(self) -> authority::Lease {
        self.connection
    }

    pub(crate) fn connection_mut(&mut self) -> &mut Connection {
        &mut self.connection
    }
    pub(crate) fn connection(&self) -> &Connection {
        &self.connection
    }

    /// Create a fresh database; this constructor never opens persistent state.
    pub fn temporary() -> Result<Self> {
        let connection = Self::configure(Connection::open_in_memory()?, WRITER_VERSION)?;
        connection.execute_batch(&format!("BEGIN EXCLUSIVE;\n{SCHEMA}\nCOMMIT;"))?;
        Ok(Self { connection: connection.into() })
    }

    /// Provision only an empty, isolated v3 store while holding its protected
    /// gate. This is not a legacy cutover or permission to adopt imported rows.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn initialize_fresh_stop_authority(
        &mut self,
        gate: &crate::application::target_gate::PinnedTargetGateGuard,
        generation: &str,
        now: &str,
    ) -> Result<bool> {
        use std::os::unix::fs::MetadataExt;
        if generation.is_empty()
            || generation.len() > 4096
            || generation.chars().any(char::is_control)
            || now.is_empty()
        {
            return Ok(false);
        }
        let database: String = self.connection.query_row(
            "SELECT file FROM pragma_database_list WHERE name='main'",
            [],
            |r| r.get(0),
        )?;
        let path = std::path::Path::new(&database);
        let meta = std::fs::symlink_metadata(path).map_err(|_| rusqlite::Error::InvalidQuery)?;
        if !path.is_absolute()
            || path.parent() != Some(gate.directory())
            || path.canonicalize().ok().as_deref() != Some(path)
            || !meta.is_file()
            || meta.nlink() != 1
            || meta.uid() != gate.owner().map_err(|_| rusqlite::Error::InvalidQuery)?
            || meta.mode() & 0o077 != 0
        {
            return Ok(false);
        }
        let (dev, ino) = gate.identity().map_err(|_| rusqlite::Error::InvalidQuery)?;
        let dev = i64::try_from(dev).map_err(|_| rusqlite::Error::InvalidQuery)?;
        let ino = i64::try_from(ino).map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let valid: bool = tx.query_row("SELECT (SELECT user_version FROM pragma_user_version) IN (3,4,5) AND herder_writer_version()=(SELECT user_version FROM pragma_user_version) AND NOT EXISTS(SELECT 1 FROM tasks) AND NOT EXISTS(SELECT 1 FROM intents) AND NOT EXISTS(SELECT 1 FROM session_bindings) AND NOT EXISTS(SELECT 1 FROM lineage) AND NOT EXISTS(SELECT 1 FROM holds) AND NOT EXISTS(SELECT 1 FROM humanstop_authority) AND NOT EXISTS(SELECT 1 FROM humanstop_holds)", [], |r| r.get(0))?;
        if !valid {
            return Ok(false);
        }
        tx.execute("INSERT INTO humanstop_authority(singleton,generation,gate_device,gate_inode,database_device,database_inode,created_at) VALUES (1,?1,?2,?3,?4,?5,?6)", params![generation,dev,ino,i64::try_from(meta.dev()).map_err(|_| rusqlite::Error::InvalidQuery)?,i64::try_from(meta.ino()).map_err(|_| rusqlite::Error::InvalidQuery)?,now])?;
        tx.commit()?;
        Ok(true)
    }

    pub fn insert_task(
        &self,
        task_id: &str,
        principal: &str,
        status: &str,
        now: &str,
    ) -> Result<()> {
        self.connection.execute(
            "INSERT INTO tasks(task_id, principal, status, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?4)",
            params![task_id, principal, status, now],
        )?;
        Ok(())
    }
}
