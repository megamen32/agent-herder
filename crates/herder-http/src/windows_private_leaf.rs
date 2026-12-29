//! Windows-only, read-only private leaf handle prerequisite. NOT a complete
//! trusted path walk or a production API. Caller must first prove and retain
//! a trusted parent; OPEN_REPARSE_POINT only protects the last component.
//! The returned handle, not a reopened path, is the checked object.
#![cfg(windows)]

use std::{
    ffi::c_void,
    fs::{File, OpenOptions},
    io,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::{null_mut, NonNull},
};

type Ptr = *mut c_void;
const SYSTEM_SID: &[u8] = &[1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0];
const OPEN_REPARSE_POINT: u32 = 0x00200000;
const SHARE_READ: u32 = 1;
const REPARSE: u32 = 0x400;
const DIRECTORY: u32 = 0x10;
const DACL_PRESENT: u16 = 4;
const DACL_PROTECTED: u16 = 0x1000;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> Ptr;
    fn LocalFree(pointer: Ptr) -> Ptr;
    fn GetFileType(file: Ptr) -> u32;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn OpenProcessToken(process: Ptr, access: u32, token: *mut Ptr) -> i32;
    fn GetTokenInformation(token: Ptr, class: u32, data: Ptr, len: u32, required: *mut u32) -> i32;
    fn GetSecurityInfo(
        handle: Ptr, object_type: u32, information: u32,
        owner: *mut Ptr, group: *mut Ptr, dacl: *mut Ptr, sacl: *mut Ptr,
        descriptor: *mut Ptr,
    ) -> u32;
    fn GetSecurityDescriptorControl(descriptor: Ptr, control: *mut u16, revision: *mut u32) -> i32;
    fn IsValidSid(sid: Ptr) -> i32;
    fn GetLengthSid(sid: Ptr) -> u32;
    fn IsValidAcl(acl: Ptr) -> i32;
}

struct Local(NonNull<c_void>);
impl Drop for Local {
    fn drop(&mut self) {
        unsafe { LocalFree(self.0.as_ptr()); }
    }
}

fn rejected() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "unverified private file")
}

// Pointer provenance is a live descriptor or successful TokenUser API result.
// A SID is revision/count/authority followed by the counted u32 subauthorities.
unsafe fn sid_bytes(sid: Ptr) -> io::Result<Vec<u8>> {
    if sid.is_null() || unsafe { IsValidSid(sid) } == 0 {
        return Err(rejected());
    }
    let len = unsafe { GetLengthSid(sid) } as usize;
    if !(8..=68).contains(&len) {
        return Err(rejected());
    }
    Ok(unsafe { std::slice::from_raw_parts(sid.cast::<u8>(), len) }.to_vec())
}

