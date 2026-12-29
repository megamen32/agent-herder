//! Connection ownership for registered owner databases. Provisioning and migration
//! tools which have not started an owner continue to use independent connections.
use super::Writer;
#[path = "authority_usage.rs"]
mod usage;
#[path = "authority_wal.rs"]
mod wal;
use rusqlite::{Connection, Error, OpenFlags, Result};
use std::{
    collections::{HashMap, VecDeque},
    ops::{Deref, DerefMut},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, LazyLock, Mutex},
    time::{Duration, Instant},
};

const READERS: usize = 16;
const SLOW: Duration = Duration::from_millis(250);
const BUSY: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
pub(crate) enum Wait {
    Try,
    Until(Instant),
    Forever,
}
impl Wait {
    pub(crate) fn bounded(duration: Duration) -> Self {
        Self::Until(Instant::now() + duration)
    }
}

/// Admission precedes the cross-process gate. No queued request holds a DB lock.
pub(crate) trait AuthorityStore {
    type Read;
    type Write;
    type Error;
    fn reader(&self, path: &Path, wait: Wait) -> std::result::Result<Self::Read, Self::Error>;
    fn writer(&self, wait: Wait) -> std::result::Result<Self::Write, Self::Error>;
    #[cfg(test)]
    fn stats(&self) -> Option<Stats>;
}

#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct Stats {
    pub reader_opens: u64,
    pub writer_opens: u64,
    pub reuses: u64,
    pub waits: u64,
    pub timeouts: u64,
    pub writer_try_busy: u64,
}

#[derive(Default)]
struct Lane {
    active: usize,
    idle: Vec<Connection>,
    queue: VecDeque<u64>,
    next: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Role {
    Reader,
    Writer,
}
impl Role {
    fn limit(self) -> usize {
        match self {
            Self::Reader => READERS,
            Self::Writer => 1,
        }
    }
}

#[derive(Default)]
struct State {
    readers: Lane,
    writer: Lane,
    stats: Stats,
    writer_try_busy_by_site: HashMap<Site, u64>,
    openings_by_site: HashMap<Site, (u64, u64)>,
}
impl State {
    fn lane(&mut self, role: Role) -> &mut Lane {
        match role {
            Role::Reader => &mut self.readers,
            Role::Writer => &mut self.writer,
        }
    }
}

type Identity = (u64, u64);
type Site = &'static std::panic::Location<'static>;
#[cfg(unix)]
fn identity(path: &Path) -> Option<Identity> {
    use std::os::unix::fs::MetadataExt;
    let m = path.symlink_metadata().ok()?;
    (m.is_file() && m.nlink() == 1).then_some((m.dev(), m.ino()))
}
#[cfg(not(unix))]
fn identity(_: &Path) -> Option<Identity> {
    None
}

#[derive(Clone, PartialEq, Eq)]
enum PoolFile {
    Unix(Identity),
    #[cfg(windows)]
    Windows(super::authority_identity::AuthorityBinding),
}
impl PoolFile {
    /// Generic path-based open remains the deployed Unix admission. Native
    /// Windows reservations require the real checked VFS connection below.
    fn matches_legacy_path(&self, path: &Path) -> bool {
        match self {
            Self::Unix(file) => identity(path) == Some(*file),
            #[cfg(windows)]
            Self::Windows(_) => false,
        }
    }
}

struct Pool {
    file: PoolFile,
    state: Mutex<State>,
    ready: Condvar,
}
static POOLS: LazyLock<Mutex<HashMap<PathBuf, Arc<Pool>>>> = LazyLock::new(Default::default);

pub(crate) fn register(path: &Path, file: Identity) -> Result<()> {
    if identity(path) != Some(file) {
        return Err(Error::InvalidPath(path.into()));
    }
    let file = PoolFile::Unix(file);
    let mut pools = POOLS.lock().unwrap_or_else(|e| e.into_inner());
    if pools.get(path).is_none_or(|p| p.file != file) {
        pools.insert(
            path.into(),
            Arc::new(Pool {
                file,
                state: Default::default(),
                ready: Condvar::new(),
            }),
        );
    }
    Ok(())
}

/// Registration into the ordinary authority pool, using a token constructed
/// by a real native readback. This is only a reservation key, not a write or
/// owner grant. Multiple names for the same verified database must use the
/// *same* writer lane. A changed gate/generation is never silently adopted.
#[cfg(windows)]
pub(super) fn register_native_windows(
    binding: &super::authority_identity_windows::NativeStoreBinding,
) -> Result<()> {
    let path = binding.path();
    let expected = binding.authority_binding();
    let matching = PoolFile::Windows(expected.clone());
    if !matches!(expected.database, super::authority_identity::FileIdentity::Windows { .. })
        || !matches!(expected.gate, super::authority_identity::FileIdentity::Windows { .. }) {
        return Err(Error::InvalidPath(path.into()));
    }
    let mut pools = POOLS.lock().unwrap_or_else(|e| e.into_inner());
    if pools.get(path).is_some_and(|pool| pool.file != matching) {
        return Err(Error::InvalidPath(path.into()));
    }
    let mut existing = None;
    for pool in pools.values() {
        if let PoolFile::Windows(old) = &pool.file
            && old.database == expected.database {
            if old != expected { return Err(Error::InvalidPath(path.into())); }
            existing = Some(pool.clone());
        }
    }
    pools.entry(path.to_path_buf()).or_insert_with(|| existing.unwrap_or_else(|| Arc::new(Pool {
        file: matching,
        state: Default::default(),
        ready: Condvar::new(),
    })));
    Ok(())
}

struct Sqlite(Option<Arc<Pool>>);
pub(crate) fn store(
    path: &Path,
) -> impl AuthorityStore<Read = Writer, Write = Reservation, Error = Error> + use<> {
    Sqlite(
        POOLS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(path)
            .cloned(),
    )
}

fn busy() -> Error {
    Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY), None)
}

