//! Intended-root acquisition from the Windows profile API, not HOME or
//! USERPROFILE. This lane only opens existing directories. No creation,
//! permission changes, elevation, or arbitrary absolute root override.
use super::*;
use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::{Component, PathBuf, Prefix}};
const ADMIN_SID: &[u8] = &[1,2,0,0,0,0,0,5,32,0,0,0,32,2,0,0];
// Fixed Windows Modules Installer service SID, for diagnostics only.
// It is deliberately not added to any owner or ACL admission rule.
const TRUSTED_INSTALLER_SID: &[u8] = &[
    1,6,0,0,0,0,0,5,80,0,0,0,181,137,251,56,25,132,194,203,
    92,108,35,109,87,0,119,110,192,2,100,135,
];
const GENERIC_READ_EXECUTE: u32 = 0xA0000000;
const FILE_READ_EXECUTE: u32 = FILE_GENERIC_READ | 0x001200A0;
// Ancestors may admit ordinary create-file/create-directory rights, but not
// deletion of children, mutation of ACL, rename, or foreign write attributes.
const PREFIX_READ_CREATE: u32 = GENERIC_READ_EXECUTE | FILE_READ_EXECUTE | 2 | 4;
const SHARE_ALL: u32 = 7;

// Fixed stage/reason names only. Keep the original error kind but never
// include the profile path, SIDs, ACL masks, descriptor bytes or OS text.
#[derive(Clone,Copy,Debug)]
enum ProfileStage {
    BootstrapPath, ProcessToken, OsProfilePath, VolumeRoot,
    OsProfileAncestor(usize), UserProfile, RelativeAncestor(usize), ProtectedRoot,
}
#[derive(Clone,Copy,Debug,Eq,PartialEq)]
enum OwnerCategory { CurrentUser, System, Administrators, TrustedInstaller, Other }
#[derive(Clone,Copy,Debug,Eq,PartialEq)]
enum ProfileRefusal { NativePathOrIdentity, DifferentVolume, DescriptorUnavailable, OwnerMismatch(OwnerCategory), DaclRejected }
#[derive(Clone,Copy)]
enum DescriptorPolicy { Prefix, Ancestor, Protected }
fn profile_error(stage:ProfileStage, reason:ProfileRefusal, kind:io::ErrorKind)->io::Error {
    io::Error::new(kind,format!("unverified private profile: {stage:?}/{reason:?}"))
}
fn at<T>(stage:ProfileStage, result:io::Result<T>)->io::Result<T> {
    result.map_err(|error|profile_error(stage,ProfileRefusal::NativePathOrIdentity,error.kind()))
}
fn denied_at(stage:ProfileStage, reason:ProfileRefusal)->io::Error {
    profile_error(stage,reason,io::ErrorKind::PermissionDenied)
}

#[link(name = "userenv")]
unsafe extern "system" {
    fn GetUserProfileDirectoryW(token: Ptr, path: *mut u16, size: *mut u32) -> i32;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetDriveTypeW(root: *const u16) -> u32;
    fn GetFinalPathNameByHandleW(file: Ptr, path: *mut u16, size: u32, flags: u32) -> u32;
}

