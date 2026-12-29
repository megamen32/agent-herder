//! Native copy-free, no-replace publication primitive for an already pinned
//! private same-volume directory. This is not a private-directory verifier.
//! The caller must flush the file and verify its owner/security/identity before
//! publication, then re-open through its verified directory handle to check the
//! named result. The Windows API requests write-through completion; no claim of
//! POSIX directory fsync equivalence or power-loss verification is made.
//! Standalone Windows proof: rustc --test windows_publish.rs -o publish.exe
//! and run publish.exe. Do not put this into production until private directory
//! anchor and cross-handle identity are proven.
#![cfg(windows)]

use std::{io,os::windows::ffi::OsStrExt,path::Path};

const MOVEFILE_WRITE_THROUGH:u32=0x8;
#[link(name="kernel32")]
unsafe extern "system" {
    // https://learn.microsoft.com/windows/win32/api/winbase/nf-winbase-movefileexw
    fn MoveFileExW(existing:*const u16,new:*const u16,flags:u32)->i32;
}
fn wide(path:&Path)->io::Result<Vec<u16>>{
    let mut value:Vec<_>=path.as_os_str().encode_wide().collect();
    if value.contains(&0){return Err(io::Error::new(io::ErrorKind::InvalidInput,"NUL in publication path"));}
    value.push(0);Ok(value)
}
/// Must be called under the owner's separate verified lock. No copy fallback,
/// replacement or deferred move at reboot. Same parent is mandatory, including
/// directory publication, so a failed path cannot silently switch volume.
pub(crate) fn no_replace(source:&Path,dest:&Path)->io::Result<()>{
    if source==dest || !source.is_absolute() || !dest.is_absolute()
        || source.file_name().is_none() || dest.file_name().is_none()
        || source.parent()!=dest.parent()
    {return Err(io::Error::new(io::ErrorKind::InvalidInput,"publication must use distinct same-directory absolute paths"));}
    let source=wide(source)?;let dest=wide(dest)?;
    // SAFETY: both UTF16 buffers remain alive and NUL terminated. This call is
    // synchronous. Only WRITE_THROUGH is set; no COPY_ALLOWED or REPLACE_EXISTING.
    if unsafe{MoveFileExW(source.as_ptr(),dest.as_ptr(),MOVEFILE_WRITE_THROUGH)}==0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests{
    use super::*;
    use std::{fs,io::Write,path::PathBuf,time::{SystemTime,UNIX_EPOCH}};
    struct Root(PathBuf);
    impl Root{
        fn new()->Self{
            let path=std::env::temp_dir().join(format!("herder-win-publish-{}-{}",std::process::id(),
                SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()));
            fs::create_dir(&path).unwrap();Self(fs::canonicalize(path).unwrap())
        }
    }
    impl Drop for Root{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
    fn write(path:&Path,data:&[u8]){
        let mut file=fs::File::create_new(path).unwrap();
        file.write_all(data).unwrap();file.sync_all().unwrap();drop(file);
    }
    #[test]
    fn published_file_cannot_replace_existing_payload(){
        let root=Root::new();
        let source=root.0.join("candidate");
        let target=root.0.join("committed");
        write(&source,b"first");no_replace(&source,&target).unwrap();
        assert!(!source.exists());assert_eq!(fs::read(&target).unwrap(),b"first");
        write(&source,b"second");
        assert!(no_replace(&source,&target).is_err());
        assert_eq!(fs::read(&target).unwrap(),b"first");
        assert_eq!(fs::read(&source).unwrap(),b"second");
    }
    #[test]
    fn publishes_directory_and_refuses_other_parent(){
        let root=Root::new();
        let source=root.0.join("staging");let target=root.0.join("visible");
        fs::create_dir(&source).unwrap();
        no_replace(&source,&target).unwrap();
        assert!(!source.exists());assert!(target.is_dir());
        fs::create_dir(&source).unwrap();
        assert!(no_replace(&source,&target).is_err());
        assert!(source.is_dir());assert!(target.is_dir());
        assert_eq!(no_replace(&source,&target.join("other")).unwrap_err().kind(),io::ErrorKind::InvalidInput);
        assert!(source.is_dir());
    }
}
