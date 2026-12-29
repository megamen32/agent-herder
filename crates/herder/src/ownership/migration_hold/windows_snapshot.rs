//! Stable metadata from the same existing Windows file handle. This does not
//! establish owner-only/read-only ACLs or private ancestors. Caller must obtain
//! its file through the shared verified private-directory API before reading,
//! compare snapshots before/after and from a re-opened leaf relative to the
//! same pinned directory, and check its owner/security on each checked open.
//! Standalone proof on Windows: rustc --test windows_snapshot.rs -o snapshot.exe
//! and run snapshot.exe. Native execution and trusted anchor remain prerequisites.
#![cfg(windows)]
use std::{ffi::c_void,fs::File,io,os::windows::io::AsRawHandle};
const FILE_BASIC_INFO:i32=0;
const FILE_STANDARD_INFO:i32=1;
const FILE_ID_INFO:i32=18;
const FILE_ATTRIBUTE_REPARSE_POINT:u32=0x400;

#[repr(C)]
#[derive(Default)]
struct Basic{
    creation_time:i64,access_time:i64,write_time:i64,change_time:i64,attributes:u32,
}
#[repr(C)]
#[derive(Default)]
struct Standard{
    allocation_size:i64,end_of_file:i64,links:u32,delete_pending:u8,directory:u8,
}
#[repr(C)]
#[derive(Default)]
struct Identity{volume_serial:u64,file_id:[u8;16]}
#[link(name="kernel32")]
unsafe extern "system"{
    // https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-getfileinformationbyhandleex
    fn GetFileInformationByHandleEx(handle:*mut c_void,class:i32,info:*mut c_void,size:u32)->i32;
}
fn query<T:Default>(file:&File,class:i32)->io::Result<T>{
    let mut value=T::default();
    let size=u32::try_from(std::mem::size_of::<T>()).map_err(|_|io::Error::other("invalid file information size"))?;
    // SAFETY: caller uses exact FILE_INFO_BY_HANDLE_CLASS and matching repr(C)
    // native struct, initialized writable buffer, live borrowed file handle.
    if unsafe{GetFileInformationByHandleEx(file.as_raw_handle(),class,(&mut value as *mut T).cast(),size)}==0{
        return Err(io::Error::last_os_error());
    }
    Ok(value)
}
#[derive(Clone,Debug,PartialEq,Eq)]
pub(crate) struct Snapshot{
    pub volume_serial:u64,pub file_id:[u8;16],
    pub len:u64,pub creation_time:i64,pub write_time:i64,pub change_time:i64,pub attributes:u32,
}
/// Query identity, link count and timestamps from the same handle. Access time
/// is intentionally not used: a legitimate read can update it on some volumes.
pub(crate) fn snapshot(file:&File)->io::Result<Snapshot>{
    let id:Identity=query(file,FILE_ID_INFO)?;
    let basic:Basic=query(file,FILE_BASIC_INFO)?;
    let standard:Standard=query(file,FILE_STANDARD_INFO)?;
    if standard.directory!=0||standard.delete_pending!=0||standard.links!=1
        || basic.attributes&FILE_ATTRIBUTE_REPARSE_POINT!=0||standard.end_of_file<0
    {return Err(io::Error::new(io::ErrorKind::InvalidData,"sealed evidence is not an ordinary single-link file"));}
    Ok(Snapshot{volume_serial:id.volume_serial,file_id:id.file_id,len:standard.end_of_file as u64,
        creation_time:basic.creation_time,write_time:basic.write_time,change_time:basic.change_time,attributes:basic.attributes})
}
#[cfg(test)]
mod tests{
    use super::*;
    use std::{fs,io::{Read,Write,Seek,SeekFrom},path::PathBuf,time::{SystemTime,UNIX_EPOCH}};
    struct Root(PathBuf);
    impl Root{
        fn new()->Self{
            let path=std::env::temp_dir().join(format!("herder-win-evidence-{}-{}",std::process::id(),
                SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()));
            fs::create_dir(&path).unwrap();Self(fs::canonicalize(path).unwrap())
        }
    }
    impl Drop for Root{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
    #[test]
    fn retained_handle_observes_content_change_and_exact_file_identity(){
        let root=Root::new();
        let path=root.0.join("record");
        let mut file=fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path).unwrap();
        file.write_all(b"first").unwrap();file.sync_all().unwrap();
        let before=snapshot(&file).unwrap();assert_eq!(before.len,5);
        let reopened=File::open(&path).unwrap();
        assert_eq!(snapshot(&reopened).unwrap(),before);
        file.seek(SeekFrom::Start(0)).unwrap();
        let mut data=Vec::new();file.read_to_end(&mut data).unwrap();
        assert_eq!(data,b"first");assert_eq!(snapshot(&file).unwrap(),before);
        file.set_len(8).unwrap();file.sync_all().unwrap();
        let after=snapshot(&file).unwrap();
        assert_eq!(after.file_id,before.file_id);assert_eq!(after.len,8);assert_ne!(after,before);
        let other=File::create_new(root.0.join("other")).unwrap();
        other.set_len(8).unwrap();
        assert_ne!(snapshot(&other).unwrap().file_id,after.file_id);
    }
    #[test]
    fn hard_link_is_not_sealed_single_link_evidence(){
        let root=Root::new();let path=root.0.join("original");
        let file=File::create_new(&path).unwrap();
        fs::hard_link(&path,root.0.join("alias")).unwrap();
        assert_eq!(snapshot(&file).unwrap_err().kind(),io::ErrorKind::InvalidData);
    }
}
