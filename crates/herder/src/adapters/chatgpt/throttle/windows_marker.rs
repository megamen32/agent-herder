//! Windows persistence marker for a cooldown gate that has ALREADY been opened
//! in a verified private directory. The read-only attribute is a failure flag,
//! not an ACL grant or an owner check. Until a trusted directory and secure
//! create/open path exist, native Windows admission stays unavailable.
//! Standalone native test: rustc --test --edition=2024 windows_marker.rs -o marker.exe
//! and run marker.exe.
#![cfg(windows)]
use std::{fs::File,io};

pub(crate) fn marked(file:&File)->io::Result<bool>{
    Ok(file.metadata()?.permissions().readonly())
}
pub(crate) fn set_marked(file:&File,marked:bool)->io::Result<()> {
    // File::set_permissions on Windows changes the read-only attribute on this
    // retained handle. It deliberately does not install or widen any DACL.
    let mut permissions=file.metadata()?.permissions();
    permissions.set_readonly(marked);
    file.set_permissions(permissions)
}
#[cfg(test)]
mod tests{
    use super::*;
    use std::{fs,io::{Read,Write,Seek,SeekFrom},path::PathBuf,time::{SystemTime,UNIX_EPOCH}};
    struct Scratch(PathBuf);
    impl Scratch{
        fn new()->Self{
            let path=std::env::temp_dir().join(format!("herder-win-cooldown-{}-{}",std::process::id(),
                SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()));
            drop(File::create_new(&path).unwrap());Self(path)
        }
        fn writable(&self)->File{fs::OpenOptions::new().read(true).write(true).open(&self.0).unwrap()}
    }
    impl Drop for Scratch{
        fn drop(&mut self){
            if let Ok(meta)=fs::metadata(&self.0){
                let mut p=meta.permissions();p.set_readonly(false);
                let _=fs::set_permissions(&self.0,p);
            }
            let _=fs::remove_file(&self.0);
        }
    }
    #[test]
    fn retained_waiter_observes_failure_marker_and_only_durable_success_clears_it(){
        let path=Scratch::new();
        let mut writer=path.writable();let mut waiter=path.writable();
        writer.try_lock().unwrap();
        assert!(waiter.try_lock().is_err());
        assert!(!marked(&waiter).unwrap());
        set_marked(&writer,true).unwrap();
        assert!(marked(&waiter).unwrap());
        // The already-admitted handle is able to finish the write; another
        // process cannot mistake a zero-byte/interrupted update for permission.
        writer.write_all(b"00000000000000000100:1").unwrap();
        writer.sync_all().unwrap();
        assert!(marked(&waiter).unwrap());
        set_marked(&writer,false).unwrap();writer.sync_all().unwrap();
        drop(writer);
        waiter.try_lock().unwrap();assert!(!marked(&waiter).unwrap());
        waiter.seek(SeekFrom::Start(0)).unwrap();
        let mut content=String::new();waiter.read_to_string(&mut content).unwrap();
        assert_eq!(content,"00000000000000000100:1");
    }
    #[test]
    fn uncommitted_failure_marker_remains_after_handle_close(){
        let path=Scratch::new();let writer=path.writable();
        set_marked(&writer,true).unwrap();drop(writer);
        let reopened=File::open(&path.0).unwrap();
        assert!(marked(&reopened).unwrap());
    }
}