fn site_name(site: Site) -> String {
    format!("{}:{}", site.file().rsplit('/').next().unwrap_or(""), site.line())
}

fn refusal_sites(by_site: &mut HashMap<Site, u64>) -> String {
    let mut rows: Vec<_> = by_site.iter().collect();
    rows.sort_by(|a, b| b.1.cmp(a.1).then(a.0.file().cmp(b.0.file())).then(a.0.line().cmp(&b.0.line())));
    let line = rows.into_iter().take(3).map(|(site, count)| format!("{}={count}", site_name(site))).collect::<Vec<_>>().join(" ");
    by_site.clear();
    line
}

fn opening_sites(by_site: &mut HashMap<Site, (u64, u64)>) -> String {
    let mut rows: Vec<_> = by_site.iter().collect();
    rows.sort_by(|a, b| (b.1.0 + b.1.1).cmp(&(a.1.0 + a.1.1)).then(a.0.file().cmp(b.0.file())).then(a.0.line().cmp(&b.0.line())));
    let line = rows.into_iter().take(5).map(|(site, (readers, writers))| format!("{}={}/{}/{}", site_name(site), readers + writers, readers, writers)).collect::<Vec<_>>().join(" ");
    by_site.clear();
    line
}

fn pool_line(s: Stats, opening_sites: &str, refusal_sites: &str) -> String {
    let openings = (!opening_sites.is_empty()).then(|| format!(" open_sites={opening_sites}")).unwrap_or_default();
    let refusals = (!refusal_sites.is_empty()).then(|| format!(" writer_try_busy_sites={refusal_sites}")).unwrap_or_default();
    format!("authority operation=pool reader_opens={} writer_opens={} reuses={} waits={} timeouts={} writer_try_busy={}{}{}", s.reader_opens, s.writer_opens, s.reuses, s.waits, s.timeouts, s.writer_try_busy, openings, refusals)
}

#[derive(Debug, PartialEq)]
enum Admission {
    Take,
    Reject,
    Expire,
    Enqueue,
    Park,
}

fn budget(wait: Wait, now: Instant) -> Option<Duration> {
    match wait {
        Wait::Try => Some(Duration::ZERO),
        Wait::Forever => Some(BUSY),
        Wait::Until(end) => end
            .checked_duration_since(now)
            .filter(|d| !d.is_zero())
            .map(|d| d.min(BUSY)),
    }
}