fn profile_path(token: &OwnedHandle) -> io::Result<PathBuf> {
    let mut count = 0;
    unsafe { GetUserProfileDirectoryW(token.as_raw_handle(), null_mut(), &mut count); }
    if count < 4 || count > 32768 { return Err(rejected()); }
    let mut buf = vec![0u16; count as usize];
    if unsafe { GetUserProfileDirectoryW(token.as_raw_handle(), buf.as_mut_ptr(), &mut count) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let end = buf.iter().position(|v| *v == 0).ok_or_else(rejected)?;
    if end == 0 { return Err(rejected()); }
    Ok(PathBuf::from(OsString::from_wide(&buf[..end])))
}

fn valid_profile_component(leaf: &OsStr) -> bool {
    let Some(name) = leaf.to_str() else { return false };
    if name.is_empty() || name.ends_with('.') || name.ends_with(' ') ||
        name.chars().any(|c| c < ' ' || matches!(c,'<'|'>'|':'|'"'|'/'|'\\'|'|'|'?'|'*'))
    { return false; }
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ').to_ascii_uppercase();
    !stem.is_empty() && !matches!(stem.as_str(),"CON"|"PRN"|"AUX"|"NUL") &&
        !(stem.len() == 4 && (stem.starts_with("COM")||stem.starts_with("LPT"))
          && stem.as_bytes()[3].is_ascii_digit())
}

fn split_profile_path(path: &Path) -> io::Result<(PathBuf, Vec<OsString>)> {
    // Refuse UNC, volume aliases, drive-relative and hidden normalization.
    // OS profile names may legitimately contain spaces and Unicode.
    let text = path.to_str().ok_or_else(rejected)?;
    let bytes = text.as_bytes();
    if bytes.len() < 4 || !bytes[0].is_ascii_alphabetic() || bytes[1..3] != *b":\\" ||
        text.contains('/') || text[3..].split('\\').any(|p| !valid_profile_component(OsStr::new(p)))
    { return Err(rejected()); }
    let mut parts = path.components();
    let drive = match parts.next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(letter) => letter, _ => return Err(rejected())
        }, _ => return Err(rejected())
    };
    if parts.next() != Some(Component::RootDir) { return Err(rejected()); }
    let mut rest = Vec::new();
    for part in parts {
        match part {
            Component::Normal(name) if valid_profile_component(name) => rest.push(name.to_owned()),
            _ => return Err(rejected()),
        }
    }
    if rest.is_empty() { return Err(rejected()); }
    Ok((PathBuf::from(format!("{}:\\", drive as char)), rest))
}

// Profile ancestors are not secret directories. Permit only plain allow and
// deny ACEs; an unknown or complex ACE fails closed. Inherit-only grants do
// not apply to this object, and each next component is independently checked.
// Privileged SYSTEM/admin are trusted as on Unix root. The final App root
// still requires the separate stricter protected owner-only policy.
// The only output is a fixed category; unknown identities remain Other.
// Categorization is independent of owner_allowed and cannot grant access.
fn owner_category(actual:&[u8],expected:&[u8])->OwnerCategory {
    if actual == expected { OwnerCategory::CurrentUser }
    else if actual == SYSTEM_SID { OwnerCategory::System }
    else if actual == ADMIN_SID { OwnerCategory::Administrators }
    else if actual == TRUSTED_INSTALLER_SID { OwnerCategory::TrustedInstaller }
    else { OwnerCategory::Other }
}
fn owner_allowed(actual:&[u8],expected:&[u8],prefix:bool)->bool {
    actual == expected || (prefix && (actual == SYSTEM_SID || actual == ADMIN_SID))
}
fn ancestor_acl(control: u16, acl: &[u8], actual: &[u8], expected: &[u8], prefix: bool) -> bool {
    if !owner_allowed(actual,expected,prefix) { return false; }
    if control & DACL_PRESENT == 0 || acl.len() < 8 || acl[0] != 2 ||
        u16le(&acl[2..]) as usize != acl.len() { return false; }
    let mut offset = 8;
    for _ in 0..u16le(&acl[4..]) {
        let Some(ace) = acl.get(offset..) else { return false };
        if ace.len() < 16 || !matches!(ace[0],0|1) || ace[1] & !0x1f != 0 { return false; }
        let size = u16le(&ace[2..]) as usize;
        let Some(ace) = ace.get(..size) else { return false };
        if ace.len()<16 { return false; }
        let sid = &ace[8..];
        if sid[0]!=1 || sid.len()!=8+4*usize::from(sid[1]) { return false; }
        if ace[0] == 0 && ace[1] & 8 == 0 && sid != expected && sid != SYSTEM_SID && sid != ADMIN_SID {
            let mask = u32::from_le_bytes(ace[4..8].try_into().unwrap());
            let permitted = if prefix { PREFIX_READ_CREATE } else { GENERIC_READ_EXECUTE | FILE_READ_EXECUTE };
            if mask & !permitted != 0 { return false; }
        }
        offset += size;
    }
    true
}

