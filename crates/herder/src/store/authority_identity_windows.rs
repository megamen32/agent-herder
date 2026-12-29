//! Native fresh installer bootstrap and read-only authority identity binding.
//! No runtime owner grant or installed database migration.
//! The caller owns an already provisioned root/marker lock and a read-only
//! SQLite connection. Windows SQLite's actual OS handle is verified, rather
//! than inferring the identity of its DB from a path.
use super::{
    authority::{self as store_authority, AuthorityStore, Reservation, Wait},
    authority_identity::{AuthorityBinding, FileIdentity},
    authority_identity_candidate::read_validated_v6,
    windows_private_fs::{FileIdentity as NativeId, PrivateDir, PrivateFile, PrivateFilePolicy, PrivateStoreLock},
};
use rusqlite::{Connection, Result, ffi};
use std::{
    ffi::{OsStr,c_void},
    fs::File,
    io,
    os::windows::io::BorrowedHandle,
};

fn typed(id: NativeId) -> FileIdentity {
    FileIdentity::Windows { volume: id.volume_serial, file_id: id.file_id }
}

/// sqlite3_file_control WIN32_GET_HANDLE exposes the underlying Win32 VFS
/// HANDLE (sqlite.org/c3ref/c_fcntl_begin_atomic_write.html). Duplicate it only
/// while the same connection lives; do not close SQLite's original handle.
fn sqlite_read_handle(connection: &Connection) -> Result<File> {
    sqlite_file_handle(connection, true)
}

fn sqlite_file_handle(connection: &Connection, read_only: bool) -> Result<File> {
    let mut raw: *mut c_void = std::ptr::null_mut();
    let expected_mode = if read_only { 1 } else { 0 };
    let code = unsafe {
        let db = connection.handle();
        if ffi::sqlite3_db_readonly(db,c"main".as_ptr()) != expected_mode {
            return Err(rusqlite::Error::InvalidQuery);
        }
        ffi::sqlite3_file_control(db,c"main".as_ptr(),ffi::SQLITE_FCNTL_WIN32_GET_HANDLE,
            (&mut raw as *mut *mut c_void).cast())
    };
    if code != ffi::SQLITE_OK || raw.is_null() || raw as isize == -1 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    // SAFETY: SQLite owns this valid handle for the duration of this call.
    // The duplicate is owned independently and is closed by Rust only.
    let borrowed = unsafe { BorrowedHandle::borrow_raw(raw) };
    borrowed.try_clone_to_owned().map(File::from).map_err(|_| rusqlite::Error::InvalidQuery)
}

struct RetainedAuthority<'guard,'root> {
    _root_lock: &'guard PrivateStoreLock<'root>,
    authority: PrivateDir,
    gate: PrivateFile,
    database: PrivateFile,
    expected: AuthorityBinding,
}

impl<'guard,'root> RetainedAuthority<'guard,'root> {
    fn from_marked_root(root_lock: &'guard PrivateStoreLock<'root>, storage_id: &str, generation: &str) -> io::Result<Self> {
        if generation.is_empty() || generation.len()>4096 || generation.chars().any(char::is_control) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"invalid authority generation"));
        }
        let authority = root_lock.open_marked_child(OsStr::new("authority"),OsStr::new("authority.json"),storage_id)?;
        let gate = authority.open_file(OsStr::new("gate"),PrivateFilePolicy::OwnerPrivate)?;
        let database = authority.open_file(OsStr::new("state.db"),PrivateFilePolicy::OwnerPrivate)?;
        if gate.identity == database.identity {
            return Err(io::Error::new(io::ErrorKind::InvalidData,"gate and database are the same file"));
        }
        let expected = AuthorityBinding { generation:generation.into(),gate:typed(gate.identity),database:typed(database.identity) };
        Ok(Self { _root_lock:root_lock, authority, gate, database, expected })
    }

    /// The candidate accepts only a closed rollback-journal read fixture,
    /// not a WAL execution store. The verified pinned gate here is read-only,
    /// and is not an acquisition of the HumanStop write lock.
    fn read_matching(&self, connection: &Connection) -> Result<bool> {
        let actual = sqlite_read_handle(connection)?;
        let policy = PrivateFilePolicy::OwnerPrivate;
        let verify = |file: &File| self.authority.verify_open_file(file,policy)
            .map_err(|_| rusqlite::Error::InvalidQuery);
        if verify(&actual)? != self.database.identity
            || verify(&self.database.file)? != self.database.identity
            || verify(&self.gate.file)? != self.gate.identity {
            return Ok(false);
        }
        let tx = connection.unchecked_transaction()?;
        let journal: String = tx.pragma_query_value(None,"journal_mode",|r|r.get(0))?;
        if journal != "delete" { return Ok(false); }
        let binding = read_validated_v6(&tx)?;
        if verify(&actual)? != self.database.identity || verify(&self.gate.file)? != self.gate.identity {
            return Ok(false);
        }
        Ok(binding.as_ref() == Some(&self.expected))
    }
}

