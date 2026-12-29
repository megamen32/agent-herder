//! Mutating private store prerequisite. Only an already verified PrivateDir
//! can create a guarded store. No arbitrary path operations, ACL repair, or
//! replacement of an existing target. Native tests only until root proof.
use super::*;
use std::io::{Read, Seek, SeekFrom, Write};
use serde::{Deserialize, Serialize};

const FILE_GENERIC_WRITE: u32 = 0x00120116;
const DELETE: u32 = 0x00010000;
const SHARE_WRITE: u32 = 2;
const FILE_OPEN: u32 = 1;
const FILE_OPEN_IF: u32 = 3;
const FILE_CREATE: u32 = 2;
const FILE_OPENED: usize = 1;
const FILE_CREATED: usize = 2;

#[link(name = "advapi32")]
unsafe extern "system" {
    fn ConvertSidToStringSidW(sid: Ptr, text: *mut *mut u16) -> i32;
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        text: *const u16, revision: u32, descriptor: *mut Ptr, size: *mut u32
    ) -> i32;
}
#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtSetInformationFile(file: Ptr, status: *mut IoStatusBlock, value: Ptr,
        size: u32, class: u32) -> i32;
}

// A descriptor passed to the OS only while creating a new file, rather than
// exposing data under inherited permissions and fixing them afterwards.
fn owner_descriptor(owner: &[u8]) -> io::Result<Local> {
    owner_descriptor_for(owner,false)
}

fn owner_descriptor_for(owner: &[u8], directory:bool) -> io::Result<Local> {
    let mut string = null_mut();
    let mut sid = vec![0u32; owner.len().div_ceil(std::mem::size_of::<u32>())];
    // SID buffer has native DWORD alignment, even when caller stores bytes.
    unsafe { std::ptr::copy_nonoverlapping(owner.as_ptr(),sid.as_mut_ptr().cast::<u8>(),owner.len()); }
    if unsafe { ConvertSidToStringSidW(sid.as_mut_ptr().cast(), &mut string) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let text = Local(NonNull::new(string.cast()).ok_or_else(rejected)?);
    let mut length = 0;
    while unsafe { *string.add(length) } != 0 { length += 1; }
    let sid = String::from_utf16(unsafe { std::slice::from_raw_parts(string,length) })
        .map_err(|_|rejected())?;
    drop(text);
    // Match the installer DACL for directories. Files are created with
    // an explicit protected leaf descriptor, never inherited ACEs.
    let descriptor=if directory { format!("O:{sid}D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)") }
        else { format!("O:{sid}D:P(A;;FA;;;{sid})") };
    let sddl: Vec<u16> = OsStr::new(&descriptor).encode_wide().chain([0]).collect();
    let mut raw = null_mut();
    if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(),1,&mut raw,null_mut()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Local(NonNull::new(raw).ok_or_else(rejected)?))
}

/// Reuse the exact current-token owner-only descriptor for a newly created
/// private kernel object that accepts SECURITY_ATTRIBUTES (such as a local
/// named pipe). The descriptor and attributes live only for this call.
/// No existing object ACL is mutated and the original handle is not inheritable.
pub(crate) fn with_owner_private_security_attributes<T>(
    create: impl FnOnce(*const c_void) -> io::Result<T>,
) -> io::Result<T> {
    #[repr(C)]
    struct SecurityAttributes { length: u32, descriptor: Ptr, inherit: i32 }
    let descriptor = owner_descriptor(&current_user()?)?;
    let attributes = SecurityAttributes {
        length: std::mem::size_of::<SecurityAttributes>() as u32,
        descriptor: descriptor.0.as_ptr(), inherit: 0,
    };
    create((&attributes as *const SecurityAttributes).cast())
}

fn verify_owner_only(file: &File, object_type: u32) -> io::Result<()> {
    let expected=current_user()?;
    check_descriptor_for_type(file,object_type,|control,acl,owner| {
        // The freshly created owner-only descriptor must not contain even an
        // additional trusted system ACE. Reuse the proven owner/ACL parser.
        acl.len()>=8 && u16le(&acl[4..])==1 &&
            private_acl_with_policy(control,acl,owner,&expected,PrivateFilePolicy::OwnerPrivate)
    })
}

/// Verify owner-only descriptor of a retained file/directory handle.
pub(crate) fn verify_owner_private_descriptor(file:&File)->io::Result<()> {
    verify_owner_only(file,1) // SE_FILE_OBJECT
}
/// Verify owner-only descriptor of a retained local kernel pipe handle.
/// GetSecurityInfo supports all SE_KERNEL_OBJECT types including local pipes.
pub(crate) fn verify_owner_private_pipe(file:&File)->io::Result<()> {
    verify_owner_only(file,6) // SE_KERNEL_OBJECT
}

fn same_object(a: FileIdentity,b: FileIdentity) -> bool {
    a.volume_serial==b.volume_serial && a.file_id==b.file_id
}

fn verify_root(dir:&PrivateDir) -> io::Result<()> {
    if current_user()? != dir.owner { return Err(rejected()); }
    let actual=verify_object(&dir.file,&dir.owner,true,PrivateFilePolicy::OwnerPrivate)?;
    if !same_object(actual,dir.identity) { return Err(rejected()); }
    Ok(())
}