fn descriptor_refusal(control:u16,acl:&[u8],actual:&[u8],expected:&[u8],policy:DescriptorPolicy)
    ->Option<ProfileRefusal>
{
    // Reuse exactly the existing admission predicates; classify only their
    // refusals. The protected-root policy remains identical to the shared
    // verify_directory_descriptor implementation.
    let accepted=match policy {
        DescriptorPolicy::Protected => private_acl_for(control,acl,actual,expected,PrivateFilePolicy::OwnerPrivate,true),
        DescriptorPolicy::Prefix => ancestor_acl(control,acl,actual,expected,true),
        DescriptorPolicy::Ancestor => ancestor_acl(control,acl,actual,expected,false),
    };
    if accepted { None }
    else if !owner_allowed(actual,expected,matches!(policy,DescriptorPolicy::Prefix)) {
        Some(ProfileRefusal::OwnerMismatch(owner_category(actual,expected)))
    } else { Some(ProfileRefusal::DaclRejected) }
}
fn check_profile_descriptor(file:&File,expected:&[u8],stage:ProfileStage,policy:DescriptorPolicy)->io::Result<()> {
    let mut refusal=ProfileRefusal::DescriptorUnavailable;
    check_descriptor(file,|control,acl,actual| {
        if let Some(reason)=descriptor_refusal(control,acl,actual,expected,policy) {
            refusal=reason;
            false
        } else { true }
    }).map_err(|error|profile_error(stage,refusal,error.kind()))
}

fn directory_identity(file: &File) -> io::Result<FileIdentity> {
    if unsafe { GetFileType(file.as_raw_handle()) } != 1
        || file.metadata()?.file_attributes() & (REPARSE | DIRECTORY) != DIRECTORY
    { return Err(rejected()); }
    let info: StandardInfo = unsafe { query_info(file, 1) }?;
    if info.directory == 0 || info.delete_pending != 0 { return Err(rejected()); }
    let id: NativeFileId = unsafe { query_info(file,18) }?;
    Ok(FileIdentity { volume_serial:id.volume_serial, file_id:id.file_id, links:info.links })
}

fn volume_root(root: &Path) -> io::Result<File> {
    let name: Vec<u16> = root.as_os_str().encode_wide().chain([0]).collect();
    if unsafe { GetDriveTypeW(name.as_ptr()) } != 3 { return Err(rejected()); } // DRIVE_FIXED
    let file = OpenOptions::new().access_mode(FILE_GENERIC_READ | 0x20).share_mode(SHARE_ALL)
        .custom_flags(OPEN_REPARSE_POINT | 0x02000000).open(root)?;
    directory_identity(&file)?;
    // VOLUME_NAME_GUID=1, normalized path. A SUBST to a subdirectory cannot
    // masquerade as the root of a fixed volume.
    let mut buf=vec![0u16;256];
    let len=unsafe { GetFinalPathNameByHandleW(file.as_raw_handle(),buf.as_mut_ptr(),buf.len() as u32,1) } as usize;
    if len==0 || len>=buf.len() { return Err(rejected()); }
    let path=String::from_utf16(&buf[..len]).map_err(|_|rejected())?;
    let Some(guid)=path.strip_prefix(r"\\?\Volume{").and_then(|v|v.strip_suffix("}\\")) else { return Err(rejected()) };
    if guid.len()!=36 || !guid.bytes().all(|v|v.is_ascii_hexdigit()||v==b'-') { return Err(rejected()); }
    Ok(file)
}

