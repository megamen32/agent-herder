//! Fixture-only sealed leaf read from a verified Windows private directory.
//! Does not resolve legacy absolute archive paths or establish resource
//! authority. No claim may treat an unavailable native read as clear.
#[path = "../../windows_private_fs.rs"]
mod windows_private_fs;
use super::{invalid,windows_snapshot::snapshot};
use std::{ffi::OsStr,io::{self,Read}};
use windows_private_fs::{PrivateDir,PrivateFilePolicy};

/// The pinned root-relative read-only ACL and single-link native snapshot
/// are both required. Check the same handle after the bounded read, then
/// reopen only that exact leaf through the same retained directory handle.
fn sealed_leaf(dir:&PrivateDir,leaf:&OsStr,maximum:u64)->io::Result<Vec<u8>>{
    let mut pinned=dir.open_file(leaf,PrivateFilePolicy::OwnerReadOnly)?;
    let before=snapshot(&pinned.file)?;
    if before.len>maximum { return Err(invalid("migration evidence too large")); }
    let mut bytes=Vec::new();
    Read::by_ref(&mut pinned.file).take(maximum.checked_add(1).ok_or_else(||invalid("invalid evidence bound"))?).read_to_end(&mut bytes)?;
    let named=dir.open_file(leaf,PrivateFilePolicy::OwnerReadOnly)?;
    if bytes.len() as u64!=before.len || snapshot(&pinned.file)?!=before || snapshot(&named.file)?!=before {
        return Err(invalid("migration evidence changed during read"));
    }
    Ok(bytes)
}

#[test]
fn an_owner_writable_private_fixture_is_not_sealed_evidence(){
    use windows_private_fs::{with_owner_private_security_attributes,PublishOutcome};
    use std::{ffi::c_void,fs::OpenOptions,os::windows::{ffi::OsStrExt,fs::OpenOptionsExt}};
    #[link(name="kernel32")]
    unsafe extern "system" { fn CreateDirectoryW(name:*const u16,security:*const c_void)->i32; }
    let temp=tempfile::tempdir().unwrap();
    let path=temp.path().join("protected");
    let wide:Vec<u16>=path.as_os_str().encode_wide().chain([0]).collect();
    with_owner_private_security_attributes(|attributes|{
        if unsafe{CreateDirectoryW(wide.as_ptr(),attributes)}==0 {
            Err(io::Error::last_os_error())
        }else{Ok(())}
    }).unwrap();
    let anchor=OpenOptions::new().access_mode(0x00120089|0x20)
        .share_mode(1).custom_flags(0x00200000|0x02000000).open(&path).unwrap();
    let dir=PrivateDir::from_preverified_anchor(anchor).unwrap();
    let lock=dir.try_lock_store(OsStr::new("fixture.lock")).unwrap();
    assert!(matches!(lock.publish_new(OsStr::new("stage-hold"),OsStr::new("migration-hold.json"),b"{}").unwrap(),PublishOutcome::Verified(_)));
    assert!(sealed_leaf(&dir,OsStr::new("migration-hold.json"),65536).is_err());
    assert!(sealed_leaf(&dir,OsStr::new("absent.json"),65536).is_err());
}
