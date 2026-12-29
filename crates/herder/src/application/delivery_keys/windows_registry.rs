//! Fixture-only read of an existing marked Windows delivery registry.
//! The caller already owns a verified private root and retained store lock.
//! No arbitrary absolute root, reservation, directory creation, or send grant.
#[path = "../../windows_private_fs.rs"]
mod windows_private_fs;
use windows_private_fs::{PrivateDir,PrivateFile,PrivateFilePolicy,PrivateStoreLock};
use super::{DeliveryKeyBinding,SessionAddress,binding_leaf,exact,invalid,validate_binding};
use crate::ownership::manifest::StorageMarker;
use std::{ffi::OsStr,io::{self,Read}};

fn read<T: serde::de::DeserializeOwned>(mut file:PrivateFile)->io::Result<T>{
    let size=file.file.metadata()?.len();
    if size>32768 { return Err(invalid("delivery key record is too large")); }
    let mut bytes=Vec::new();
    Read::by_ref(&mut file.file).take(32769).read_to_end(&mut bytes)?;
    if bytes.len() as u64!=size || file.file.metadata()?.len()!=size {
        return Err(invalid("delivery key record changed"));
    }
    serde_json::from_slice(&bytes).map_err(|_|invalid("delivery key JSON is invalid"))
}

struct WindowsDeliveryKeyReader<'guard,'root>{
    root_lock:&'guard PrivateStoreLock<'root>,
    directory:PrivateDir,
    storage_id:String,
    schema:String,
}
impl<'guard,'root> WindowsDeliveryKeyReader<'guard,'root>{
    fn from_marked_root(root_lock:&'guard PrivateStoreLock<'root>,storage_id:&str,schema:&str)->io::Result<Self>{
        if !exact(storage_id) || !exact(schema) {
            return Err(invalid("canonical delivery authority is invalid"));
        }
        let directory=root_lock.open_marked_child(OsStr::new("delivery-bindings"),OsStr::new("delivery-bindings.json"),storage_id)?;
        let value=Self{root_lock,directory,storage_id:storage_id.into(),schema:schema.into()};
        value.verify()?;
        Ok(value)
    }

    fn verify(&self)->io::Result<()>{
        let marker:StorageMarker=read(self.root_lock.open_root_file(OsStr::new("storage.json"))?)?;
        if marker.schema!=self.schema || marker.storage_id.0!=self.storage_id {
            return Err(invalid("canonical delivery authority marker changed"));
        }
        let named=self.root_lock.open_marked_child(OsStr::new("delivery-bindings"),OsStr::new("delivery-bindings.json"),&self.storage_id)?;
        if named.identity()!=self.directory.identity() {
            return Err(invalid("retained delivery bindings directory changed"));
        }
        Ok(())
    }

    fn lookup(&self,principal:&str,session:&str,target:&SessionAddress,key:&str)
        ->io::Result<Option<DeliveryKeyBinding>>{
        self.verify()?;
        let leaf=binding_leaf(&self.storage_id,principal,key)?;
        let record=match self.directory.open_file(OsStr::new(&leaf),PrivateFilePolicy::OwnerPrivate){
            Ok(file)=>file,
            Err(error) if error.kind()==io::ErrorKind::NotFound=>{
                self.verify()?;
                return Ok(None); // only exact read absence; never permission to reserve/send
            }
            Err(error)=>return Err(error),
        };
        let value=validate_binding(read(record)?,&self.storage_id,principal,session,target,key)?;
        self.verify()?;
        Ok(Some(value))
    }
}