fn checked_name(name:&OsStr) -> io::Result<&str> {
    name.to_str().filter(|v|valid_leaf_name(v)).ok_or_else(rejected)
}

fn open_write(dir:&PrivateDir,leaf:&OsStr,sharing:u32,disposition:u32,delete_right:bool)
    -> io::Result<PrivateFile>
{
    verify_root(dir)?;
    let checked=checked_name(leaf)?;
    let mut name:Vec<u16>=OsStr::new(checked).encode_wide().collect();
    let len=name.len().checked_mul(2).and_then(|v|u16::try_from(v).ok()).ok_or_else(rejected)?;
    let mut unicode=UnicodeString{length:len,max_length:len,buffer:name.as_mut_ptr()};
    let security=owner_descriptor(&dir.owner)?;
    let mut object=ObjectAttributes{
        length:std::mem::size_of::<ObjectAttributes>() as u32,root:dir.file.as_raw_handle(),
        name:&mut unicode,attributes:0x40,descriptor:security.0.as_ptr(),qos:null_mut()
    };
    let mut status=IoStatusBlock{status_or_pointer:0,information:0};
    let mut raw=null_mut();
    let access=FILE_GENERIC_READ|FILE_GENERIC_WRITE|(if delete_right{DELETE}else{0});
    // OPEN_REPARSE_POINT and type-neutral synchronous open. OPEN_IF never
    // truncates/replaces, CREATE fails if any target exists. Descriptor is
    // ignored by the OS on an existing object, so verify it before any write.
    let result=unsafe{NtCreateFile(&mut raw,access,&mut object,&mut status,null_mut(),0x80,
        sharing,disposition,0x20|OPEN_REPARSE_POINT,null_mut(),0)};
    if result!=0||raw.is_null()||raw as isize == -1{
        if !raw.is_null() && raw as isize != -1 { drop(unsafe{OwnedHandle::from_raw_handle(raw)}); }
        return Err(io::Error::from_raw_os_error(unsafe{RtlNtStatusToDosError(result)} as i32));
    }
    let file=unsafe{File::from_raw_handle(raw)};
    if !matches!(status.information,FILE_CREATED|FILE_OPENED)
        || (disposition==FILE_CREATE && status.information!=FILE_CREATED)
        || (disposition==FILE_OPEN && status.information!=FILE_OPENED) { return Err(rejected()); }
    let identity=verify_object(&file,&dir.owner,false,PrivateFilePolicy::OwnerPrivate)?;
    if identity.volume_serial!=dir.identity.volume_serial { return Err(rejected()); }
    Ok(PrivateFile{file,identity})
}

/// Stable sidecar remains named; two independently opened handles compete for
/// the same native exclusive lock, and neither shares delete access. No unlink
/// on drop (which would permit a second independent lock inode/file ID).
pub(crate) struct PrivateStoreLock<'a> {
    dir:&'a PrivateDir,
    held:PrivateFile,
    name:String,
}

/// Successful rename is distinguished from unavailable verification afterwards.
/// Never automatically reissue a publication after either of these outcomes.
#[derive(Debug)]
pub(crate) enum PublishOutcome {
    Verified(FileIdentity),
    RenamedReadbackUnavailable{expected:FileIdentity,error:io::Error},
}

// Directory identities need the full Windows native file ID. A POSIX inode
// marker cannot be adopted or silently narrowed to 64 bits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectoryBinding {
    version: u8,
    storage_id: String,
    child: String,
    volume_serial: u64,
    root_file_id: [u8; 16],
    directory_file_id: [u8; 16],
}

fn directory_binding(root: FileIdentity, child: FileIdentity, name: &str, storage_id: &str)
    -> io::Result<DirectoryBinding>
{
    if storage_id.is_empty() || storage_id.len() > 4096 ||
        storage_id.chars().any(char::is_control) || root.volume_serial != child.volume_serial {
        return Err(rejected());
    }
    Ok(DirectoryBinding {
        version: 2, storage_id: storage_id.into(), child: name.into(),
        volume_serial: root.volume_serial, root_file_id: root.file_id,
        directory_file_id: child.file_id,
    })
}

impl PrivateDir {
    /// The authority gate is provisioned and bound before runtime. Unlike a
    /// general store sidecar, it may never be recreated when missing. The
    /// caller supplies the trusted persisted full native identity, not a path
    /// or client-supplied identifier. Retain the same checked locked handle.
    pub(crate) fn try_lock_existing(&self, lock_leaf: &OsStr, expected: FileIdentity)
        -> io::Result<PrivateStoreLock<'_>>
    {
        let name = checked_name(lock_leaf)?.to_owned();
        let held = open_write(self, lock_leaf, SHARE_READ | SHARE_WRITE, FILE_OPEN, false)?;
        if !same_object(held.identity, expected) { return Err(rejected()); }
        held.file.try_lock().map_err(io::Error::from)?;
        let locked = verify_object(&held.file, &self.owner, false, PrivateFilePolicy::OwnerPrivate)?;
        if !same_object(locked, expected) { return Err(rejected()); }
        Ok(PrivateStoreLock { dir: self, held, name })
    }