impl PrivateDir {
    /// Acquire an existing intended owner storage root relative to the OS
    /// profile of the same process token whose user SID is checked. Product
    /// code must select the expected relative components, not user input from
    /// an unauthenticated request. Nothing is created or repaired.
    /// Bootstrap accepts the exact installer path under the OS current-user
    /// profile, not an environment-supplied home or arbitrary protected root.
    /// The dedicated installation component may be customized by the installer.
    pub(crate) fn open_bootstrap_owner_root(path: &Path) -> io::Result<Self> {
        let invalid=||denied_at(ProfileStage::BootstrapPath,ProfileRefusal::NativePathOrIdentity);
        let token = at(ProfileStage::ProcessToken,process_token())?;
        let profile = at(ProfileStage::OsProfilePath,profile_path(&token))?;
        let relative = path.strip_prefix(&profile).map_err(|_|invalid())?;
        let components: Vec<&OsStr> = relative.components().map(|c| match c {
            std::path::Component::Normal(name) => Ok(name), _ => Err(invalid()),
        }).collect::<io::Result<_>>()?;
        let [appdata, local, install, state, owner] = components.as_slice() else { return Err(invalid()); };
        if *appdata != OsStr::new("AppData") || *local != OsStr::new("Local")
            || *state != OsStr::new("local") || *owner != OsStr::new("herder-owner-home")
            || !install.to_str().is_some_and(valid_leaf_name) { return Err(invalid()); }
        if profile.join(relative) != path { return Err(invalid()); }
        Self::open_existing_profile_root(&components)
    }