fn admission(
    wait: Wait,
    now: Instant,
    available: bool,
    first: Option<u64>,
    ticket: Option<u64>,
) -> Admission {
    if budget(wait, now).is_none() {
        Admission::Expire
    } else if available && first == ticket {
        Admission::Take
    } else if matches!(wait, Wait::Try) {
        Admission::Reject
    } else if ticket.is_none() {
        Admission::Enqueue
    } else {
        Admission::Park
    }
}

#[test]
fn admission_preserves_the_original_budget_and_queue_order() {
    use Admission::*;
    let now = Instant::now();
    let end = Wait::Until(now);
    for (wait, free, first, own, expected) in [
        (Wait::Try, true, None, None, Take),
        (Wait::Try, false, None, None, Reject),
        (Wait::Try, true, Some(1), None, Reject),
        (Wait::Forever, false, None, None, Enqueue),
        (Wait::Forever, true, Some(1), Some(2), Park),
        (Wait::Forever, true, Some(1), Some(1), Take),
        (end, true, Some(1), Some(1), Expire),
        (end, true, None, None, Expire),
    ] {
        assert_eq!(admission(wait, now, free, first, own), expected);
    }
    let remaining = Duration::from_millis(100);
    assert_eq!(budget(Wait::Until(now + remaining), now), Some(remaining));
}

impl Sqlite {
    #[track_caller]
    fn reserve(&self, role: Role, wait: Wait) -> Result<Reservation> {
        let site = std::panic::Location::caller();
        let start = Instant::now();
        let Some(pool) = &self.0 else {
            return Ok(Reservation {
                wait,
                pool: None,
                role,
                start,
                site,
                #[cfg(windows)]
                native_admitted: false,
            });
        };
        let mut state = pool.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut ticket = None;
        loop {
            let lane = state.lane(role);
            match admission(
                wait,
                Instant::now(),
                lane.active < role.limit(),
                lane.queue.front().copied(),
                ticket,
            ) {
                Admission::Take => {
                    if ticket.is_some() {
                        lane.queue.pop_front();
                    }
                    lane.active += 1;
                    pool.ready.notify_all();
                    break;
                }
                Admission::Reject => {
                    if role == Role::Writer {
                        state.stats.writer_try_busy += 1;
                        *state.writer_try_busy_by_site.entry(site).or_default() += 1;
                        let count = state.stats.writer_try_busy;
                        if count.is_power_of_two() || count.is_multiple_of(1024) {
                            drop(state);
                            report_refusal(count);
                        }
                    }
                    return Err(busy());
                }
                Admission::Expire => {
                    lane.queue.retain(|t| Some(*t) != ticket);
                    state.stats.timeouts += 1;
                    pool.ready.notify_all();
                    slow("queue_timeout", role, start, Some(site));
                    return Err(busy());
                }
                Admission::Enqueue => {
                    lane.next = lane.next.wrapping_add(1);
                    ticket = Some(lane.next);
                    lane.queue.push_back(lane.next);
                    state.stats.waits += 1;
                    #[cfg(test)]
                    pool.ready.notify_all();
                }
                Admission::Park => {}
            }
            state = match wait {
                Wait::Until(deadline) => {
                    pool.ready
                        .wait_timeout(state, deadline.saturating_duration_since(Instant::now()))
                        .unwrap_or_else(|e| e.into_inner())
                        .0
                }
                _ => pool.ready.wait(state).unwrap_or_else(|e| e.into_inner()),
            };
        }
        drop(state);
        slow("queue_wait", role, start, Some(site));
        Ok(Reservation {
            wait,
            pool: Some(pool.clone()),
            role,
            start: Instant::now(),
            site,
            #[cfg(windows)]
            native_admitted: false,
        })
    }
}

impl AuthorityStore for Sqlite {
    type Read = Writer;
    type Write = Reservation;
    type Error = Error;
    #[track_caller]
    fn reader(&self, path: &Path, wait: Wait) -> Result<Writer> {
        self.reserve(Role::Reader, wait)?.open(path)
    }
    #[track_caller]
    fn writer(&self, wait: Wait) -> Result<Reservation> {
        self.reserve(Role::Writer, wait)
    }
    #[cfg(test)]
    fn stats(&self) -> Option<Stats> {
        Some(self.0.as_ref()?.state.lock().ok()?.stats)
    }
}