fn current_user() -> io::Result<Vec<u8>> {
    let mut raw = null_mut();
    // TOKEN_QUERY (0x8), TokenUser (1). GetCurrentProcess is a pseudo-handle.
    if unsafe { OpenProcessToken(GetCurrentProcess(), 8, &mut raw) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut required = 0;
    unsafe { GetTokenInformation(token.as_raw_handle(), 1, null_mut(), 0, &mut required); }
    if required < std::mem::size_of::<Ptr>() as u32 || required > 4096 {
        return Err(rejected());
    }
    // TOKEN_USER starts with SID_AND_ATTRIBUTES.Sid, naturally aligned.
    let mut words = vec![0usize; (required as usize).div_ceil(std::mem::size_of::<usize>())];
    if unsafe {
        GetTokenInformation(token.as_raw_handle(), 1, words.as_mut_ptr().cast(), required, &mut required)
    } == 0 {
        return Err(io::Error::last_os_error());
    }
    unsafe { sid_bytes(words[0] as Ptr) }
}

fn u16le(bytes: &[u8]) -> u16 {
    u16::from_le_bytes([bytes[0], bytes[1]])
}

// Strict positive allowlist, not a general Windows authorization evaluator.
// Reject null/inherited/complex ACLs; even foreign READ grants are rejected.
// The only supported ACE is a plain ACCESS_ALLOWED_ACE with no inheritance.
// The ACL buffer is supplied by the kernel and already passed IsValidAcl.
fn private_acl(control: u16, acl: &[u8], owner: &[u8], expected: &[u8]) -> bool {
    if owner != expected || control & (DACL_PRESENT | DACL_PROTECTED) != (DACL_PRESENT | DACL_PROTECTED)
        || acl.len() < 8 || acl[0] != 2 || u16le(&acl[2..]) as usize != acl.len()
    {
        return false;
    }
    let mut offset = 8;
    let mut own_allow = false;
    for _ in 0..u16le(&acl[4..]) {
        let Some(ace) = acl.get(offset..) else { return false };
        if ace.len() < 16 || ace[0] != 0 || ace[1] != 0 {
            return false;
        }
        let size = u16le(&ace[2..]) as usize;
        let Some(ace) = ace.get(..size) else { return false };
        if ace.len() < 16 { return false; }
        let sid = &ace[8..];
        if sid[0] != 1 || sid.len() != 8 + 4 * usize::from(sid[1]) {
            return false;
        }
        if sid == expected {
            own_allow = true;
        } else if sid != SYSTEM_SID {
            return false;
        }
        offset += size;
    }
    own_allow
}

fn verify_descriptor(file: &File, expected: &[u8]) -> io::Result<()> {
    let (mut owner, mut dacl, mut descriptor) = (null_mut(), null_mut(), null_mut());
    // SE_FILE_OBJECT=1, OWNER_SECURITY_INFORMATION|DACL_SECURITY_INFORMATION=5.
    let result = unsafe {
        GetSecurityInfo(file.as_raw_handle(), 1, 5, &mut owner, null_mut(),
            &mut dacl, null_mut(), &mut descriptor)
    };
    let descriptor = NonNull::new(descriptor).map(Local);
    if result != 0 {
        return Err(io::Error::from_raw_os_error(result as i32));
    }
    let descriptor = descriptor.ok_or_else(rejected)?;
    let owner = unsafe { sid_bytes(owner) }?;
    let (mut control, mut revision) = (0, 0);
    if unsafe { GetSecurityDescriptorControl(descriptor.0.as_ptr(), &mut control, &mut revision) } == 0
        || dacl.is_null() || unsafe { IsValidAcl(dacl) } == 0
    {
        return Err(rejected());
    }
    let header = unsafe { std::slice::from_raw_parts(dacl.cast::<u8>(), 8) };
    let size = u16le(&header[2..]) as usize;
    if size < 8 { return Err(rejected()); }
    let acl = unsafe { std::slice::from_raw_parts(dacl.cast::<u8>(), size) };
    if !private_acl(control, acl, &owner, expected) {
        return Err(rejected());
    }
    Ok(())
}

/// Open a leaf in a preverified private parent, refusing final reparse points,
/// other object classes and non-private owner DACLs. No file data is read
/// until the descriptor is accepted. No ownership/permission changes.
/// The handle denies concurrent new writers/deletes while held; this is not
/// proof against pre-existing privileged handles, nor a parent traversal proof.
pub(crate) fn open_private_leaf_in_trusted_parent(path: &Path) -> io::Result<File> {
    // Bootstrap names are fixed ASCII filenames. Reject stream/device syntax
    // and Windows normalization aliases rather than opening a different leaf.
    let name = path.file_name().and_then(|v| v.to_str()).ok_or_else(rejected)?;
    if !valid_leaf_name(name) { return Err(rejected()); }
    let expected = current_user()?;
    let file = OpenOptions::new().read(true)
        .share_mode(SHARE_READ).custom_flags(OPEN_REPARSE_POINT).open(path)?;
    if unsafe { GetFileType(file.as_raw_handle()) } != 1
        || file.metadata()?.file_attributes() & (REPARSE | DIRECTORY) != 0
    {
        return Err(rejected());
    }
    verify_descriptor(&file, &expected)?;
    Ok(file)
}

fn valid_leaf_name(name: &str) -> bool {
    if name.is_empty() || name.ends_with('.') || !name.bytes().all(|c| {
        c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_')
    }) { return false; }
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    !stem.is_empty() && !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        && !(stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::OsStr, os::windows::ffi::OsStrExt};

    fn acl(sids: &[&[u8]], flags: u8, typ: u8) -> Vec<u8> {
        let mut bytes = vec![2,0,0,0,sids.len() as u8,0,0,0];
        for sid in sids {
            bytes.extend_from_slice(&[typ,flags,(8+sid.len()) as u8,0,1,0,0,0]);
            bytes.extend_from_slice(sid);
        }
        let len = bytes.len() as u16;
        bytes[2..4].copy_from_slice(&len.to_le_bytes());
        bytes
    }
    const WORLD: &[u8] = &[1,1,0,0,0,0,0,1,0,0,0,0];
    const PROTECTED: u16 = DACL_PRESENT | DACL_PROTECTED;

    #[test]
    fn exact_owner_and_protected_dacl_required() {
        let owned = acl(&[SYSTEM_SID],0,0);
        assert!(private_acl(PROTECTED,&owned,SYSTEM_SID,SYSTEM_SID));
        assert!(!private_acl(DACL_PRESENT,&owned,SYSTEM_SID,SYSTEM_SID));
        assert!(!private_acl(PROTECTED,&owned,WORLD,SYSTEM_SID));
        assert!(!private_acl(PROTECTED,&acl(&[SYSTEM_SID,WORLD],0,0),SYSTEM_SID,SYSTEM_SID));
        assert!(!private_acl(PROTECTED,&acl(&[SYSTEM_SID],0x10,0),SYSTEM_SID,SYSTEM_SID));
        assert!(!private_acl(PROTECTED,&acl(&[SYSTEM_SID],0,5),SYSTEM_SID,SYSTEM_SID));
        assert!(!private_acl(PROTECTED,&acl(&[],0,0),SYSTEM_SID,SYSTEM_SID));
    }

    #[test]
    fn bootstrap_leaf_names_reject_aliases_and_streams() {
        for name in ["profile.json", "state-1.db", "herder_1"] {
            assert!(valid_leaf_name(name));
        }
        for name in ["", ".", "..", "profile.json:other", "CON.txt", "aUx", "COM1",
            "LPT9.txt", "file.", "file ", "file\\name", "a/b", "é.json"] {
            assert!(!valid_leaf_name(name), "{name}");
        }
    }

    #[test]
    fn malformed_acl_does_not_authorize() {
        let mut owned = acl(&[SYSTEM_SID],0,0);
        for size in 0..owned.len() {
            assert!(!private_acl(PROTECTED,&owned[..size],SYSTEM_SID,SYSTEM_SID));
        }
        owned[10..12].copy_from_slice(&7u16.to_le_bytes());
        assert!(!private_acl(PROTECTED,&owned,SYSTEM_SID,SYSTEM_SID));
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn ConvertSidToStringSidW(sid: Ptr, text: *mut *mut u16) -> i32;
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text: *const u16, revision: u32, descriptor: *mut Ptr, size: *mut u32
        ) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileW(name: *const u16, access: u32, share: u32, security: *const SecurityAttributes,
            creation: u32, attributes: u32, template: Ptr) -> Ptr;
    }
    #[repr(C)]
    struct SecurityAttributes { length: u32, descriptor: Ptr, inherit: i32 }
    fn wide(s: &OsStr) -> Vec<u16> { s.encode_wide().chain([0]).collect() }

    #[test]
    fn native_private_empty_fixture_can_be_opened_without_reopening() {
        let sid = current_user().unwrap();
        let mut string = null_mut();
        assert_ne!(unsafe { ConvertSidToStringSidW(sid.as_ptr().cast_mut().cast(), &mut string) },0);
        let sid_text = Local(NonNull::new(string.cast()).unwrap());
        let mut len = 0;
        while unsafe { *string.add(len) } != 0 { len += 1; }
        let sid = String::from_utf16(unsafe { std::slice::from_raw_parts(string,len) }).unwrap();
        drop(sid_text);
        // Only a new, empty, uniquely named runner temp file; no broad grants.
        let sddl = wide(OsStr::new(&format!("O:{sid}D:P(A;;FA;;;{sid})")));
        let mut ptr = null_mut();
        assert_ne!(unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(),1,&mut ptr,null_mut()) },0);
        let descriptor = Local(NonNull::new(ptr).unwrap());
        let name = std::env::temp_dir().join(format!("herder-private-leaf-{}-{}.tmp",
            std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let path = wide(name.as_os_str());
        let attrs = SecurityAttributes { length: std::mem::size_of::<SecurityAttributes>() as u32,
            descriptor: descriptor.0.as_ptr(), inherit: 0 };
        let raw = unsafe { CreateFileW(path.as_ptr(),0x80000000,SHARE_READ,&attrs,1,0x80,null_mut()) };
        assert_ne!(raw as isize,-1,"{}",io::Error::last_os_error());
        drop(unsafe { File::from_raw_handle(raw) });
        let result = open_private_leaf_in_trusted_parent(&name);
        let cleanup = std::fs::remove_file(&name);
        // The returned handle forbids deletion. Drop before retry cleanup.
        let opened = result.is_ok();
        drop(result);
        if cleanup.is_err() { std::fs::remove_file(&name).unwrap(); }
        assert!(opened,"private native file rejected");
    }
}
