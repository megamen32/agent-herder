//! A disk whose `fsync` is slow, for the files of one test: the default VFS with
//! `xSync` replaced. A saturated disk holds a real one for minutes.
use super::{authority::{self, AuthorityStore, Wait}, test_support::v4_fixture, *};
use rusqlite::ffi;
use std::{
    os::raw::{c_char, c_int},
    path::PathBuf,
    sync::{Condvar, Mutex, MutexGuard, Once, OnceLock, atomic::{AtomicPtr, AtomicU64, Ordering}},
    time::{Duration, Instant},
};

type Sync = unsafe extern "C" fn(*mut ffi::sqlite3_file, c_int) -> c_int;
static ORIGINAL: AtomicPtr<ffi::sqlite3_vfs> = AtomicPtr::new(std::ptr::null_mut());
static SYNC: OnceLock<Sync> = OnceLock::new();
static DELAY_MS: AtomicU64 = AtomicU64::new(0);
/// How many times a database file itself (not its log) reached the disk.
static MOVED: (Mutex<u64>, Condvar) = (Mutex::new(0), Condvar::new());
static DIRECTORY: Mutex<Option<PathBuf>> = Mutex::new(None);

unsafe extern "C" fn sync(file: *mut ffi::sqlite3_file, flags: c_int) -> c_int {
    std::thread::sleep(Duration::from_millis(DELAY_MS.load(Ordering::SeqCst)));
    unsafe { SYNC.get().expect("a file was opened")(file, flags) }
}

unsafe extern "C" fn sync_database(file: *mut ffi::sqlite3_file, flags: c_int) -> c_int {
    let code = unsafe { sync(file, flags) };
    *MOVED.0.lock().unwrap() += 1;
    MOVED.1.notify_all();
    code
}

unsafe extern "C" fn open(
    _: *mut ffi::sqlite3_vfs,
    name: *const c_char,
    file: *mut ffi::sqlite3_file,
    flags: c_int,
    out: *mut c_int,
) -> c_int {
    unsafe {
        let original = ORIGINAL.load(Ordering::SeqCst);
        let code = (*original).xOpen.expect("xOpen")(original, name, file, flags, out);
        let slow = !name.is_null() && {
            let name = std::ffi::CStr::from_ptr(name).to_string_lossy();
            DIRECTORY.lock().unwrap().as_ref().is_some_and(|directory| Path::new(name.as_ref()).starts_with(directory))
        };
        if code == ffi::SQLITE_OK && slow && !(*file).pMethods.is_null() {
            let mut methods = std::ptr::read((*file).pMethods);
            SYNC.get_or_init(|| methods.xSync.expect("xSync"));
            methods.xSync = Some(if flags & ffi::SQLITE_OPEN_MAIN_DB != 0 { sync_database } else { sync });
            (*file).pMethods = Box::leak(Box::new(methods));
        }
        code
    }
}

/// Every file opened under `directory` from now on; one test at a time.
pub(crate) struct SlowDisk(#[allow(dead_code)] MutexGuard<'static, ()>);
impl SlowDisk {
    pub(crate) fn under(directory: &Path) -> Self {
        static ONE: Mutex<()> = Mutex::new(());
        static REGISTER: Once = Once::new();
        let guard = ONE.lock().unwrap_or_else(|e| e.into_inner());
        REGISTER.call_once(|| unsafe {
            let original = ffi::sqlite3_vfs_find(std::ptr::null());
            ORIGINAL.store(original, Ordering::SeqCst);
            let mut vfs = std::ptr::read(original);
            vfs.zName = c"slow-disk".as_ptr();
            vfs.pNext = std::ptr::null_mut();
            vfs.xOpen = Some(open);
            assert_eq!(ffi::sqlite3_vfs_register(Box::leak(Box::new(vfs)), 1), ffi::SQLITE_OK);
        });
        DELAY_MS.store(0, Ordering::SeqCst);
        *DIRECTORY.lock().unwrap() = Some(directory.into());
        Self(guard)
    }
    pub(crate) fn delay(&self, delay: Duration) {
        DELAY_MS.store(delay.as_millis() as u64, Ordering::SeqCst);
    }
}
impl Drop for SlowDisk {
    fn drop(&mut self) {
        DELAY_MS.store(0, Ordering::SeqCst);
        *DIRECTORY.lock().unwrap() = None;
    }
}

pub(crate) fn owner_store(path: &Path) {
    use std::os::unix::fs::MetadataExt;
    let mode: String = Connection::open(path).unwrap().query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0)).unwrap();
    assert_eq!(mode, "wal");
    let file = std::fs::symlink_metadata(path).unwrap();
    authority::register(path, (file.dev(), file.ino())).unwrap();
}

fn held(path: &Path, write: impl FnOnce(&mut Writer)) -> Duration {
    let mut writer = authority::store(path).writer(Wait::bounded(Duration::from_secs(5))).unwrap().open(path).unwrap();
    let start = Instant::now();
    write(&mut writer);
    drop(writer);
    start.elapsed()
}

pub(crate) const SLOW: Duration = Duration::from_secs(1);