fn note_opening(stats: &mut Stats, by_site: &mut HashMap<Site, (u64, u64)>, site: Site, read: bool) {
    if read {
        stats.reader_opens += 1;
        by_site.entry(site).or_default().0 += 1;
    } else {
        stats.writer_opens += 1;
        by_site.entry(site).or_default().1 += 1;
    }
}

pub(crate) struct Reservation {
    wait: Wait,
    pool: Option<Arc<Pool>>,
    role: Role,
    start: Instant,
    /// Who took the slot: the line that logs a slow hold names the holder.
    site: &'static std::panic::Location<'static>,
    #[cfg(windows)]
    native_admitted: bool,
}
impl Reservation {
    pub(crate) fn site(&self) -> Option<&'static std::panic::Location<'static>> {
        Some(self.site)
    }
    pub(crate) fn open(self, path: &Path) -> Result<Writer> {
        let remaining = || budget(self.wait, Instant::now()).ok_or_else(busy);
        remaining()?;
        let read = self.role == Role::Reader;
        let cached = if let Some(pool) = &self.pool {
            if !pool.file.matches_legacy_path(path) {
                return Err(Error::InvalidPath(path.into()));
            }
            let mut state = pool.state.lock().unwrap_or_else(|e| e.into_inner());
            let db = state.lane(self.role).idle.pop();
            if db.is_some() {
                state.stats.reuses += 1;
            } else {
                let state = &mut *state;
                note_opening(&mut state.stats, &mut state.openings_by_site, self.site, read);
            }
            let s = state.stats;
            let report = (s.reader_opens + s.writer_opens + s.reuses).is_multiple_of(1024);
            let mut opening_counts = if report { std::mem::take(&mut state.openings_by_site) } else { HashMap::new() };
            let mut refusal_counts = if report { std::mem::take(&mut state.writer_try_busy_by_site) } else { HashMap::new() };
            drop(state);
            if report {
                crate::application::log_queue::line(pool_line(s, &opening_sites(&mut opening_counts), &refusal_sites(&mut refusal_counts)));
            }
            db
        } else {
            None
        };
        let db = match cached {
            Some(db) => db,
            None => {
                let db = Connection::open_with_flags(
                    path,
                    if read {
                        OpenFlags::SQLITE_OPEN_READ_ONLY
                    } else {
                        OpenFlags::SQLITE_OPEN_READ_WRITE
                    },
                )?;
                if self.pool.is_some() && !read {
                    observe_transactions(&db);
                    wal::defer(&db);
                }
                db
            }
        };
        db.busy_timeout(remaining()?)?;
        let version: i32 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if !matches!(version, 1..=5) {
            return Err(Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_SCHEMA),
                Some(format!("unsupported store schema version {version}")),
            ));
        }
        if !read && version >= 2 {
            db.busy_timeout(remaining()?)?;
            Writer::validate_schema_once(&db, version)?;
        }
        remaining()?;
        let db = Writer::configure(db, version)?;
        db.busy_timeout(remaining()?)?;
        if self
            .pool
            .as_ref()
            .is_some_and(|p| !p.file.matches_legacy_path(path))
        {
            return Err(Error::InvalidPath(path.into()));
        }
        Ok(Writer {
            connection: Lease {
                db: Some(db),
                permit: Some(self),
            },
        })
    }

    /// One verified native writer consumes this ticket's admission once.
    /// The caller borrows the ticket until after the Writer, native handles
    /// and gate have been dropped, so no later queued writer can enter early.
    /// Windows connections are deliberately never returned to an idle cache.
    #[cfg(windows)]
    pub(super) fn admit_native_v6(
        &mut self,
        verified: super::authority_identity_windows::NativeVerifiedConnection,
    ) -> Result<Writer> {
        let remaining = budget(self.wait, Instant::now()).ok_or_else(busy)?;
        let (connection, expected) = verified.into_parts();
        let pool = self.pool.as_ref().ok_or(Error::InvalidQuery)?;
        if self.native_admitted || self.role != Role::Writer
            || pool.file != PoolFile::Windows(expected) {
            return Err(Error::InvalidQuery);
        }
        connection.busy_timeout(remaining)?;
        let connection = Writer::configure(connection, 6)?;
        connection.busy_timeout(budget(self.wait, Instant::now()).ok_or_else(busy)?)?;
        self.native_admitted = true;
        {
            let mut state = pool.state.lock().unwrap_or_else(|e| e.into_inner());
            let State { stats, openings_by_site, .. } = &mut *state;
            note_opening(stats, openings_by_site, self.site, false);
        }
        // This real Writer has no independent reservation or cache permit.
        // The native scope retains the single ordinary ticket explicitly.
        Ok(Writer { connection: connection.into() })
    }
}

