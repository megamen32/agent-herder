//! Windows-only shared read-only private filesystem prerequisite.
//! Caller must first establish the intended trusted root anchor. Every later
//! component is opened relative to its verified parent handle, without
//! following reparse points. No path reopen, ACL mutation or implicit creation.
//! No production caller is wired until native fixture and anchor proof pass.
#![cfg(windows)]

#[path = "windows_private_fs/profile.rs"]
mod profile;
#[path = "windows_private_fs/write.rs"]
mod write;
#[cfg(test)]
#[allow(unused_imports)]
pub(crate) use write::tests::marked_topic_fixture;
pub(crate) use write::{
    PrivateStoreLock, PublishOutcome, AppendOutcome, WindowsTopicRecords, with_owner_private_security_attributes,
    verify_owner_private_descriptor, verify_owner_private_pipe,
};

use std::{
    ffi::{c_void, OsStr},
    fs::{File, OpenOptions},
    io,
    os::windows::{
        ffi::OsStrExt,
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
const FILE_GENERIC_READ: u32 = 0x00120089;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PrivateFilePolicy {
    OwnerPrivate,
    // Owner allow ACE may grant only data/attributes/EA read, READ_CONTROL,
    // SYNCHRONIZE. Owner's implicit ability to change DACL is not revocation.
    OwnerReadOnly,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FileIdentity {
    pub volume_serial: u64,
    pub file_id: [u8; 16],
    pub links: u32,
}

pub(crate) struct PrivateFile {
    pub file: File,
    pub identity: FileIdentity,
}
pub(crate) struct PrivateDir {
    file: File,
    identity: FileIdentity,
    owner: Vec<u8>,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> Ptr;
    fn LocalFree(pointer: Ptr) -> Ptr;
    fn GetFileType(file: Ptr) -> u32;
    fn GetFileInformationByHandleEx(file: Ptr, class: u32, info: Ptr, size: u32) -> i32;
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

fn process_token() -> io::Result<OwnedHandle> {
    let mut raw = null_mut();
    // TOKEN_QUERY (0x8), TokenUser (1). GetCurrentProcess is a pseudo-handle.
    if unsafe { OpenProcessToken(GetCurrentProcess(), 8, &mut raw) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

fn current_user() -> io::Result<Vec<u8>> {
    token_user(&process_token()?)
}

fn token_user(token: &OwnedHandle) -> io::Result<Vec<u8>> {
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
    private_acl_with_policy(control, acl, owner, expected, PrivateFilePolicy::OwnerPrivate)
}

fn private_acl_with_policy(control: u16, acl: &[u8], owner: &[u8], expected: &[u8],
    policy: PrivateFilePolicy) -> bool {
    private_acl_for(control, acl, owner, expected, policy, false)
}

fn private_acl_for(control: u16, acl: &[u8], owner: &[u8], expected: &[u8],
    policy: PrivateFilePolicy, directory: bool) -> bool {
    if owner != expected || control & (DACL_PRESENT | DACL_PROTECTED) != (DACL_PRESENT | DACL_PROTECTED)
        || acl.len() < 8 || acl[0] != 2 || u16le(&acl[2..]) as usize != acl.len()
    {
        return false;
    }
    let mut offset = 8;
    let mut own_allow = false;
    for _ in 0..u16le(&acl[4..]) {
        let Some(ace) = acl.get(offset..) else { return false };
        // The installer creates a protected directory with explicit
        // OBJECT_INHERIT | CONTAINER_INHERIT owner/SYSTEM rules. Permit
        // exactly that combination only on directories, never inherited,
        // inherit-only, no-propagate, or on a regular private leaf.
        if ace.len() < 16 || ace[0] != 0
            || !(ace[1] == 0 || (directory && ace[1] == 3)) {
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
            let mask = u32::from_le_bytes(ace[4..8].try_into().unwrap());
            if policy == PrivateFilePolicy::OwnerReadOnly && mask & !FILE_GENERIC_READ != 0 {
                return false;
            }
            own_allow = true;
        } else if sid != SYSTEM_SID {
            return false;
        }
        offset += size;
    }
    own_allow
}

fn verify_descriptor(file: &File, expected: &[u8], policy: PrivateFilePolicy) -> io::Result<()> {
    check_descriptor(file, |control, acl, owner| private_acl_with_policy(control, acl, owner, expected, policy))
}

fn verify_directory_descriptor(file: &File, expected: &[u8]) -> io::Result<()> {
    check_descriptor(file, |control, acl, owner|
        private_acl_for(control, acl, owner, expected, PrivateFilePolicy::OwnerPrivate, true))
}

fn check_descriptor(file: &File, accepts: impl FnOnce(u16, &[u8], &[u8]) -> bool) -> io::Result<()> {
    check_descriptor_for_type(file, 1, accepts) // SE_FILE_OBJECT
}

fn check_descriptor_for_type(file: &File, object_type: u32,
    accepts: impl FnOnce(u16, &[u8], &[u8]) -> bool) -> io::Result<()> {
    let (mut owner, mut dacl, mut descriptor) = (null_mut(), null_mut(), null_mut());
    // OWNER_SECURITY_INFORMATION|DACL_SECURITY_INFORMATION=5.
    let result = unsafe {
        GetSecurityInfo(file.as_raw_handle(), object_type, 5, &mut owner, null_mut(),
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
    if !accepts(control, acl, &owner) {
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
    verify_descriptor(&file, &expected, PrivateFilePolicy::OwnerPrivate)?;
    Ok(file)
}

// ABI structures from winternl.h / winbase.h. No directory/non-directory
// creation-option combination is presumed compatible with OPEN_REPARSE_POINT:
// open type-neutrally, then verify the exact returned handle.
#[repr(C)]
struct UnicodeString { length: u16, max_length: u16, buffer: *mut u16 }
#[repr(C)]
struct ObjectAttributes {
    length: u32, root: Ptr, name: *mut UnicodeString, attributes: u32,
    descriptor: Ptr, qos: Ptr,
}
#[repr(C)]
struct IoStatusBlock { status_or_pointer: usize, information: usize }
#[repr(C)]
struct NativeFileId { volume_serial: u64, file_id: [u8; 16] }
#[repr(C)]
struct StandardInfo {
    allocation: i64, eof: i64, links: u32, delete_pending: u8, directory: u8,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtCreateFile(handle: *mut Ptr, access: u32, object: *mut ObjectAttributes,
        status: *mut IoStatusBlock, allocation: Ptr, attributes: u32, sharing: u32,
        disposition: u32, options: u32, ea_buffer: Ptr, ea_len: u32) -> i32;
    fn RtlNtStatusToDosError(status: i32) -> u32;
}

unsafe fn query_info<T>(file: &File, class: u32) -> io::Result<T> {
    let mut buffer = std::mem::MaybeUninit::<T>::zeroed();
    // Only called with the matching C structure for FileIdInfo/StandardInfo.
    if unsafe { GetFileInformationByHandleEx(file.as_raw_handle(), class,
        buffer.as_mut_ptr().cast(), std::mem::size_of::<T>() as u32) } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { buffer.assume_init() })
}

fn verify_object(file: &File, owner: &[u8], directory: bool, policy: PrivateFilePolicy)
    -> io::Result<FileIdentity>
{
    if unsafe { GetFileType(file.as_raw_handle()) } != 1
        || file.metadata()?.file_attributes() & REPARSE != 0
    {
        return Err(rejected());
    }
    let standard: StandardInfo = unsafe { query_info(file, 1) }?;
    if standard.delete_pending != 0 || (standard.directory != 0) != directory
        || (!directory && standard.links != 1)
    {
        return Err(rejected());
    }
    if directory { verify_directory_descriptor(file, owner)?; }
    else { verify_descriptor(file, owner, policy)?; }
    let id: NativeFileId = unsafe { query_info(file, 18) }?;
    Ok(FileIdentity { volume_serial: id.volume_serial, file_id: id.file_id, links: standard.links })
}

fn relative_read(parent: &File, leaf: &OsStr, directory: bool) -> io::Result<File> {
    let leaf = leaf.to_str().filter(|name| valid_leaf_name(name)).ok_or_else(rejected)?;
    relative_read_component(parent, OsStr::new(leaf), directory, SHARE_READ)
}

// Called only after the leaf has been validated by the fixed bootstrap or
// OS-profile component policy. Never accepts an absolute or multi-part path.
fn relative_read_component(parent: &File, leaf: &OsStr, directory: bool, sharing: u32) -> io::Result<File> {
    let mut name: Vec<u16> = leaf.encode_wide().collect();
    let len = name.len().checked_mul(2).and_then(|n| u16::try_from(n).ok()).ok_or_else(rejected)?;
    let mut unicode = UnicodeString { length: len, max_length: len, buffer: name.as_mut_ptr() };
    let mut object = ObjectAttributes { length: std::mem::size_of::<ObjectAttributes>() as u32,
        root: parent.as_raw_handle(), name: &mut unicode, attributes: 0x40,
        descriptor: null_mut(), qos: null_mut() };
    let mut status = IoStatusBlock { status_or_pointer: 0, information: 0 };
    let mut raw = null_mut();
    // FILE_OPEN=1, FILE_SYNCHRONOUS_IO_NONALERT=0x20, FILE_OPEN_REPARSE_POINT=0x200000.
    // Access includes traverse/list for directory, read_control and synchronize.
    // No create, truncate, write, permission grant, or path reconstruction.
    let access = FILE_GENERIC_READ | if directory { 0x20 } else { 0 }; // FILE_TRAVERSE
    let result = unsafe { NtCreateFile(&mut raw, access, &mut object, &mut status,
        null_mut(), 0, sharing, 1, 0x20 | OPEN_REPARSE_POINT, null_mut(), 0) };
    // NtCreateFile is synchronous here; do not treat STATUS_PENDING or an
    // informational return as a completed handle.
    if result != 0 || raw.is_null() || raw as isize == -1 {
        if !raw.is_null() && raw as isize != -1 {
            drop(unsafe { OwnedHandle::from_raw_handle(raw) });
        }
        return Err(io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(result) } as i32));
    }
    Ok(unsafe { File::from_raw_handle(raw) })
}

impl PrivateDir {
    /// The caller must establish the intended local anchor independently. An
    /// already-open directory handle alone does not prove which root was meant.
    /// No arbitrary path-based constructor is supplied.
    pub(crate) fn from_preverified_anchor(file: File) -> io::Result<Self> {
        let owner = current_user()?;
        let identity = verify_object(&file, &owner, true, PrivateFilePolicy::OwnerPrivate)?;
        Ok(Self { file, identity, owner })
    }

    pub(crate) fn identity(&self) -> FileIdentity { self.identity }

    pub(crate) fn open_dir(&self, leaf: &OsStr) -> io::Result<Self> {
        let file = relative_read(&self.file, leaf, true)?;
        let identity = verify_object(&file, &self.owner, true, PrivateFilePolicy::OwnerPrivate)?;
        if identity.volume_serial != self.identity.volume_serial { return Err(rejected()); }
        Ok(Self { file, identity, owner: self.owner.clone() })
    }

    /// Reverify a retained native file handle against the pinned directory's
    /// current owner and volume. This does not prove a name; compare the
    /// result with the independently opened root-relative named file.
    pub(crate) fn verify_open_file(&self, file: &File, policy: PrivateFilePolicy)
        -> io::Result<FileIdentity>
    {
        if verify_object(&self.file, &self.owner, true, PrivateFilePolicy::OwnerPrivate)? != self.identity {
            return Err(rejected());
        }
        let identity = verify_object(file, &self.owner, false, policy)?;
        if identity.volume_serial != self.identity.volume_serial { return Err(rejected()); }
        Ok(identity)
    }

    pub(crate) fn open_file(&self, leaf: &OsStr, policy: PrivateFilePolicy)
        -> io::Result<PrivateFile>
    {
        let file = relative_read(&self.file, leaf, false)?;
        let identity = verify_object(&file, &self.owner, false, policy)?;
        if identity.volume_serial != self.identity.volume_serial { return Err(rejected()); }
        Ok(PrivateFile { file, identity })
    }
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
    fn read_only_owner_rejects_write_rights() {
        let mut own = acl(&[SYSTEM_SID],0,0);
        own[12..16].copy_from_slice(&FILE_GENERIC_READ.to_le_bytes());
        assert!(private_acl_with_policy(PROTECTED,&own,SYSTEM_SID,SYSTEM_SID,PrivateFilePolicy::OwnerReadOnly));
        own[12..16].copy_from_slice(&(FILE_GENERIC_READ | 2).to_le_bytes());
        assert!(!private_acl_with_policy(PROTECTED,&own,SYSTEM_SID,SYSTEM_SID,PrivateFilePolicy::OwnerReadOnly));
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
        fn CreateDirectoryW(name: *const u16, security: *const SecurityAttributes) -> i32;
        fn CreateFileW(name: *const u16, access: u32, share: u32, security: *const SecurityAttributes,
            creation: u32, attributes: u32, template: Ptr) -> Ptr;
    }
    #[repr(C)]
    struct SecurityAttributes { length: u32, descriptor: Ptr, inherit: i32 }
    fn wide(s: &OsStr) -> Vec<u16> { s.encode_wide().chain([0]).collect() }

    fn private_descriptor() -> Local {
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
        Local(NonNull::new(ptr).unwrap())
    }

    fn attrs(descriptor: &Local) -> SecurityAttributes {
        SecurityAttributes { length: std::mem::size_of::<SecurityAttributes>() as u32,
            descriptor: descriptor.0.as_ptr(), inherit: 0 }
    }

    #[test]
    fn native_private_empty_fixture_can_be_opened_without_reopening() {
        let descriptor = private_descriptor();
        let name = std::env::temp_dir().join(format!("herder-private-leaf-{}-{}.tmp",
            std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let path = wide(name.as_os_str());
        let attrs = attrs(&descriptor);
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

    #[test]
    fn native_relative_tree_returns_stable_identity_and_rejects_aliases() {
        let descriptor = private_descriptor();
        let attrs = attrs(&descriptor);
        let root = std::env::temp_dir().join(format!("herder-private-tree-{}-{}",
            std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let nested = root.join("nested");
        let leaf = nested.join("record.json");
        // Cleanup only newly created fixture paths, even if assertions fail.
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
        }
        let root_name = wide(root.as_os_str());
        assert_ne!(unsafe { CreateDirectoryW(root_name.as_ptr(), &attrs) },0);
        let _cleanup = Cleanup(root.clone());
        let nested_name = wide(nested.as_os_str());
        assert_ne!(unsafe { CreateDirectoryW(nested_name.as_ptr(), &attrs) },0);
        let leaf_name = wide(leaf.as_os_str());
        let raw = unsafe { CreateFileW(leaf_name.as_ptr(),0x80000000,SHARE_READ,&attrs,1,0x80,null_mut()) };
        assert_ne!(raw as isize,-1,"{}",io::Error::last_os_error());
        drop(unsafe { File::from_raw_handle(raw) });

        // Fixture created above at the intended path; production anchor is separate.
        let root_handle = OpenOptions::new().access_mode(FILE_GENERIC_READ | 0x20)
            .share_mode(SHARE_READ).custom_flags(OPEN_REPARSE_POINT | 0x02000000)
            .open(&root).unwrap();
        let anchor = PrivateDir::from_preverified_anchor(root_handle).unwrap();
        let child = anchor.open_dir(OsStr::new("nested")).unwrap();
        let a = child.open_file(OsStr::new("record.json"),PrivateFilePolicy::OwnerPrivate).unwrap();
        let b = child.open_file(OsStr::new("record.json"),PrivateFilePolicy::OwnerPrivate).unwrap();
        assert_eq!(a.identity,b.identity);
        assert_eq!(a.identity.volume_serial,anchor.identity().volume_serial);
        assert_eq!(a.identity.links,1);
        assert_eq!(a.file.metadata().unwrap().len(),0);
        assert!(anchor.open_dir(OsStr::new("..")).is_err());
        assert!(anchor.open_file(OsStr::new("nested"),PrivateFilePolicy::OwnerPrivate).is_err());
        assert!(child.open_dir(OsStr::new("record.json")).is_err());
        assert!(child.open_file(OsStr::new("record.json"),PrivateFilePolicy::OwnerReadOnly).is_err());
        drop((a,b,child,anchor));

        // An actual NTFS junction is a reparse point even when it targets
        // another directory owned by the same user within this fixture.
        let junction = root.join("redirect");
        let cmd = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32").join("cmd.exe");
        let created = std::process::Command::new(cmd).args(["/D","/C","mklink","/J"])
            .arg(&junction).arg(&nested).status().unwrap();
        assert!(created.success(), "native junction fixture unavailable");
        let root_handle = OpenOptions::new().access_mode(FILE_GENERIC_READ | 0x20)
            .share_mode(SHARE_READ).custom_flags(OPEN_REPARSE_POINT | 0x02000000)
            .open(&root).unwrap();
        let anchor = PrivateDir::from_preverified_anchor(root_handle).unwrap();
        let rejected_junction = anchor.open_dir(OsStr::new("redirect")).is_err();
        drop(anchor);
        std::fs::remove_dir(&junction).unwrap(); // remove the junction, not its target
        assert!(rejected_junction, "no-follow relative open accepted a junction");
        assert!(nested.is_dir());

        // Two names for the same file are not accepted as a private leaf.
        let alias = nested.join("alias.json");
        std::fs::hard_link(&leaf,&alias).unwrap();
        let root_handle = OpenOptions::new().access_mode(FILE_GENERIC_READ | 0x20)
            .share_mode(SHARE_READ).custom_flags(OPEN_REPARSE_POINT | 0x02000000)
            .open(&root).unwrap();
        let anchor = PrivateDir::from_preverified_anchor(root_handle).unwrap();
        let child = anchor.open_dir(OsStr::new("nested")).unwrap();
        assert!(child.open_file(OsStr::new("record.json"),PrivateFilePolicy::OwnerPrivate).is_err());
        assert!(child.open_file(OsStr::new("alias.json"),PrivateFilePolicy::OwnerPrivate).is_err());
    }

}