/// One writer serves the whole owner: a note of the watchdog must not keep
/// every other write waiting for the disk, and a claim must still reach it.
#[test]
fn a_progress_note_does_not_hold_the_writer_for_a_slow_disk() {
    let (_root, path, _gate) = v4_fixture();
    let disk = SlowDisk::under(path.parent().unwrap());
    owner_store(&path);
    held(&path, |writer| writer.put_progress("stall", "s", "0", "now").unwrap());
    disk.delay(SLOW);
    let note = held(&path, |writer| writer.put_progress("stall", "s", "1", "now").unwrap());
    let claim = held(&path, |writer| drop(writer.put_setting_once("claim", "s", "1", "now").unwrap()));
    disk.delay(Duration::ZERO);
    assert!(note < SLOW, "a note held the writer for {note:?}");
    assert!(claim >= SLOW, "a claim must be on the disk when it returns: {claim:?}");
    let saved = Writer::open_read_only(&path).unwrap().get_setting("stall", "s").unwrap();
    assert_eq!(saved.as_deref(), Some("1"));
}

/// Moving a full log into the database file syncs both: not the writer's work.
#[test]
fn a_full_log_is_moved_into_the_database_without_the_writer() {
    let (_root, path, _gate) = v4_fixture();
    let disk = SlowDisk::under(path.parent().unwrap());
    owner_store(&path);
    held(&path, |writer| writer.put_progress("stall", "s", "0", "now").unwrap());
    let before = *MOVED.0.lock().unwrap();
    disk.delay(SLOW);
    let big = "x".repeat(20 << 20);
    let first = held(&path, |writer| writer.put_progress("stall", "big", &big, "now").unwrap());
    let next = held(&path, |writer| writer.put_progress("stall", "s", "1", "now").unwrap());
    assert!(first < SLOW && next < SLOW, "the writer was held for {first:?}, then {next:?}");
    let moved = MOVED.0.lock().unwrap();
    let (moved, _) = MOVED.1.wait_timeout_while(moved, Duration::from_secs(20), |moved| *moved == before).unwrap();
    assert!(*moved > before, "the log was never moved into the database");
}

/// A WAL hint may settle while the writer is still in fsync. The visible
/// database version must invalidate a snapshot once that commit is published,
/// even though there is no second WAL event.
#[tokio::test]
async fn a_slow_commit_invalidates_the_settled_store_revision_when_it_becomes_visible() {
    use crate::store::change_signal::{Signal, Topic, Wake};

    let (_root, path, _gate) = v4_fixture();
    let disk = SlowDisk::under(path.parent().unwrap());
    owner_store(&path);
    let signal = std::sync::Arc::new(Signal::new(Topic::Callbacks));
    let mut directories = std::collections::HashSet::new();
    let mut watcher = signal.watch().unwrap();
    assert!(signal.watch_paths(
        std::collections::HashSet::from([path.clone()]),
        &mut directories,
        Some(&mut watcher),
    ));
    let initial = signal.revision(&path).unwrap();

    disk.delay(Duration::from_secs(1));
    let write_path = path.clone();
    let writer = std::thread::spawn(move || {
        held(&write_path, |writer| {
            drop(writer.put_setting_once("attribution", "slow-fsync", "committed", "now").unwrap());
        })
    });
    let wake = tokio::time::timeout(
        Duration::from_secs(5),
        signal.wait(0, 60_000, None),
    )
    .await
    .expect("the WAL hint did not settle");
    assert!(matches!(&wake, Wake::Changed(paths) if paths.contains(&path)), "{wake:?}");
    assert!(!writer.is_finished(), "the filesystem hint should settle before fsync returns");
    let settled = signal.revision(&path).expect("the settled watcher has a revision");
    assert!(settled > initial);
    assert!(!writer.is_finished(), "the commit should still be waiting on the slow disk");

    writer.join().unwrap();
    let visible = signal.revision(&path).expect("data_version should not need another file event");
    assert!(visible > settled, "the committed row became visible without advancing the cache revision");
    let saved = Writer::open_read_only(&path).unwrap().get_setting("attribution", "slow-fsync").unwrap();
    assert_eq!(saved.as_deref(), Some("committed"));
}

/// The service's stderr is the journal, on the same disk: a full pipe there
/// must not stop the pool, which reports a late request under its own lock.
/// Runs itself again as a child whose stderr nobody reads.
#[test]
fn a_stuck_journal_does_not_hold_the_pool() {
    const NAME: &str = "store::slow_disk::a_stuck_journal_does_not_hold_the_pool";
    if std::env::var_os("HERDER_STUCK_STDERR").is_some() {
        let (_root, path, _gate) = v4_fixture();
        owner_store(&path);
        unsafe {
            let flags = libc::fcntl(2, libc::F_GETFL);
            libc::fcntl(2, libc::F_SETFL, flags | libc::O_NONBLOCK);
            while libc::write(2, [b'.'; 512].as_ptr().cast(), 512) > 0 {}
            while libc::write(2, b".".as_ptr().cast(), 1) > 0 {}
            libc::fcntl(2, libc::F_SETFL, flags);
        }
        let store = authority::store(&path);
        let holder = store.writer(Wait::Try).unwrap();
        assert!(store.writer(Wait::bounded(Duration::from_millis(300))).is_err());
        drop(holder);
        store.writer(Wait::Try).unwrap();
        std::process::exit(0);
    }
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", NAME, "--nocapture"])
        .env("HERDER_STUCK_STDERR", "1")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(status.is_some_and(|status| status.success()), "the pool waited for the journal: {status:?}");
}