// A stalled log sink must not block a nonblocking writer request.
fn report_refusal(count: u64) {
    use std::{
        io::Write,
        sync::{OnceLock, mpsc},
    };
    static LOG: OnceLock<mpsc::SyncSender<u64>> = OnceLock::new();
    let sender = LOG.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel(1);
        let _ = std::thread::Builder::new()
            .name("writer-log".into())
            .spawn(move || {
                for n in rx {
                    let _ = writeln!(
                        std::io::stderr(),
                        "authority operation=writer_refused writer_try_busy={n}"
                    );
                }
            });
        tx
    });
    let _ = sender.try_send(count);
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if let Some(pool) = &self.pool {
            slow("checkout", self.role, self.start, Some(self.site));
            if self.role == Role::Writer {
                usage::note(self.site, self.start.elapsed());
            }
            pool.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .lane(self.role)
                .active -= 1;
            pool.ready.notify_all();
        }
    }
}

pub(crate) struct Lease {
    db: Option<Connection>,
    permit: Option<Reservation>,
}
impl From<Connection> for Lease {
    fn from(db: Connection) -> Self {
        Self {
            db: Some(db),
            permit: None,
        }
    }
}
impl Lease {
    /// The call site that took the slot this lease runs under, if it runs under one.
    pub(crate) fn site(&self) -> Option<&'static std::panic::Location<'static>> {
        self.permit.as_ref().and_then(Reservation::site)
    }
}
impl Deref for Lease {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        self.db.as_ref().expect("live lease")
    }
}
impl DerefMut for Lease {
    fn deref_mut(&mut self) -> &mut Connection {
        self.db.as_mut().expect("live lease")
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        let Some(permit) = &self.permit else { return };
        let Some(pool) = &permit.pool else { return };
        let Some(db) = self.db.take() else { return };
        if !db.is_autocommit() && db.execute_batch("ROLLBACK").is_err() {
            return;
        }
        if std::thread::panicking() || !db.is_autocommit() || super::durability::wait_again(&db).is_err() {
            return;
        }
        pool.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .lane(permit.role)
            .idle
            .push(db);
    }
}

fn slow_line(
    operation: &str,
    role: Role,
    elapsed_ms: u128,
    site: Option<&std::panic::Location<'_>>,
) -> String {
    let base = format!("authority operation={operation} role={role:?} elapsed_ms={elapsed_ms}");
    match site {
        Some(site) => format!("{base} site={}:{}", site.file(), site.line()),
        None => base,
    }
}

fn slow(operation: &str, role: Role, start: Instant, site: Option<&std::panic::Location<'_>>) {
    let elapsed = start.elapsed();
    if elapsed >= SLOW {
        crate::application::log_queue::line(slow_line(operation, role, elapsed.as_millis(), site));
    }
}

// Measure the dirty interval separately from the gate/lease (which may span native IO).
fn observe_transactions(db: &Connection) {
    let start = Arc::new(Mutex::new(None::<Instant>));
    let first = start.clone();
    db.update_hook(Some(
        move |_: rusqlite::hooks::Action, _: &str, _: &str, _: i64| {
            first
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_or_insert_with(Instant::now);
        },
    ))
    .ok();
    let commit = start.clone();
    db.commit_hook(Some(move || {
        if let Some(t) = commit.lock().unwrap_or_else(|e| e.into_inner()).take() {
            slow("transaction_commit", Role::Writer, t, None);
        }
        false
    })).ok();
    db.rollback_hook(Some(move || {
        if let Some(t) = start.lock().unwrap_or_else(|e| e.into_inner()).take() {
            slow("transaction_rollback", Role::Writer, t, None);
        }
    })).ok();
}