    pub(crate) fn try_lock_store(&self,lock_leaf:&OsStr)->io::Result<PrivateStoreLock<'_>>{
        let name=checked_name(lock_leaf)?.to_owned();
        let held=open_write(self,lock_leaf,SHARE_READ|SHARE_WRITE,FILE_OPEN_IF,false)?;
        held.file.try_lock().map_err(io::Error::from)?;
        Ok(PrivateStoreLock{dir:self,held,name})
    }
}

impl PrivateStoreLock<'_> {
    pub(crate) fn lock_identity(&self)->FileIdentity { self.held.identity }

    /// Provision only a previously absent direct child of this checked root.
    /// FILE_CREATE, never OPEN_IF, means a reparse/collision cannot be adopted.
    /// The directory create uses FILE_DIRECTORY_FILE (not OPEN_REPARSE_POINT,
    /// which is not a compatible create option) and explicit private DACL.
    pub(crate) fn create_fresh_child(&self, leaf: &OsStr) -> io::Result<PrivateDir> {
        self.check(leaf)?;
        let name = checked_name(leaf)?;
        let mut wide: Vec<u16> = OsStr::new(name).encode_wide().collect();
        let len = wide.len().checked_mul(2).and_then(|n|u16::try_from(n).ok()).ok_or_else(rejected)?;
        let mut unicode = UnicodeString { length: len, max_length: len, buffer: wide.as_mut_ptr() };
        let security = owner_descriptor_for(&self.dir.owner, true)?;
        let mut object = ObjectAttributes { length: std::mem::size_of::<ObjectAttributes>() as u32,
            root: self.dir.file.as_raw_handle(), name: &mut unicode, attributes: 0x40,
            descriptor: security.0.as_ptr(), qos: null_mut() };
        let mut status = IoStatusBlock { status_or_pointer: 0, information: 0 };
        let mut raw = null_mut();
        let result = unsafe { NtCreateFile(&mut raw, FILE_GENERIC_READ | 0x20, &mut object,
            &mut status, null_mut(), 0, SHARE_READ, FILE_CREATE, 0x1 | 0x20, null_mut(), 0) };
        if result != 0 || raw.is_null() || raw as isize == -1 {
            if !raw.is_null() && raw as isize != -1 { drop(unsafe{OwnedHandle::from_raw_handle(raw)}); }
            return Err(io::Error::from_raw_os_error(unsafe{RtlNtStatusToDosError(result)} as i32));
        }
        let file = unsafe { File::from_raw_handle(raw) };
        if status.information != FILE_CREATED { return Err(rejected()); }
        let identity = verify_object(&file, &self.dir.owner, true, PrivateFilePolicy::OwnerPrivate)?;
        if identity.volume_serial != self.dir.identity.volume_serial { return Err(rejected()); }
        self.check(leaf)?;
        Ok(PrivateDir {file, identity, owner: self.dir.owner.clone()})
    }

    /// Bind the exact newly provisioned directory; no adoption or overwrite.
    pub(crate) fn publish_child_marker(&self, child: &PrivateDir, leaf: &OsStr,
        stage: &OsStr, marker: &OsStr, storage_id: &str) -> io::Result<PublishOutcome>
    {
        self.check(leaf)?;
        let actual = self.dir.open_dir(leaf)?;
        if !same_object(actual.identity, child.identity) { return Err(rejected()); }
        let binding = directory_binding(self.dir.identity, actual.identity, checked_name(leaf)?, storage_id)?;
        let bytes = serde_json::to_vec(&binding).map_err(io::Error::other)?;
        self.publish_new(stage, marker, &bytes)
    }

    fn check(&self,leaf:&OsStr)->io::Result<()>{
        verify_root(self.dir)?;
        if checked_name(leaf)?.eq_ignore_ascii_case(&self.name) { return Err(rejected()); }
        let lock=verify_object(&self.held.file,&self.dir.owner,false,PrivateFilePolicy::OwnerPrivate)?;
        if !same_object(lock,self.held.identity) { return Err(rejected()); }
        Ok(())
    }

    /// Read a protected root leaf under this exact retained store lock. This
    /// allows verification of the canonical storage.json without accepting
    /// an independently supplied root path or an unrelated directory handle.
    pub(crate) fn open_root_file(&self, leaf:&OsStr) -> io::Result<PrivateFile> {
        self.check(leaf)?;
        let file = self.dir.open_file(leaf,PrivateFilePolicy::OwnerPrivate)?;
        self.check(leaf)?;
        Ok(file)
    }

    /// Pin the exact existing SQLite file while the checked gate is held.
    /// The pin is read-only and permits SQLite's writer handle, not deletion
    /// or rename. No creation, fallback path, or permission repair.
    pub(crate) fn pin_existing_sqlite(&self, leaf: &OsStr, expected: FileIdentity)
        -> io::Result<PrivateFile>
    {
        self.check(leaf)?;
        let leaf = checked_name(leaf)?;
        let file = relative_read_component(&self.dir.file, OsStr::new(leaf), false,
            SHARE_READ | SHARE_WRITE)?;
        let identity = self.dir.verify_open_file(&file, PrivateFilePolicy::OwnerPrivate)?;
        if identity != expected { return Err(rejected()); }
        self.check(OsStr::new(leaf))?;
        Ok(PrivateFile { file, identity })
    }

    /// The caller must choose one stable lock name per store and supply
    /// record framing/idempotence. A failed write may have appended a prefix;
    /// do not blindly retry it. No alternate path or write fallback.
    /// Read an existing protected marker under the same pinned root and lock.
    /// Absence, corruption or mismatch never adopts an existing directory.
    /// The returned child is opened root-relative and retains its native handle.
    pub(crate) fn open_marked_child(&self, leaf: &OsStr, marker_leaf: &OsStr, storage_id: &str)
        -> io::Result<PrivateDir>
    {
        self.check(leaf)?;
        self.check(marker_leaf)?;
        let child_name = checked_name(leaf)?;
        directory_binding(self.dir.identity, self.dir.identity, child_name, storage_id)?;
        if child_name.eq_ignore_ascii_case(checked_name(marker_leaf)?) { return Err(rejected()); }
        let mut marker = self.dir.open_file(marker_leaf, PrivateFilePolicy::OwnerPrivate)?;
        let size = marker.file.metadata()?.len();
        if size > 32768 { return Err(rejected()); }
        let mut bytes = Vec::new();
        Read::by_ref(&mut marker.file).take(32769).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != size || marker.file.metadata()?.len() != size { return Err(rejected()); }
        let stored: DirectoryBinding = serde_json::from_slice(&bytes).map_err(|_| rejected())?;
        let child = self.dir.open_dir(leaf)?;
        let actual = directory_binding(self.dir.identity, child.identity, child_name, storage_id)?;
        let named = self.dir.open_file(marker_leaf, PrivateFilePolicy::OwnerPrivate)?;
        if actual != stored || !same_object(marker.identity, named.identity) { return Err(rejected()); }
        self.check(leaf)?;
        Ok(child)
    }

    /// Read/decide/append on the same checked native file handle, under the
    /// sidecar lock. Existing handles deny competing write/delete opens. No
    /// read followed by an unpinned reopen; no topic creation on a no-op.
    fn transact_append<R>(&self, leaf: &OsStr, limit: usize,
        mut decide: impl FnMut(&[u8]) -> (R, Option<Vec<u8>>))
        -> io::Result<AppendOutcome<R>>
    {
        self.check(leaf)?;
        let (mut target, before, result, record) = match open_write(
            self.dir, leaf, SHARE_READ, FILE_OPEN, false
        ) {
            Ok(mut file) => {
                let old = bounded_contents(&mut file.file, limit)?;
                let (result, record) = decide(&old);
                let Some(record) = record else { return Ok(AppendOutcome::Unchanged(result)); };
                (file, old, result, record)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let (result, record) = decide(&[]);
                let Some(record) = record else { return Ok(AppendOutcome::Unchanged(result)); };
                if record.len() > limit { return Err(rejected()); }
                // A racing create is a refusal before our append. Never replay
                // the old decision against a different newly created file.
                let file = open_write(self.dir, leaf, SHARE_READ, FILE_CREATE, false)?;
                if file.file.metadata()?.len() != 0 { return Err(rejected()); }
                (file, Vec::new(), result, record)
            }
            Err(error) => return Err(error),
        };
        let expected_len = before.len().checked_add(record.len()).filter(|len| *len <= limit)
            .ok_or_else(rejected)?;
        self.check(leaf)?;
        if target.file.seek(SeekFrom::End(0))? != before.len() as u64 { return Err(rejected()); }
        // Even an error from write_all can occur after part or all of the
        // record is visible; prove the actual bytes instead of blindly replaying.
        let write = target.file.write_all(&record);
        let flush = target.file.sync_all();
        let readback = (|| {
            let actual = bounded_contents(&mut target.file, limit)?;
            let identity = verify_object(&target.file, &self.dir.owner, false, PrivateFilePolicy::OwnerPrivate)?;
            if !same_object(identity, target.identity) || actual.len() != expected_len ||
                actual.get(..before.len()) != Some(before.as_slice()) ||
                actual.get(before.len()..) != Some(record.as_slice())
            { return Err(rejected()); }
            self.check(leaf)
        })();
        match (write, flush, readback) {
            (_, Ok(()), Ok(())) => Ok(AppendOutcome::AppendVerified(result)),
            (write, flush, readback) => Ok(AppendOutcome::AppendUnconfirmed {
                result, error: readback.err().or_else(|| flush.err()).or_else(|| write.err()).unwrap_or_else(rejected),
            }),
        }
    }

    pub(crate) fn append_record(&self,leaf:&OsStr,record:&[u8])->io::Result<FileIdentity>{
        self.check(leaf)?;
        let mut target=open_write(self.dir,leaf,SHARE_READ,FILE_OPEN_IF,false)?;
        // Same handle, share denies competing writers/delete. Lock protects
        // cooperative store operations. Explicit seek avoids truncation.
        target.file.seek(SeekFrom::End(0))?;
        target.file.write_all(record)?;
        target.file.sync_all()?;
        Ok(target.identity)
    }

    /// Stage exclusively, flush, then atomically rename the exact checked
    /// source handle to an absent sibling. No replace-existing flag; collision
    /// leaves target untouched and stage named for caller recovery.
    /// No claim of power-loss durability or POSIX directory-fsync equivalence.
    pub(crate) fn publish_new(&self,stage:&OsStr,target:&OsStr,bytes:&[u8])->io::Result<PublishOutcome>{
        self.publish_new_with_identity(stage, target, |_| Ok(bytes))
    }

    /// Generate fresh content referencing the very file ID that will survive
    /// no-replace publication (e.g. an embedded SQLite authority binding).
    pub(crate) fn publish_new_with_identity<B: AsRef<[u8]>>(&self, stage:&OsStr, target:&OsStr,
        generate: impl FnOnce(FileIdentity)->io::Result<B>) -> io::Result<PublishOutcome>
    {
        self.check(stage)?;
        self.check(target)?;
        if checked_name(stage)?.eq_ignore_ascii_case(checked_name(target)?) { return Err(rejected()); }
        let mut file=open_write(self.dir,stage,SHARE_READ,FILE_CREATE,true)?;
        let bytes = generate(file.identity)?;
        file.file.write_all(bytes.as_ref())?;
        file.file.sync_all()?;
        let source=verify_object(&file.file,&self.dir.owner,false,PrivateFilePolicy::OwnerPrivate)?;
        if !same_object(source,file.identity) { return Err(rejected()); }
        rename_no_replace(&file.file,target)?;
        drop(file);
        // Re-open with the same pinned parent and compare authoritative native
        // identity, not display path or content length. Never conceal an
        // acknowledged rename if this verification fails.
        match self.dir.open_file(target,PrivateFilePolicy::OwnerPrivate) {
            Ok(actual) if same_object(source,actual.identity) => Ok(PublishOutcome::Verified(actual.identity)),
            Ok(_) => Ok(PublishOutcome::RenamedReadbackUnavailable{expected:source,error:rejected()}),
            Err(error) => Ok(PublishOutcome::RenamedReadbackUnavailable{expected:source,error}),
        }
    }
}