/// Explicit installer bootstrap. No runtime grant, existing database migration,
/// or fallback owner root. A failed partial provisioning remains unadopted.
pub fn bootstrap_windows_owner(protected: &std::path::Path)
    -> std::result::Result<serde_json::Value, Box<dyn std::error::Error>>
{
    let root = PrivateDir::open_bootstrap_owner_root(protected)?;
    let generation = format!("ahap-owner-{}-{}", std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos());
    bootstrap_at(&root, protected, &generation)
}

fn bootstrap_at(root: &PrivateDir, protected: &std::path::Path, generation: &str)
    -> std::result::Result<serde_json::Value, Box<dyn std::error::Error>>
{
    use super::{authority_identity_candidate::v6_reference_fixture,
        windows_private_fs::PublishOutcome};
    let name = |s: &'static str| OsStr::new(s);
    let verified = |outcome| -> io::Result<NativeId> { match outcome {
        PublishOutcome::Verified(id) => Ok(id),
        PublishOutcome::RenamedReadbackUnavailable{error,..} => Err(error),
    }};
    let root_lock = root.try_lock_store(name("bootstrap.lock"))?;
    let child = root_lock.create_fresh_child(name("authority"))?;
    let child_lock = child.try_lock_store(name("bootstrap.lock"))?;
    let gate = verified(child_lock.publish_new(name("stage-gate"), name("gate"), b"")?)?;
    let gate_lock = child.try_lock_existing(name("gate"),gate)?;
    let gate_id = typed(gate);
    let database_id = verified(gate_lock.publish_new_with_identity(name("stage-db"), name("state.db"), |native| {
        // Create a complete empty v6 in memory; serialize directly to the
        // checked staging handle. No path-based writable SQLite connection,
        // WAL/shared memory, or sidecar can appear while bootstrapping.
        let build = || -> Result<Vec<u8>> {
            let database = v6_reference_fixture()?;
            let (kind,gc) = gate_id.columns().ok_or(rusqlite::Error::InvalidQuery)?;
            let (_,dc) = typed(native).columns().ok_or(rusqlite::Error::InvalidQuery)?;
            let gv = gc.volume.ok_or(rusqlite::Error::InvalidQuery)?;
            let gf = gc.file_id.ok_or(rusqlite::Error::InvalidQuery)?;
            let dv = dc.volume.ok_or(rusqlite::Error::InvalidQuery)?;
            let df = dc.file_id.ok_or(rusqlite::Error::InvalidQuery)?;
            database.execute("INSERT INTO humanstop_authority(singleton,generation,identity_kind,gate_volume,gate_file_id,database_volume,database_file_id,created_at) VALUES(1,?1,?2,?3,?4,?5,?6,'bootstrap')",
                rusqlite::params![generation,kind,&gv[..],&gf[..],&dv[..],&df[..]])?;
            let expected = AuthorityBinding { generation:generation.into(), gate:gate_id, database:typed(native) };
            if read_validated_v6(&database)?.as_ref() != Some(&expected) { return Err(rusqlite::Error::InvalidQuery); }
            let bytes = database.serialize("main")?.to_vec();
            Ok(bytes)
        };
        build().map_err(io::Error::other)
    })?)?;
    let authority = protected.join("authority");
    let database = authority.join("state.db");
    let gate_path = authority.join("gate");
    let expected = AuthorityBinding { generation:generation.into(), gate:gate_id, database:typed(database_id) };
    let pinned = gate_lock.open_root_file(name("state.db"))?;
    let reader = Connection::open_with_flags(&database,rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let actual = sqlite_read_handle(&reader)?;
    if pinned.identity != database_id || child.verify_open_file(&actual,PrivateFilePolicy::OwnerPrivate)? != database_id
        || read_validated_v6(&reader)?.as_ref() != Some(&expected) {
        return Err("fresh authority readback mismatch".into());
    }
    let journal: String = reader.pragma_query_value(None,"journal_mode",|r|r.get(0))?;
    if journal != "delete" || child.verify_open_file(&actual,PrivateFilePolicy::OwnerPrivate)? != database_id {
        return Err("fresh authority database is not a closed rollback journal".into());
    }
    drop(reader); drop(actual); drop(pinned);
    verified(root_lock.publish_child_marker(&child,name("authority"),name("stage-authority"),name("authority.json"),generation)?)?;
    let seed_path = authority.join("seed.json");
    let seed = serde_json::json!({"database":database,"gate":gate_path,"generation":generation,"profile_seed":seed_path});
    // The installer treats this exact seed as the last completion marker.
    verified(gate_lock.publish_new(name("stage-seed"),name("seed.json"),&serde_json::to_vec(&seed)?)?)?;
    Ok(seed)
}

/// Check an existing, complete native bootstrap using the actual protected OS
/// profile root. No path from the seed is trusted as a filesystem target.
/// The verified native gate is acquired only to prove its identity and
/// exclusivity; no runtime writer, adapter, authorization or HTTP listener
/// is admitted by this read-only diagnostic.
pub fn verify_windows_bootstrap_authority(protected: &std::path::Path)
    -> std::result::Result<(), Box<dyn std::error::Error>>
{
    let root = PrivateDir::open_bootstrap_owner_root(protected)?;
    verify_bootstrap_at(&root, protected)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BootstrapSeed {
    database: std::path::PathBuf,
    gate: std::path::PathBuf,
    generation: String,
    profile_seed: std::path::PathBuf,
}

fn existing_bootstrap_lock(root: &PrivateDir) -> io::Result<PrivateStoreLock<'_>> {
    let name = |s: &'static str| OsStr::new(s);
    // No creation or fallback when incomplete.
    let existing = root.open_file(name("bootstrap.lock"), PrivateFilePolicy::OwnerPrivate)?;
    let identity = existing.identity;
    drop(existing);
    root.try_lock_existing(name("bootstrap.lock"), identity)
}

/// Sidecar recovery is not yet a verified native writer contract. Refuse any
/// existing rollback journal, WAL or shared memory, including an untrusted
/// reparse/ACL, before asking SQLite to read or write the protected file.
fn require_no_sqlite_sidecars(authority: &PrivateDir) -> io::Result<()> {
    for name in ["state.db-journal", "state.db-wal", "state.db-shm"] {
        match authority.open_file(OsStr::new(name), PrivateFilePolicy::OwnerPrivate) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            _ => return Err(io::Error::new(io::ErrorKind::InvalidData,
                "existing or unverified SQLite sidecar requires native recovery")),
        }
    }
    Ok(())
}