#[test]
fn existing_marked_delivery_lookup_checks_scope_and_never_reserves(){
    use super::{CANONICAL_RESUME_PREFIX};
    use crate::domain::address::{InstanceRef,NodeRef};
    use windows_private_fs::{with_owner_private_security_attributes,PublishOutcome};
    use std::{ffi::c_void,fs::OpenOptions,os::windows::{ffi::OsStrExt,fs::OpenOptionsExt},path::Path};
    #[link(name="kernel32")]
    unsafe extern "system" { fn CreateDirectoryW(name:*const u16,security:*const c_void)->i32; }
    fn create_protected(path:&Path){
        let wide:Vec<u16>=path.as_os_str().encode_wide().chain([0]).collect();
        with_owner_private_security_attributes(|attributes|{
            if unsafe{CreateDirectoryW(wide.as_ptr(),attributes)}==0 {
                Err(io::Error::last_os_error())
            }else{Ok(())}
        }).unwrap();
    }
    let temp=tempfile::tempdir().unwrap();
    let path=temp.path().join("storage");create_protected(&path);
    create_protected(&path.join("delivery-bindings"));
    let anchor=OpenOptions::new().access_mode(0x00120089|0x20)
        .share_mode(1).custom_flags(0x00200000|0x02000000).open(&path).unwrap();
    let root=PrivateDir::from_preverified_anchor(anchor).unwrap();
    let lock=root.try_lock_store(OsStr::new("fixture.lock")).unwrap();
    let scope="fixture-storage";let schema="v1";
    assert!(WindowsDeliveryKeyReader::from_marked_root(&lock,scope,schema).is_err());
    let child=root.open_dir(OsStr::new("delivery-bindings")).unwrap();
    let root_id=root.identity();let child_id=child.identity();
    let marker=serde_json::to_vec(&serde_json::json!({"version":2,"storage_id":scope,
        "child":"delivery-bindings","volume_serial":root_id.volume_serial,
        "root_file_id":root_id.file_id,"directory_file_id":child_id.file_id})).unwrap();
    assert!(matches!(lock.publish_new(OsStr::new("stage-binding"),OsStr::new("delivery-bindings.json"),&marker).unwrap(),PublishOutcome::Verified(_)));
    assert!(WindowsDeliveryKeyReader::from_marked_root(&lock,scope,schema).is_err());
    let storage=serde_json::to_vec(&serde_json::json!({"schema":schema,"storage_id":scope})).unwrap();
    assert!(matches!(lock.publish_new(OsStr::new("stage-storage"),OsStr::new("storage.json"),&storage).unwrap(),PublishOutcome::Verified(_)));
    let reader=WindowsDeliveryKeyReader::from_marked_root(&lock,scope,schema).unwrap();
    assert!(WindowsDeliveryKeyReader::from_marked_root(&lock,scope,"wrong").is_err());
    assert!(WindowsDeliveryKeyReader::from_marked_root(&lock,"foreign",schema).is_err());
    let key=format!("{CANONICAL_RESUME_PREFIX}{}","a".repeat(64));
    let target=SessionAddress{instance:InstanceRef{node:NodeRef("node".into()),instance_id:"instance".into()},native_session_id:"native".into()};
    assert!(reader.lookup("principal","session",&target,&key).unwrap().is_none());
    assert_eq!(std::fs::read_dir(path.join("delivery-bindings")).unwrap().count(),0);
    // Only the fixture publisher creates a canonical record. The reader
    // remains side-effect-free and can never reserve a new key.
    let binding=DeliveryKeyBinding{version:1,storage_id:scope.into(),principal:"principal".into(),request_key:key.clone(),
        session_ref:"session".into(),target:target.clone(),payload_hash:format!("sha256-dispatch-v1:{}","b".repeat(64))};
    let name=binding_leaf(scope,"principal",&key).unwrap();
    let child_lock=child.try_lock_store(OsStr::new("fixture-child.lock")).unwrap();
    assert!(matches!(child_lock.publish_new(OsStr::new("stage-record"),OsStr::new(&name),&serde_json::to_vec(&binding).unwrap()).unwrap(),PublishOutcome::Verified(_)));
    assert_eq!(reader.lookup("principal","session",&target,&key).unwrap(),Some(binding));
    assert_eq!(reader.lookup("principal","wrong-session",&target,&key).unwrap_err().kind(),io::ErrorKind::AlreadyExists);
    assert!(reader.lookup("foreign","session",&target,&key).unwrap().is_none());
    assert_eq!(std::fs::read_dir(path.join("delivery-bindings")).unwrap().count(),2);
}