#[track_caller]
fn test_site() -> Site { std::panic::Location::caller() }

#[test]
fn site_reports_order_and_reset_for_refusals_and_openings() {
    let (a, b) = (test_site(), test_site());
    let mut refusals = HashMap::from([(a, 1), (b, 3)]);
    let line = refusal_sites(&mut refusals);
    assert!(line.find("=3").unwrap() < line.find("=1").unwrap());
    assert!(refusals.is_empty());
    let mut openings = HashMap::from([(a, (1, 0)), (b, (2, 1))]);
    let line = opening_sites(&mut openings);
    assert!(line.find("=3/2/1").unwrap() < line.find("=1/1/0").unwrap());
    assert!(openings.is_empty());
    assert_eq!(pool_line(Stats::default(), "", ""), "authority operation=pool reader_opens=0 writer_opens=0 reuses=0 waits=0 timeouts=0 writer_try_busy=0");
}

#[test]
fn opening_site_counts_only_real_opens() {
    let site = test_site();
    let mut stats = Stats::default();
    let mut openings = HashMap::new();

    note_opening(&mut stats, &mut openings, site, false);
    stats.reuses += 1;

    assert_eq!(stats.writer_opens, 1);
    assert_eq!(stats.reuses, 1);
    assert_eq!(opening_sites(&mut openings), format!("{}=1/0/1", site_name(site)));
}

#[test]
fn one_writer_queues_in_order_and_timeout_removes_its_ticket() {
    let pool = Arc::new(Pool {
        file: PoolFile::Unix((0, 0)),
        state: Default::default(),
        ready: Condvar::new(),
    });
    let store = Sqlite(Some(pool.clone()));
    let first = store.writer(Wait::Try).unwrap();
    assert!(
        store
            .writer(Wait::bounded(Duration::from_millis(1)))
            .is_err()
    );
    assert!(store.reserve(Role::Reader, Wait::Try).is_ok());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        for id in 1..=2 {
            let tx = tx.clone();
            let store = &store;
            scope.spawn(move || {
                let _permit = store.writer(Wait::bounded(BUSY)).unwrap();
                tx.send(id).unwrap();
            });
            let (s, _) = pool
                .ready
                .wait_timeout_while(pool.state.lock().unwrap(), BUSY, |s| {
                    s.writer.queue.len() < id
                })
                .unwrap();
            assert_eq!(s.writer.queue.len(), id);
        }
        assert!(store.writer(Wait::Try).is_err());
        drop(first);
        assert_eq!(rx.recv_timeout(BUSY).unwrap(), 1);
        assert_eq!(rx.recv_timeout(BUSY).unwrap(), 2);
    });
    assert_eq!(store.stats().unwrap().timeouts, 1);
    assert_eq!(store.stats().unwrap().writer_try_busy, 1);
}

#[test]
fn slow_line_names_the_call_site_that_held_the_writer() {
    let site = std::panic::Location::caller();
    let line = slow_line("checkout", Role::Writer, 1800, Some(site));
    assert!(line.starts_with("authority operation=checkout role=Writer elapsed_ms=1800 site="), "{line}");
    assert!(line.contains(&format!("{}:{}", site.file(), site.line())), "{line}");
    assert_eq!(
        slow_line("queue_wait", Role::Reader, 300, None),
        "authority operation=queue_wait role=Reader elapsed_ms=300"
    );
}

#[test]
fn a_reservation_remembers_who_took_it() {
    let store = Sqlite(None);
    let taken_at = std::panic::Location::caller().line() + 1;
    let reservation = store.writer(Wait::Try).unwrap();
    let site = reservation.site().expect("site is recorded");
    assert!(site.file().ends_with("authority.rs"), "{}", site.file());
    assert_eq!(site.line(), taken_at);
}