fn read_verified_bootstrap<'guard, 'root>(
    root: &PrivateDir,
    protected: &std::path::Path,
    root_lock: &'guard PrivateStoreLock<'root>,
) -> std::result::Result<(RetainedAuthority<'guard, 'root>, PrivateFile, Connection),
                          Box<dyn std::error::Error>>
{
    use std::io::Read;
    let name = |s: &'static str| OsStr::new(s);
    let policy = PrivateFilePolicy::OwnerPrivate;
    let fail = || io::Error::new(io::ErrorKind::PermissionDenied, "native bootstrap authority mismatch");

    // Read the fixed, protected completion marker only, retaining its handle.
    // Its generation is not authority until the directory binding, database
    // row, gate file and actual SQLite handle agree.
    let candidate = root.open_dir(name("authority"))?;
    let mut seed_file = candidate.open_file(name("seed.json"), policy)?;
    let size = seed_file.file.metadata()?.len();
    if size == 0 || size > 65_536 { return Err(fail().into()); }
    let mut bytes = Vec::new();
    Read::by_ref(&mut seed_file.file).take(65_537).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != size || seed_file.file.metadata()?.len() != size {
        return Err(fail().into());
    }
    let seed: BootstrapSeed = serde_json::from_slice(&bytes)?;
    let authority_path = protected.join("authority");
    if seed.database != authority_path.join("state.db")
        || seed.gate != authority_path.join("gate")
        || seed.profile_seed != authority_path.join("seed.json") {
        return Err(fail().into());
    }

    let native = RetainedAuthority::from_marked_root(
        root_lock, &seed.generation, &seed.generation)?;
    if native.authority.identity() != candidate.identity() {
        return Err(fail().into());
    }
    require_no_sqlite_sidecars(&native.authority)?;
    let reader = Connection::open_with_flags(
        authority_path.join("state.db"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    if !native.read_matching(&reader)? { return Err(fail().into()); }

    Ok((native, seed_file, reader))
}

fn verify_bootstrap_at(root: &PrivateDir, protected: &std::path::Path)
    -> std::result::Result<(), Box<dyn std::error::Error>>
{
    let name = |s: &'static str| OsStr::new(s);
    let policy = PrivateFilePolicy::OwnerPrivate;
    let fail = || io::Error::new(io::ErrorKind::PermissionDenied, "native bootstrap authority mismatch");
    let root_lock = existing_bootstrap_lock(root)?;
    let (native, seed_file, reader) = read_verified_bootstrap(root, protected, &root_lock)?;

    // Preserve the proven database handle. Close the read gate handle so the
    // same gate can be acquired with exclusive locking. The exact persisted
    // identity has already been checked; acquisition cannot create the gate.
    let RetainedAuthority { authority, gate, database, expected, .. } = native;
    let gate_id = gate.identity;
    drop(gate);
    let gate_lock = authority.try_lock_existing(name("gate"), gate_id)?;
    let pinned_db = gate_lock.open_root_file(name("state.db"))?;
    let pinned_seed = gate_lock.open_root_file(name("seed.json"))?;
    let actual = sqlite_read_handle(&reader)?;
    if gate_lock.lock_identity() != gate_id || pinned_db.identity != database.identity
        || pinned_seed.identity != seed_file.identity
        || authority.verify_open_file(&actual, policy)? != database.identity
        || authority.verify_open_file(&database.file, policy)? != database.identity
        || authority.verify_open_file(&seed_file.file, policy)? != seed_file.identity {
        return Err(fail().into());
    }
    let transaction = reader.unchecked_transaction()?;
    let journal: String = transaction.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
    if journal != "delete" || read_validated_v6(&transaction)?.as_ref() != Some(&expected)
        || authority.verify_open_file(&actual, policy)? != database.identity {
        return Err(fail().into());
    }
    // Recheck the protected gate and named state under the retained lock.
    if gate_lock.open_root_file(name("state.db"))?.identity != database.identity {
        return Err(fail().into());
    }
    Ok(())
}

/// Private reservation identity. Only the exact native readback can mint
/// this token; it is never an owner grant and is rechecked after queue wait.
pub(super) struct NativeStoreBinding {
    path: std::path::PathBuf,
    root: NativeId,
    expected: AuthorityBinding,
}
impl NativeStoreBinding {
    pub(super) fn path(&self) -> &std::path::Path { &self.path }
    pub(super) fn authority_binding(&self) -> &AuthorityBinding { &self.expected }
}

fn register_native_store_at(root: &PrivateDir, protected: &std::path::Path)
    -> std::result::Result<NativeStoreBinding, Box<dyn std::error::Error>>
{
    let binding = {
        let root_lock = existing_bootstrap_lock(root)?;
        let (native, _seed, _reader) = read_verified_bootstrap(root, protected, &root_lock)?;
        NativeStoreBinding {
            path: protected.join("authority").join("state.db"),
            root: root.identity(),
            expected: native.expected.clone(),
        }
    }; // Close the SQLite connection and all native pins before registration.
    store_authority::register_native_windows(&binding)?;
    Ok(binding)
}

/// The exact validated RW connection enters the existing Reservation once.
/// Only this native module can construct it after the handle and schema checks.
pub(super) struct NativeVerifiedConnection {
    connection: Connection,
    expected: AuthorityBinding,
}
impl NativeVerifiedConnection {
    pub(super) fn into_parts(self) -> (Connection, AuthorityBinding) {
        (self.connection, self.expected)
    }
}

/// One candidate writer using the ordinary store Writer and intent decision.
/// Drop the connection first, then its duplicate and named pin, and only
/// then the gate. No pooled/generic v6 open nor runtime owner grant is added.
struct RetainedV6Writer<'root, 'ticket> {
    writer: super::Writer,
    actual: File,
    database: PrivateFile,
    gate: PrivateStoreLock<'root>,
    authority: &'root PrivateDir,
    expected: AuthorityBinding,
    // Borrow the single existing writer ticket. It cannot be dropped until
    // this candidate's real Writer, file pins and gate have gone away.
    _reservation: &'ticket mut Reservation,
}

fn verify_write_handle(
    authority: &PrivateDir,
    gate: &PrivateStoreLock<'_>,
    database: &PrivateFile,
    actual: &File,
    connection: &Connection,
    expected: &AuthorityBinding,
) -> Result<()> {
    let reject = |_| rusqlite::Error::InvalidQuery;
    let policy = PrivateFilePolicy::OwnerPrivate;
    let current = sqlite_file_handle(connection, false)?;
    let named = gate.pin_existing_sqlite(OsStr::new("state.db"), database.identity)
        .map_err(reject)?;
    if typed(gate.lock_identity()) != expected.gate
        || typed(database.identity) != expected.database
        || named.identity != database.identity
        || authority.verify_open_file(&database.file, policy).map_err(reject)? != database.identity
        || authority.verify_open_file(actual, policy).map_err(reject)? != database.identity
        || authority.verify_open_file(&current, policy).map_err(reject)? != database.identity {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(())
}

fn verify_write_schema(connection: &Connection, expected: &AuthorityBinding) -> Result<()> {
    let journal: String = connection.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
    let synchronous: i32 = connection.pragma_query_value(None, "synchronous", |r| r.get(0))?;
    if journal != "delete" || synchronous < 2 || read_validated_v6(connection)?.as_ref() != Some(expected) {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(())
}

impl<'root, 'ticket> RetainedV6Writer<'root, 'ticket> {
    /// No SQLite query or writer-version function is installed before its
    /// actual writable VFS handle is compared against the pinned native
    /// identity. The path is constructed from the protected root by the
    /// caller. Neither a v5 nor malformed v6 store is opened as a Writer.
    fn open(reservation: &'ticket mut Reservation,
        authority: &'root PrivateDir, gate: PrivateStoreLock<'root>,
        database_id: NativeId, expected: AuthorityBinding, path: &std::path::Path,
    ) -> std::result::Result<Self, Box<dyn std::error::Error>> {
        if typed(gate.lock_identity()) != expected.gate || typed(database_id) != expected.database {
            return Err(rusqlite::Error::InvalidQuery.into());
        }
        require_no_sqlite_sidecars(authority)?;
        let database = gate.pin_existing_sqlite(OsStr::new("state.db"), database_id)?;
        let connection = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let actual = sqlite_file_handle(&connection, false)?;
        verify_write_handle(authority, &gate, &database, &actual, &connection, &expected)?;
        // Schema and generation are checked while the exact gate is retained.
        // Do not turn on a SQLite writer version for an unverified document.
        {
            let transaction = connection.unchecked_transaction()?;
            verify_write_schema(&transaction, &expected)?;
        }
        let writer = reservation.admit_native_v6(NativeVerifiedConnection {
            connection, expected: expected.clone(),
        })?;
        Ok(Self { writer, actual, database, gate, authority, expected, _reservation: reservation })
    }

    /// Same transactional preparation used by Writer::prepare_intent.
    /// This candidate deliberately admits only this local store proof, not
    /// native dispatch, a public write API, or an application authority.
    fn prepare_intent(&mut self, intent: &super::intents::NewIntent<'_>)
        -> Result<super::intents::PrepareResult>
    {
        let Self { writer, actual, database, gate, authority, expected, .. } = self;
        let transaction = writer.connection_mut()
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let verify = |connection: &Connection| -> Result<()> {
            verify_write_handle(authority, gate, database, actual, connection, expected)?;
            verify_write_schema(connection, expected)?;
            let version: i32 = connection.query_row("SELECT herder_writer_version()", [], |r| r.get(0))?;
            let foreign_keys: i32 = connection.pragma_query_value(None, "foreign_keys", |r| r.get(0))?;
            if version != 6 || foreign_keys != 1 { return Err(rusqlite::Error::InvalidQuery); }
            Ok(())
        };
        verify(&transaction)?;
        let result = super::intents::prepare_in_transaction(&transaction, intent)?;
        verify(&transaction)?;
        if matches!(&result, super::intents::PrepareResult::Created { .. }) {
            transaction.commit()?;
        }
        // No fallible reread after commit that would present a committed
        // intent as a refused operation.
        Ok(result)
    }
}

/// Private candidate admission from the exact same bootstrap read boundary.
/// A passed generation string, a copied DB, and a newly-created gate are not
/// authority. The root lock outlives the native writer and never escapes.
fn with_native_writer_at<T>(root: &PrivateDir, protected: &std::path::Path,
    binding: &NativeStoreBinding, wait: Wait,
    use_writer: impl FnOnce(&mut RetainedV6Writer<'_, '_>) -> Result<T>,
) -> std::result::Result<T, Box<dyn std::error::Error>> {
    if binding.root != root.identity()
        || binding.path != protected.join("authority").join("state.db") {
        return Err(rusqlite::Error::InvalidQuery.into());
    }
    // Ordinary pool admission precedes the native root lock, gate and
    // database readback. A queued request retains only the protected root
    // anchor, not the bootstrap lock, gate or any database file pin.
    let mut reservation = store_authority::store(binding.path()).writer(wait)?;
    let root_lock = existing_bootstrap_lock(root)?;
    let (native, seed_file, reader) = read_verified_bootstrap(root, protected, &root_lock)?;
    if native.expected != binding.expected {
        return Err(rusqlite::Error::InvalidQuery.into());
    }
    let RetainedAuthority { authority, gate, database, expected, .. } = native;
    let (gate_id, database_id) = (gate.identity, database.identity);
    drop(gate);
    let gate_lock = authority.try_lock_existing(OsStr::new("gate"), gate_id)?;
    // Transition from the original read-only witness (which denies sharing
    // with a writer) to the root-relative write-compatible pin under the
    // same exact gate. Compare against the already proven Windows identity.
    drop(reader);
    drop(database);
    let mut writer = RetainedV6Writer::open(&mut reservation, &authority, gate_lock, database_id,
        expected, binding.path())?;
    if writer.gate.open_root_file(OsStr::new("seed.json"))?.identity != seed_file.identity {
        return Err(rusqlite::Error::InvalidQuery.into());
    }
    Ok(use_writer(&mut writer)?)
}

#[test]
fn native_fresh_bootstrap_publishes_exact_v6_only_once() {
    use super::windows_private_fs::with_owner_private_security_attributes;
    use std::{fs::OpenOptions,os::windows::{ffi::OsStrExt,fs::OpenOptionsExt}};
    #[link(name="kernel32")]
    unsafe extern "system" { fn CreateDirectoryW(name:*const u16,security:*const c_void)->i32; }
    let temp = tempfile::tempdir().unwrap();
    let protected = temp.path().join("herder-owner-home");
    let wide:Vec<u16> = protected.as_os_str().encode_wide().chain([0]).collect();
    with_owner_private_security_attributes(|attributes| {
        if unsafe { CreateDirectoryW(wide.as_ptr(),attributes) }==0 { Err(io::Error::last_os_error()) }
        else { Ok(()) }
    }).unwrap();
    let file = OpenOptions::new().access_mode(0x00120089|0x20)
        .share_mode(1).custom_flags(0x00200000|0x02000000).open(&protected).unwrap();
    let root = PrivateDir::from_preverified_anchor(file).unwrap();
    let seed = bootstrap_at(&root,&protected,"fixture-generation").unwrap();
    let seed_path = protected.join("authority/seed.json");
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&std::fs::read(&seed_path).unwrap()).unwrap(),seed);
    let database = protected.join("authority/state.db");
    let before = std::fs::read(&database).unwrap();
    assert!(bootstrap_at(&root,&protected,"wrong-generation").is_err());
    assert_eq!(std::fs::read(&database).unwrap(),before);
    let root_lock = root.try_lock_store(OsStr::new("bootstrap.lock")).unwrap();
    let native = RetainedAuthority::from_marked_root(&root_lock,"fixture-generation","fixture-generation").unwrap();
    let reader = Connection::open_with_flags(&database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    assert!(native.read_matching(&reader).unwrap());
    assert!(super::Writer::validate_scoped_schema(&reader).is_err());
    assert!(!protected.join("authority/state.db-wal").exists());
    assert!(!protected.join("authority/state.db-journal").exists());
    drop(reader); drop(native); drop(root_lock);
    assert!(verify_bootstrap_at(&root, &protected).is_ok());
    assert_eq!(std::fs::read(&database).unwrap(), before);
}

#[test]
fn native_boot_read_matches_sqlite_handle_and_marked_file_not_copy() {
    use super::{
        authority_identity_candidate::{v6_reference_fixture,writer_version},
        windows_private_fs::{with_owner_private_security_attributes,PublishOutcome},
    };
    use std::{fs::OpenOptions,os::windows::{ffi::OsStrExt,fs::OpenOptionsExt},path::Path};
    use rusqlite::OpenFlags;
    #[link(name="kernel32")]
    unsafe extern "system" {
        fn CreateDirectoryW(name:*const u16, security:*const c_void)->i32;
    }
    fn create_protected(path:&Path) {
        let wide:Vec<u16>=path.as_os_str().encode_wide().chain([0]).collect();
        with_owner_private_security_attributes(|attributes| {
            if unsafe { CreateDirectoryW(wide.as_ptr(),attributes) }==0 {
                Err(io::Error::last_os_error())
            } else { Ok(()) }
        }).unwrap();
    }
    // A brand new temp fixture; the owner explicitly provisions these two
    // private directories and marker. No profile directory or real DB opened.
    let temp=tempfile::tempdir().unwrap();
    let root_path=temp.path().join("herder-owner-home");
    create_protected(&root_path);
    let authority_path=root_path.join("authority");
    create_protected(&authority_path);
    let root_handle=OpenOptions::new().access_mode(0x00120089|0x20)
        .share_mode(1).custom_flags(0x00200000|0x02000000).open(&root_path).unwrap();
    let root=PrivateDir::from_preverified_anchor(root_handle).unwrap();
    let lock=root.try_lock_store(OsStr::new("fixture-bootstrap.lock")).unwrap();
    let child=root.open_dir(OsStr::new("authority")).unwrap();
    let root_id=root.identity();let child_id=child.identity();
    let marker=serde_json::to_vec(&serde_json::json!({
        "version":2,"storage_id":"fixture-storage","child":"authority",
        "volume_serial":root_id.volume_serial,"root_file_id":root_id.file_id,
        "directory_file_id":child_id.file_id
    })).unwrap();
    assert!(RetainedAuthority::from_marked_root(&lock,"fixture-storage","generation").is_err());
    assert!(matches!(lock.publish_new(OsStr::new("stage-marker"),OsStr::new("authority.json"),&marker).unwrap(),PublishOutcome::Verified(_)));
    let child_lock=child.try_lock_store(OsStr::new("fixture-child.lock")).unwrap();
    for (stage,leaf) in [("stage-gate","gate"),("stage-db","state.db")] {
        assert!(matches!(child_lock.publish_new(OsStr::new(stage),OsStr::new(leaf),b"").unwrap(),PublishOutcome::Verified(_)));
    }
    let path=authority_path.join("state.db");
    // Materialize the exact already-reviewed v6 synthetic reference into the
    // pre-provisioned empty fixture. The installed v5 DB migration is not
    // called, and SQLite cannot create any other named authority file here.
    let fixture=v6_reference_fixture().unwrap();
    fixture.execute("VACUUM INTO ?1",[path.to_str().unwrap()]).unwrap();
    drop(fixture);
    let native=RetainedAuthority::from_marked_root(&lock,"fixture-storage","generation").unwrap();
    let expected=native.expected.clone();
    drop(native);
    let writer=Connection::open_with_flags(&path,OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
    writer_version(&writer,6).unwrap();
    let (kind,gc)=expected.gate.columns().unwrap();
    let (_,dc)=expected.database.columns().unwrap();
    let gv=gc.volume.unwrap();let gf=gc.file_id.unwrap();
    let dv=dc.volume.unwrap();let df=dc.file_id.unwrap();
    writer.execute("INSERT INTO humanstop_authority(singleton,generation,identity_kind,gate_volume,gate_file_id,database_volume,database_file_id,created_at) VALUES(1,'generation',?1,?2,?3,?4,?5,'fixture')",
        rusqlite::params![kind,&gv[..],&gf[..],&dv[..],&df[..]]).unwrap();
    // A read/write SQLite connection may not be used as evidence.
    let native=RetainedAuthority::from_marked_root(&lock,"fixture-storage","generation");
    // The pinned read handle intentionally conflicts with competing writers;
    // if it can be opened, the read-only admission check must still refuse it.
    if let Ok(native)=native { assert!(native.read_matching(&writer).is_err()); }
    drop(writer);
    let native=RetainedAuthority::from_marked_root(&lock,"fixture-storage","generation").unwrap();
    assert!(RetainedAuthority::from_marked_root(&lock,"other-storage","generation").is_err());
    let reader=Connection::open_with_flags(&path,OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    assert!(native.read_matching(&reader).unwrap());
    assert!(super::Writer::validate_scoped_schema(&reader).is_err()); // no live v6 activation
    let wrong=RetainedAuthority::from_marked_root(&lock,"fixture-storage","other-generation").unwrap();
    assert!(!wrong.read_matching(&reader).unwrap());
    // Byte-identical copy under the same protected directory: its Windows ID
    // differs even when schema, generation and all stored values match.
    let bytes=std::fs::read(&path).unwrap();
    assert!(matches!(child_lock.publish_new(OsStr::new("stage-copy"),OsStr::new("copy.db"),&bytes).unwrap(),PublishOutcome::Verified(_)));
    let copied=Connection::open_with_flags(authority_path.join("copy.db"),OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    assert!(!native.read_matching(&copied).unwrap());
}

#[cfg(test)]
#[path = "authority_identity_windows/writer_tests.rs"]
mod writer_tests;
