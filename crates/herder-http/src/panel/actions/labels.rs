//! Private label data, separate from the native session title.
use super::*;
use serde::{Deserialize,Serialize};
use sha2::{Digest,Sha256};
use std::{fs::{self,DirBuilder,File,OpenOptions},io::{self,Read,Write},os::unix::fs::{DirBuilderExt,MetadataExt,OpenOptionsExt},path::{Path,PathBuf}};

const MAX_RECORD:u64=16*1024;
#[derive(Clone)]
pub(in crate::panel) struct LabelDirectory(pub PathBuf);
#[derive(Default,Debug,PartialEq,Serialize,Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Label {
    #[serde(default,skip_serializing_if="Option::is_none")]
    project:Option<String>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    goal:Option<String>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    stage:Option<String>,
    /// The owner's choice on the row, «моя» `owner` or «не моя» `agent`; empty clears it. Wins over the rule.
    #[serde(default,rename="startedBy",skip_serializing_if="Option::is_none")]
    started_by:Option<String>,
}
#[derive(Serialize,Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {version:u8,key:String,label:Label}

pub(super) fn patch(body:&Value)->Result<Label,&'static str>{
    fn field(body:&Value,name:&str,limit:usize)->Result<Option<String>,&'static str>{
        let Some(raw)=body.get(name) else{return Ok(None)};
        let text=raw.as_str().ok_or("label fields must be strings")?.trim();
        if text.chars().count()>limit || text.chars().any(char::is_control){return Err("invalid label field")}
        Ok(Some(text.to_owned()))
    }
    if !body.is_object(){return Err("invalid label")}
    let started_by=field(body,"startedBy",16)?;
    if started_by.as_deref().is_some_and(|v|!v.is_empty() && herder::application::started_by::parse_choice(v).is_none()){return Err("startedBy must be owner, agent or empty")}
    Ok(Label{project:field(body,"project",256)?,goal:field(body,"goal",1024)?,stage:field(body,"stage",256)?,started_by})
}
fn merge(old:Label,patch:Label)->Label{
    Label{project:patch.project.or(old.project),goal:patch.goal.or(old.goal),stage:patch.stage.or(old.stage),started_by:patch.started_by.or(old.started_by)}
}
fn key(host:&str,harness:&str,id:&str,target:&Value)->Option<String>{
    let owner=&target["owner"];
    owner["instance_ref"].as_str().filter(|x|!x.is_empty())?;
    target["session_ref"].as_str().filter(|x|!x.is_empty())?;
    if owner["node_ref"]!=host || owner["harness"]!=harness || owner["native_session_id"]!=id || target["complete"]!=true{return None}
    Some(address_key(host,harness,id))
}
/// The file name of a session's label: its address only, so a verified
/// reconnection can change its binding references without losing the label.
pub(in crate::panel) fn address_key(host:&str,harness:&str,id:&str)->String{
    let mut hash=Sha256::new();
    for value in [host,harness,id] {
        hash.update((value.len() as u64).to_be_bytes());hash.update(value.as_bytes());
    }
    hash.finalize().iter().map(|byte|format!("{byte:02x}")).collect()
}
/// The owner's choices on rows, read once per listing. A label that cannot be
/// read is no choice: the rule's answer stays.
pub(in crate::panel) fn choices(dir:&Path,keys:&[String])->std::collections::HashMap<String,herder::application::started_by::By>{
    keys.iter().filter_map(|k|{
        let label=read(dir,k).ok()?;
        Some((k.clone(),herder::application::started_by::parse_choice(label.started_by.as_deref()?)?))
    }).collect()
}
/// Where the labels live when the router names no directory.
pub(in crate::panel) fn default_directory()->Option<PathBuf>{
    super::super::attachments::directory().0?.parent().map(|p|p.join("session-labels"))
}
fn invalid()->io::Error{io::Error::other("untrusted label store")}
fn private_dir(dir:&Path)->io::Result<fs::Metadata>{
    let m=fs::symlink_metadata(dir)?;
    if !m.is_dir() || m.mode()&0o077!=0{return Err(invalid())}
    Ok(m)
}
fn private_file(path:&Path,uid:u32,write:bool)->io::Result<File>{
    let m=fs::symlink_metadata(path)?;
    if !m.is_file() || m.uid()!=uid || m.mode()&0o077!=0{return Err(invalid())}
    let file=OpenOptions::new().read(true).write(write).open(path)?;
    let opened=file.metadata()?;
    if opened.ino()!=m.ino() || opened.dev()!=m.dev(){return Err(invalid())}
    Ok(file)
}
fn read(dir:&Path,k:&str)->io::Result<Label>{
    let m=match private_dir(dir){Ok(m)=>m,Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(Label::default()),Err(e)=>return Err(e)};
    let file=match private_file(&dir.join(format!("{k}.json")),m.uid(),false){Ok(f)=>f,Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(Label::default()),Err(e)=>return Err(e)};
    let mut bytes=Vec::new();file.take(MAX_RECORD+1).read_to_end(&mut bytes)?;
    if bytes.len() as u64>MAX_RECORD{return Err(invalid())}
    let raw:Value=serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    let actual=patch(&raw["label"]).map_err(|_|invalid())?;
    let record:Record=serde_json::from_value(raw).map_err(io::Error::other)?;
    if record.version!=1 || record.key!=k || actual!=record.label || patch(&serde_json::to_value(&record.label).map_err(io::Error::other)?).ok().as_ref()!=Some(&record.label){return Err(invalid())}
    Ok(record.label)
}
fn save(dir:&Path,k:&str,patch:Label)->io::Result<Label>{
    if patch==Label::default(){return read(dir,k)}
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let m=private_dir(dir)?;
    let path=dir.join("store.lock");
    let lock=match OpenOptions::new().create_new(true).write(true).mode(0o600).open(&path){
        Ok(f)=>f,Err(e) if e.kind()==io::ErrorKind::AlreadyExists=>private_file(&path,m.uid(),true)?,Err(e)=>return Err(e)
    };
    lock.lock()?;
    let label=merge(read(dir,k)?,patch);
    let bytes=serde_json::to_vec(&Record{version:1,key:k.to_owned(),label:Label{project:label.project.clone(),goal:label.goal.clone(),stage:label.stage.clone(),started_by:label.started_by.clone()}}).map_err(io::Error::other)?;
    let tmp=dir.join(format!(".{}.tmp",uuid::Uuid::new_v4()));
    let result=(||{
        let mut file=OpenOptions::new().create_new(true).write(true).mode(0o600).open(&tmp)?;
        file.write_all(&bytes)?;file.sync_all()?;
        fs::rename(&tmp,dir.join(format!("{k}.json")))?;
        File::open(dir)?.sync_all()
    })();
    if result.is_err(){let _=fs::remove_file(&tmp);}
    result?;
    Ok(label)
}
pub(super) async fn handle(panel:&Panel,dir:Option<PathBuf>,id:Option<&str>,harness:Option<&str>,host:Option<&str>,change:Option<Label>)->Result<Answer,Error>{
    if [id,harness,host].into_iter().flatten().any(|v|v!=v.trim()){return Err(bad("invalid label identity"))}
    let (id,harness)=label_query(id,harness).map_err(|e|bad(&e))?;
    let host=required("hostId",host).map_err(|e|bad(&e))?;
    for (name,value,max) in [("hostId",&host,MAX_HOST),("harness",&harness,MAX_HOST),("sessionId",&id,MAX_KEY)] {bounded(name,&json!(value),max).map_err(|e|bad(&e))?;}
    let (_,target)=panel.target(&harness,Some(&host),&id).await?;
    let k=key(&host,&harness,&id,&target).ok_or_else(||error(StatusCode::CONFLICT,"unverified session"))?;
    let unavailable=||error(StatusCode::SERVICE_UNAVAILABLE,"session_labels_unavailable");
    let dir=dir.or_else(default_directory).ok_or_else(unavailable)?;
    let writing=change.is_some();
    let label=tokio::task::spawn_blocking(move||match change{Some(p)=>save(&dir,&k,p),None=>read(&dir,&k)}).await.map_err(|_|unavailable())?.map_err(|_|unavailable())?;
    Ok(ok(if writing{json!({"ok":true,"renamed":false,"label":label,"renameError":"Нативное переименование не выполнялось."})}else{json!({"label":label})}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn merge_explicit_empty_and_validate(){
        let old=patch(&json!({"project":" A ","goal":"old"})).unwrap();
        let next=merge(old,patch(&json!({"goal":""})).unwrap());
        assert_eq!(json!(next),json!({"project":"A","goal":""}));
        for value in [json!({"goal":null}),json!({"project":1}),json!({"stage":"a\u{0}b"}),json!({"goal":"x".repeat(1025)})]{assert!(patch(&value).is_err())}
    }
    #[test]
    fn the_owner_choice_is_kept_cleared_and_read_back(){
        let dir=tempfile::tempdir().unwrap();
        let store=dir.path().join("labels");
        let k=address_key("h","opencode","ses_1");
        assert!(patch(&json!({"startedBy":"maybe"})).is_err());
        save(&store,&k,patch(&json!({"startedBy":"agent","goal":"g"})).unwrap()).unwrap();
        let other=address_key("h","opencode","ses_2");
        let got=choices(&store,&[k.clone(),other]);
        assert_eq!(got.get(&k),Some(&herder::application::started_by::By::Agent));
        assert_eq!(got.len(),1);
        save(&store,&k,patch(&json!({"startedBy":""})).unwrap()).unwrap();
        assert!(choices(&store,std::slice::from_ref(&k)).is_empty(),"an empty choice is none");
        assert_eq!(read(&store,&k).unwrap().goal.as_deref(),Some("g"));
    }
    #[test]
    fn reconnect_keeps_label_hash_after_current_binding_is_verified(){
        let base=json!({"session_ref":"r","complete":true,"owner":{"instance_ref":"i","node_ref":"h","harness":"codex","native_session_id":"s"}});
        let k=key("h","codex","s",&base).unwrap();
        let mut different=base.clone();different["owner"]["instance_ref"]=json!("i2");
        assert_eq!(key("h","codex","s",&different).unwrap(),k);
        different=base.clone();different["session_ref"]=json!("r2");
        assert_eq!(key("h","codex","s",&different).unwrap(),k);
        assert!(key("foreign","codex","s",&base).is_none());
    }
}