    pub(crate) fn open_existing_profile_root(relative_components: &[&OsStr]) -> io::Result<Self> {
        if relative_components.is_empty() ||
            relative_components.iter().any(|v|!v.to_str().is_some_and(valid_leaf_name)) {
            return Err(denied_at(ProfileStage::BootstrapPath,ProfileRefusal::NativePathOrIdentity));
        }
        let token=at(ProfileStage::ProcessToken,process_token())?;
        let owner=at(ProfileStage::ProcessToken,token_user(&token))?;
        let path=at(ProfileStage::OsProfilePath,profile_path(&token))?;
        let (root,profile)=at(ProfileStage::OsProfilePath,split_profile_path(&path))?;
        let mut current=at(ProfileStage::VolumeRoot,volume_root(&root))?;
        let volume=at(ProfileStage::VolumeRoot,directory_identity(&current))?.volume_serial;
        check_profile_descriptor(&current,&owner,ProfileStage::VolumeRoot,DescriptorPolicy::Prefix)?;
        // Directory handles, not recomposed absolute paths. Prefix volumes
        // may be shared; their DACL cannot grant untrusted delete/rename/ACL
        // writes. The profile itself must have the current owner's exact SID.
        for (i,name) in profile.iter().enumerate() {
            let last=i+1==profile.len();
            let stage=if last { ProfileStage::UserProfile } else { ProfileStage::OsProfileAncestor(i) };
            let next=at(stage,relative_read_component(&current,name,true,SHARE_ALL))?;
            if at(stage,directory_identity(&next))?.volume_serial!=volume {
                return Err(denied_at(stage,ProfileRefusal::DifferentVolume));
            }
            check_profile_descriptor(&next,&owner,stage,if last {DescriptorPolicy::Ancestor} else {DescriptorPolicy::Prefix})?;
            current=next;
        }
        for (i,name) in relative_components.iter().enumerate() {
            let last=i+1==relative_components.len();
            let stage=if last { ProfileStage::ProtectedRoot } else { ProfileStage::RelativeAncestor(i) };
            let next=at(stage,relative_read_component(&current,name,true,if last { SHARE_READ } else { SHARE_ALL }))?;
            let identity=at(stage,directory_identity(&next))?;
            if identity.volume_serial!=volume { return Err(denied_at(stage,ProfileRefusal::DifferentVolume)); }
            if last {
                check_profile_descriptor(&next,&owner,stage,DescriptorPolicy::Protected)?;
                return Ok(Self{file:next,identity,owner});
            }
            check_profile_descriptor(&next,&owner,stage,DescriptorPolicy::Ancestor)?;
            current=next;
        }
        Err(denied_at(ProfileStage::BootstrapPath,ProfileRefusal::NativePathOrIdentity))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const WORLD: &[u8] = &[1,1,0,0,0,0,0,1,0,0,0,0];
    #[test]
    fn os_profile_path_accepts_only_absolute_local_drive() {
        assert!(split_profile_path(Path::new(r"C:\Users\sample user")).is_ok());
        for path in [r"C:Users\test",r"C:\Users\..\test",r"C:\Users\.\test",
            r"\\server\Users\test",r"\\?\C:\Users\test",r"C:\Users\a:stream",
            r"C:\Users\a. ",r"C:\Users\CON",r"C:/Users/test"] {
            assert!(split_profile_path(Path::new(path)).is_err(),"{path}");
        }
    }
    fn acl(sid:&[u8],mask:u32,flags:u8)->Vec<u8>{
        let size=8+sid.len();
        let mut out=vec![2,0,(8+size) as u8,0,1,0,0,0,0,flags,size as u8,0];
        out.extend_from_slice(&mask.to_le_bytes());out.extend_from_slice(sid);out
    }
    #[test]
    fn profile_descriptor_diagnostics_distinguish_owner_dacl_and_success() {
        assert_eq!(descriptor_refusal(DACL_PRESENT, &acl(WORLD,FILE_GENERIC_READ,0),
            WORLD,SYSTEM_SID,DescriptorPolicy::Prefix),Some(ProfileRefusal::OwnerMismatch(OwnerCategory::Other)));
        assert_eq!(descriptor_refusal(DACL_PRESENT, &acl(WORLD,0x40,0),
            SYSTEM_SID,SYSTEM_SID,DescriptorPolicy::Prefix),Some(ProfileRefusal::DaclRejected));
        assert_eq!(descriptor_refusal(DACL_PRESENT, &acl(WORLD,FILE_GENERIC_READ,0),
            SYSTEM_SID,SYSTEM_SID,DescriptorPolicy::Prefix),None);
        assert_eq!(descriptor_refusal(DACL_PRESENT, &acl(SYSTEM_SID,FILE_GENERIC_READ,0),
            WORLD,SYSTEM_SID,DescriptorPolicy::Protected),Some(ProfileRefusal::OwnerMismatch(OwnerCategory::Other)));
        assert_eq!(descriptor_refusal(DACL_PRESENT, &acl(SYSTEM_SID,FILE_GENERIC_READ,0),
            SYSTEM_SID,SYSTEM_SID,DescriptorPolicy::Protected),Some(ProfileRefusal::DaclRejected));
        assert_eq!(descriptor_refusal(DACL_PRESENT|DACL_PROTECTED, &acl(SYSTEM_SID,FILE_GENERIC_READ,0),
            SYSTEM_SID,SYSTEM_SID,DescriptorPolicy::Protected),None);
    }
    #[test]
    fn profile_owner_classification_does_not_change_admission() {
        const USER: &[u8] = &[1,5,0,0,0,0,0,5,21,0,0,0,1,0,0,0,
            2,0,0,0,3,0,0,0,233,3,0,0];
        const OTHER_SERVICE: &[u8] = &[1,6,0,0,0,0,0,5,80,0,0,0,
            1,0,0,0,2,0,0,0,3,0,0,0,4,0,0,0,5,0,0,0];
        let safe_acl=acl(USER,FILE_GENERIC_READ,0);
        assert_eq!(owner_category(USER,USER),OwnerCategory::CurrentUser);
        for (sid,category) in [(SYSTEM_SID,OwnerCategory::System),
            (ADMIN_SID,OwnerCategory::Administrators),
            (TRUSTED_INSTALLER_SID,OwnerCategory::TrustedInstaller),
            (OTHER_SERVICE,OwnerCategory::Other)] {
            assert_eq!(owner_category(sid,USER),category);
        }
        for sid in [USER,SYSTEM_SID,ADMIN_SID] {
            assert_eq!(descriptor_refusal(DACL_PRESENT,&safe_acl,sid,USER,DescriptorPolicy::Prefix),None);
        }
        for policy in [DescriptorPolicy::Prefix,DescriptorPolicy::Ancestor,DescriptorPolicy::Protected] {
            let control=DACL_PRESENT|DACL_PROTECTED;
            assert_eq!(descriptor_refusal(control,&safe_acl,TRUSTED_INSTALLER_SID,USER,policy),
                Some(ProfileRefusal::OwnerMismatch(OwnerCategory::TrustedInstaller)));
            assert_eq!(descriptor_refusal(control,&safe_acl,OTHER_SERVICE,USER,policy),
                Some(ProfileRefusal::OwnerMismatch(OwnerCategory::Other)));
            assert_eq!(descriptor_refusal(control,&acl(TRUSTED_INSTALLER_SID,0x10000000,0),
                USER,USER,policy),Some(ProfileRefusal::DaclRejected));
        }
        for policy in [DescriptorPolicy::Ancestor,DescriptorPolicy::Protected] {
            for (sid,category) in [(SYSTEM_SID,OwnerCategory::System),(ADMIN_SID,OwnerCategory::Administrators)] {
                assert_eq!(descriptor_refusal(DACL_PRESENT|DACL_PROTECTED,&safe_acl,sid,USER,policy),
                    Some(ProfileRefusal::OwnerMismatch(category)));
            }
            assert_eq!(descriptor_refusal(DACL_PRESENT|DACL_PROTECTED,&safe_acl,USER,USER,policy),None);
        }
        let error=denied_at(ProfileStage::VolumeRoot,ProfileRefusal::OwnerMismatch(OwnerCategory::TrustedInstaller));
        assert_eq!(error.kind(),io::ErrorKind::PermissionDenied);
        assert_eq!(error.to_string(),"unverified private profile: VolumeRoot/OwnerMismatch(TrustedInstaller)");
    }
    #[test]
    fn profile_diagnostic_retains_kind_without_path_or_security_values() {
        let original=io::Error::new(io::ErrorKind::PermissionDenied,"private path or security data");
        let error=at(ProfileStage::OsProfileAncestor(1),Err::<(),_>(original)).unwrap_err();
        assert_eq!(error.kind(),io::ErrorKind::PermissionDenied);
        assert_eq!(error.to_string(),"unverified private profile: OsProfileAncestor(1)/NativePathOrIdentity");
    }
    #[test]
    fn foreign_mutation_and_wrong_owner_rejected() {
        assert!(ancestor_acl(DACL_PRESENT,&acl(WORLD,FILE_GENERIC_READ,0),SYSTEM_SID,SYSTEM_SID,true));
        assert!(ancestor_acl(DACL_PRESENT,&acl(WORLD,4,0),SYSTEM_SID,SYSTEM_SID,true));
        assert!(!ancestor_acl(DACL_PRESENT,&acl(WORLD,4,0),SYSTEM_SID,SYSTEM_SID,false));
        for mask in [0x40,0x10000,0x40000,0x80000,0x10000000] {
            assert!(!ancestor_acl(DACL_PRESENT,&acl(WORLD,mask,0),SYSTEM_SID,SYSTEM_SID,true));
        }
        assert!(!ancestor_acl(DACL_PRESENT,&acl(WORLD,FILE_GENERIC_READ,0),WORLD,SYSTEM_SID,true));
        assert!(!ancestor_acl(DACL_PRESENT,&acl(ADMIN_SID,FILE_GENERIC_READ,0),ADMIN_SID,SYSTEM_SID,false));
    }
}
