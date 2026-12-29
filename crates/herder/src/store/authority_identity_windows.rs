//! Fixture-only native boot authority identity binding.
//! No product wiring, migration, lock acquisition or authority grant here.
//! The caller owns an already provisioned root/marker lock and a read-only
//! SQLite connection. Windows SQLite's actual OS handle is verified, rather
//! than inferring the identity of its DB from a path.
use super::{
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
    let mut raw: *mut c_void = std::ptr::null_mut();
    let code = unsafe {
        let db = connection.handle();
        if ffi::sqlite3_db_readonly(db,c"main".as_ptr()) != 1 {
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