fn bounded_contents(file: &mut File, limit: usize) -> io::Result<Vec<u8>> {
    let size = file.metadata()?.len();
    let limit = u64::try_from(limit).map_err(|_| rejected())?;
    if size > limit { return Err(rejected()); }
    file.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::new();
    Read::by_ref(file).take(limit.checked_add(1).ok_or_else(rejected)?).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != size || file.metadata()?.len() != size { return Err(rejected()); }
    Ok(bytes)
}

/// A post-write readback failure is not the same as refusal before append.
/// Callers must not use the tentative result or retry the old decision blindly.
pub(crate) enum AppendOutcome<R> {
    Unchanged(R),
    AppendVerified(R),
    AppendUnconfirmed { result: R, error: io::Error },
}

#[path = "../application/coordination/channel_records.rs"]
mod channel_records;
const MAX_TOPIC_BYTES: usize = 16 * 1024 * 1024;

/// ChannelStore's native record seam, for an installer-provisioned and marked
/// root-relative topics directory only. The caller supplies the real pure fold
/// and decision. No listing, secret creation, arbitrary path or authority API.
pub(crate) struct WindowsTopicRecords<'a> {
    root: &'a PrivateDir,
    storage_id: &'a str,
}
impl<'a> WindowsTopicRecords<'a> {
    pub(crate) fn new(root: &'a PrivateDir, storage_id: &'a str) -> Self {
        Self { root, storage_id }
    }
    pub(crate) fn transact<R>(&self, topic: &str,
        mut decide: impl FnMut(&str) -> (R, Option<String>))
        -> io::Result<AppendOutcome<R>>
    {
        if !channel_records::valid_topic(topic) { return Err(rejected()); }
        let record = format!("{topic}.jsonl");
        let lock = format!("{topic}.lock");
        // Hold the root verification lock throughout operation. No adoption of
        // missing/mismatched marker, even for empty reads.
        let root_guard = self.root.try_lock_store(OsStr::new("channels.lock"))?;
        let topics = root_guard.open_marked_child(OsStr::new("topics"), OsStr::new("topics.json"), self.storage_id)?;
        let topic_guard = topics.try_lock_store(OsStr::new(&lock))?;
        topic_guard.transact_append(OsStr::new(&record), MAX_TOPIC_BYTES, |bytes| {
            let content = String::from_utf8_lossy(bytes);
            let (result, line) = decide(&content);
            (result, line.map(|line| channel_records::append_bytes(&content, &line)))
        })
    }

    pub(crate) fn read(&self, topic: &str) -> io::Result<String> {
        match self.transact(topic, |content| (content.to_owned(), None))? {
            AppendOutcome::Unchanged(content) => Ok(content),
            _ => Err(rejected()),
        }
    }
}

#[repr(C)]
struct RenameInfo {
    flags:u32, // ReplaceIfExists union: zero means never replace
    root:Ptr,
    name_len:u32,
    name:[u16;1],
}

// This source file is exclusively created via the retained checked root
// above and its handle is kept with no DELETE sharing. Native same-directory
// rename uses that exact file object's parent (no absolute/relative path
// reopen), and accepts only a validated single-component target.
fn rename_no_replace(file:&File,target:&OsStr)->io::Result<()>{
    let checked=checked_name(target)?;
    let name:Vec<u16>=OsStr::new(checked).encode_wide().collect();
    let bytes=name.len().checked_mul(2).ok_or_else(rejected)?;
    let offset=std::mem::offset_of!(RenameInfo,name);
    // Native FILE_RENAME_INFORMATION contract requires at least sizeof
    // structure plus the UTF-16 filename bytes, not just offset+bytes.
    let size=std::mem::size_of::<RenameInfo>().checked_add(bytes).ok_or_else(rejected)?;
    let size_u32=u32::try_from(size).map_err(|_|rejected())?;
    // Naturally aligned zeroed FILE_RENAME_INFORMATION with room beyond
    // the counted filename. RootDirectory=NULL is the documented native
    // same-directory form; flags remain zero (never replace or copy).
    let mut storage=vec![0usize;size.div_ceil(std::mem::size_of::<usize>())];
    let info=storage.as_mut_ptr().cast::<RenameInfo>();
    unsafe{
        (*info).root=null_mut();
        (*info).name_len=u32::try_from(bytes).map_err(|_|rejected())?;
        std::ptr::copy_nonoverlapping(name.as_ptr(),storage.as_mut_ptr().cast::<u8>().add(offset).cast::<u16>(),name.len());
    }
    // FileRenameInformation=10; source opens with DELETE and synchronous
    // I/O. Report actual native failure; no Win32 or path rename fallback.
    let mut status=IoStatusBlock{status_or_pointer:0,information:0};
    let result=unsafe{NtSetInformationFile(file.as_raw_handle(),&mut status,
        storage.as_mut_ptr().cast(),size_u32,10)};
    if result!=0 {
        return Err(io::Error::from_raw_os_error(unsafe{RtlNtStatusToDosError(result)} as i32));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests{
    use super::*;
    use std::{io::Read,path::PathBuf};
    #[repr(C)]
    struct SecurityAttributes{ length:u32,descriptor:Ptr,inherit:i32 }
    #[link(name="kernel32")]
    unsafe extern "system" {
        fn CreateDirectoryW(name:*const u16,security:*const SecurityAttributes)->i32;
    }
    fn create_private_directory(path:&Path){
        let descriptor=owner_descriptor_for(&current_user().unwrap(),true).unwrap();
        let attrs=SecurityAttributes{length:std::mem::size_of::<SecurityAttributes>() as u32,
            descriptor:descriptor.0.as_ptr(),inherit:0};
        let name:Vec<u16>=path.as_os_str().encode_wide().chain([0]).collect();
        assert_ne!(unsafe{CreateDirectoryW(name.as_ptr(),&attrs)},0,"{}",io::Error::last_os_error());
    }
    // Windows SystemTime has coarser native resolution than parallel test
    // starts. PID + time alone collided in the hosted witness (WinError183).
    fn fixture_name(tick:u128)->String{
        use std::sync::atomic::{AtomicU64,Ordering};
        static NEXT:AtomicU64=AtomicU64::new(0);
        format!("herder-private-write-{}-{}-{}",std::process::id(),tick,NEXT.fetch_add(1,Ordering::Relaxed))
    }
    struct Fixture(PathBuf);
    impl Fixture {
        fn new()->Self{
            let tick=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let path=std::env::temp_dir().join(fixture_name(tick));
            create_private_directory(&path);Self(path)
        }
        fn anchor(&self)->PrivateDir{
            let file=OpenOptions::new().access_mode(FILE_GENERIC_READ|0x20).share_mode(SHARE_READ)
                .custom_flags(OPEN_REPARSE_POINT|0x02000000).open(&self.0).unwrap();
            PrivateDir::from_preverified_anchor(file).unwrap()
        }
    }
    impl Drop for Fixture{fn drop(&mut self){let _=std::fs::remove_dir_all(&self.0);}}
    fn read(dir:&PrivateDir,leaf:&str)->Vec<u8>{
        let mut file=dir.open_file(OsStr::new(leaf),PrivateFilePolicy::OwnerPrivate).unwrap().file;
        let mut bytes=Vec::new();file.read_to_end(&mut bytes).unwrap();bytes
    }
    #[test]
    fn parallel_fixtures_at_the_same_clock_tick_have_distinct_names(){
        let a=std::thread::spawn(||fixture_name(1));
        let b=std::thread::spawn(||fixture_name(1));
        assert_ne!(a.join().unwrap(),b.join().unwrap());
    }
    #[test]
    fn directory_inheritance_allowlist_does_not_weaken_private_leaf(){
        const WORLD:&[u8]=&[1,1,0,0,0,0,0,1,0,0,0,0];
        let acl=|flags:u8,sid:&[u8]| {
            let size=8+sid.len();
            let mut out=vec![2,0,(8+size) as u8,0,1,0,0,0,0,flags,size as u8,0];
            out.extend_from_slice(&FILE_GENERIC_READ.to_le_bytes());out.extend_from_slice(sid);out
        };
        let protected=DACL_PRESENT|DACL_PROTECTED;
        let allow=acl(3,SYSTEM_SID);
        assert!(private_acl_for(protected,&allow,SYSTEM_SID,SYSTEM_SID,PrivateFilePolicy::OwnerPrivate,true));
        assert!(!private_acl_for(protected,&allow,SYSTEM_SID,SYSTEM_SID,PrivateFilePolicy::OwnerPrivate,false));
        for flags in [1,2,4,8,0x10,0x13] {
            assert!(!private_acl_for(protected,&acl(flags,SYSTEM_SID),SYSTEM_SID,SYSTEM_SID,PrivateFilePolicy::OwnerPrivate,true));
        }
        assert!(!private_acl_for(protected,&acl(3,WORLD),SYSTEM_SID,SYSTEM_SID,PrivateFilePolicy::OwnerPrivate,true));
        // Real directory mode matches the PowerShell installer. Existing
        // test fixture creates this descriptor rather than repairing ACLs.
        let root=Fixture::new();let _dir=root.anchor();
    }
    #[test]
    fn native_authority_gate_locks_only_existing_matching_file() {
        let root = Fixture::new();
        let dir = root.anchor();
        let provision = dir.try_lock_store(OsStr::new("gate")).unwrap();
        let expected = provision.lock_identity();
        drop(provision);
        let other = dir.try_lock_store(OsStr::new("other")).unwrap();
        let wrong = other.lock_identity();
        drop(other);
        assert_ne!(expected, wrong);
        assert!(dir.try_lock_existing(OsStr::new("gate"), wrong).is_err());
        assert!(dir.try_lock_existing(OsStr::new("missing"), expected).is_err());
        assert!(!root.0.join("missing").exists());
        let guard = dir.try_lock_existing(OsStr::new("gate"), expected).unwrap();
        assert_eq!(guard.lock_identity(), expected);
        let competitor = root.anchor();
        assert!(matches!(competitor.try_lock_existing(OsStr::new("gate"), expected),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock));
        drop(guard);
        let reopened = competitor.try_lock_existing(OsStr::new("gate"), expected).unwrap();
        assert_eq!(reopened.lock_identity(), expected);
    }
    #[test]
    fn native_stable_lock_create_reopen_append_and_collision(){
        let root=Fixture::new();let dir=root.anchor();
        let guard=dir.try_lock_store(OsStr::new("store.lock")).unwrap();
        let lock_id=guard.lock_identity();
        let second=dir.try_lock_store(OsStr::new("store.lock"));
        assert!(matches!(second,Err(error) if error.kind()==io::ErrorKind::WouldBlock));
        assert!(guard.append_record(OsStr::new("STORE.LOCK"),b"x").is_err());
        let first=guard.append_record(OsStr::new("events.jsonl"),b"first\n").unwrap();
        let second=guard.append_record(OsStr::new("events.jsonl"),b"second\n").unwrap();
        assert_eq!(first,second);
        assert_eq!(read(&dir,"events.jsonl"),b"first\nsecond\n");
        assert!(guard.append_record(OsStr::new("events.jsonl:other"),b"x").is_err());
        drop(guard);
        let reopened=dir.try_lock_store(OsStr::new("store.lock")).unwrap();
        assert_eq!(lock_id,reopened.lock_identity());
        let result=reopened.publish_new(OsStr::new("stage-one"),OsStr::new("published"),b"one").unwrap();
        assert!(matches!(&result,PublishOutcome::Verified(_)), "{result:?}");
        assert_eq!(read(&dir,"published"),b"one");
        assert!(reopened.publish_new(OsStr::new("stage-two"),OsStr::new("published"),b"two").is_err());
        assert_eq!(read(&dir,"published"),b"one");
        assert_eq!(read(&dir,"stage-two"),b"two");
        assert!(reopened.publish_new(OsStr::new("stage-three"),OsStr::new("STAGE-THREE"),b"x").is_err());
        drop(reopened);
        drop(dir);
        assert!(!root.0.join("stage-one").exists());
    }
    #[test]
    fn native_provisioned_directory_requires_exact_retained_marker(){
        // The fixture alone creates a root and child under strict owner-only
        // DACL. Service code has no directory-create or unmarked-adopt path.
        let root=Fixture::new();
        create_private_directory(&root.0.join("delivery-bindings"));
        let dir=root.anchor();
        let guard=dir.try_lock_store(OsStr::new("store.lock")).unwrap();
        let leaf=OsStr::new("delivery-bindings");
        let marker=OsStr::new("delivery-bindings.json");
        let provisioned=dir.open_dir(leaf).unwrap();
        let id=provisioned.identity();
        assert!(guard.open_marked_child(leaf,marker,"storage").is_err());
        let binding=directory_binding(dir.identity(),id,"delivery-bindings","storage").unwrap();
        let bytes=serde_json::to_vec(&binding).unwrap();
        assert!(matches!(guard.publish_new(OsStr::new("stage-dir-marker"),marker,&bytes).unwrap(),PublishOutcome::Verified(_)));
        let reopened=guard.open_marked_child(leaf,marker,"storage").unwrap();
        assert_eq!(reopened.identity(),id);
        assert!(guard.open_marked_child(leaf,marker,"different").is_err());
        assert!(guard.open_marked_child(leaf,marker,"").is_err());
        assert!(guard.open_marked_child(OsStr::new("DELIVERY-BINDINGS"),marker,"storage").is_err());
        assert!(guard.open_marked_child(leaf,OsStr::new("store.lock"),"storage").is_err());
        assert!(matches!(guard.publish_new(OsStr::new("stage-bad"),OsStr::new("malformed"),b"{}").unwrap(),PublishOutcome::Verified(_)));
        assert!(guard.open_marked_child(leaf,OsStr::new("malformed"),"storage").is_err());
        let child_lock=reopened.try_lock_store(OsStr::new("child.lock")).unwrap();
        assert!(matches!(child_lock.publish_new(OsStr::new("stage"),OsStr::new("record"),b"bound").unwrap(),PublishOutcome::Verified(_)));
        assert_eq!(read(&reopened,"record"),b"bound");
        drop(child_lock);drop(reopened);drop(provisioned);drop(guard);drop(dir);
        // Replace the directory using the host test fixture, not product code.
        std::fs::rename(root.0.join("delivery-bindings"),root.0.join("retired")).unwrap();
        create_private_directory(&root.0.join("delivery-bindings"));
        let dir=root.anchor();let guard=dir.try_lock_store(OsStr::new("store.lock")).unwrap();
        assert!(guard.open_marked_child(leaf,marker,"storage").is_err());
    }

    // Only synthetic caller-owned fixtures; uses the same native DACL and
    // versioned marker publication as the standalone prerequisite proof.
    #[allow(dead_code)]
    pub(crate) fn marked_topic_fixture(storage_id: &str) -> (impl Drop, PrivateDir) {
        let root = Fixture::new();
        create_private_directory(&root.0.join("topics"));
        let dir = root.anchor();
        let guard = dir.try_lock_store(OsStr::new("channels.lock")).unwrap();
        let child = dir.open_dir(OsStr::new("topics")).unwrap();
        let binding = directory_binding(dir.identity(), child.identity(), "topics", storage_id).unwrap();
        assert!(matches!(guard.publish_new(OsStr::new("marker-stage"), OsStr::new("topics.json"),
            &serde_json::to_vec(&binding).unwrap()).unwrap(), PublishOutcome::Verified(_)));
        drop(child);
        drop(guard);
        (root, dir)
    }

    #[test]
    fn native_topic_transaction_has_exact_append_readback_and_no_absent_write(){
        let root=Fixture::new();
        create_private_directory(&root.0.join("topics"));
        let dir=root.anchor();
        let store=WindowsTopicRecords::new(&dir,"channels-fixture");
        assert!(store.read("example").is_err(), "unmarked child must not be adopted");
        let guard=dir.try_lock_store(OsStr::new("channels.lock")).unwrap();
        let child=dir.open_dir(OsStr::new("topics")).unwrap();
        let binding=directory_binding(dir.identity(),child.identity(),"topics","channels-fixture").unwrap();
        assert!(matches!(guard.publish_new(OsStr::new("marker-stage"),OsStr::new("topics.json"),
            &serde_json::to_vec(&binding).unwrap()).unwrap(),PublishOutcome::Verified(_)));
        assert!(store.read("example").is_err(), "stable root lock must contend");
        drop(guard);
        assert_eq!(store.read("example").unwrap(),"");
        assert!(!root.0.join("topics").join("example.jsonl").exists());
        let line=r#"{"kind":"goal","id":"one"}"#;
        assert!(matches!(store.transact("example", |current| {
            assert!(current.is_empty());
            (7,Some(line.into()))
        }).unwrap(),AppendOutcome::AppendVerified(7)));
        assert_eq!(store.read("example").unwrap(),format!("{line}\n"));
        assert!(matches!(store.transact("example", |current|{
            assert!(current.contains(line));
            (7,None)
        }).unwrap(),AppendOutcome::Unchanged(7)));
        assert_eq!(store.read("example").unwrap(),format!("{line}\n"));
        let raw=child.try_lock_store(OsStr::new("raw.lock")).unwrap();
        raw.append_record(OsStr::new("raw.jsonl"),b"old").unwrap();
        drop(raw);
        assert!(matches!(store.transact("raw", |current|{
            assert_eq!(current,"old");
            ((),Some("new".into()))
        }).unwrap(),AppendOutcome::AppendVerified(())));
        assert_eq!(store.read("raw").unwrap(),"old\nnew\n");
        let bounded=child.try_lock_store(OsStr::new("bounded.lock")).unwrap();
        assert!(bounded.transact_append(OsStr::new("too-large.jsonl"),3, |_| ((),Some(b"four".to_vec()))).is_err());
        assert!(!root.0.join("topics").join("too-large.jsonl").exists());
        assert!(bounded.transact_append(OsStr::new("raw.jsonl"),8, |_| ((),Some(b"x".to_vec()))).is_err());
        drop(bounded);
        assert_eq!(store.read("raw").unwrap(),"old\nnew\n");
        assert!(store.transact("../escaped", |_|((),Some("bad".into()))).is_err());
        assert!(WindowsTopicRecords::new(&dir,"wrong-storage").read("example").is_err());
    }

    #[test]
    fn native_junction_is_neither_append_nor_publication_target(){
        let root=Fixture::new();let nested=root.0.join("nested");
        create_private_directory(&nested);
        let junction=root.0.join("redirect");
        let cmd=PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32").join("cmd.exe");
        assert!(std::process::Command::new(cmd).args(["/D","/C","mklink","/J"])
            .arg(&junction).arg(&nested).status().unwrap().success());
        let dir=root.anchor();let guard=dir.try_lock_store(OsStr::new("store.lock")).unwrap();
        let append=guard.append_record(OsStr::new("redirect"),b"no");
        let nested_path=guard.append_record(OsStr::new("redirect\\escape"),b"no");
        let publish=guard.publish_new(OsStr::new("stage"),OsStr::new("redirect"),b"no");
        drop(guard);drop(dir);
        std::fs::remove_dir(&junction).unwrap();
        assert!(append.is_err()&&nested_path.is_err()&&publish.is_err());
        assert!(nested.is_dir()&&std::fs::read_dir(&nested).unwrap().next().is_none());
    }
}
