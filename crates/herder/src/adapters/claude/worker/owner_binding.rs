//! Non-secret owner launch metadata. Only the authenticated protected-profile
//! constructor may install it. This metadata never grants access; the parent
//! owner API must independently verify the principal and native address before
//! an answer. Detached workers cannot mint a VerifiedPrincipal from this data.
use crate::{auth::identity::VerifiedPrincipal,domain::address::InstanceRef};
use serde::{Deserialize,Serialize};
use std::{path::Path,process::Command};

pub const OWNER_BINDING_ENV:&str="HERDER_CLAUDE_QUESTION_OWNER_BINDING";
const MAX_BINDING:usize=2048;

#[derive(Clone,Debug,Serialize,Deserialize,PartialEq,Eq)]
#[serde(deny_unknown_fields)]
pub struct OwnerLaunchBinding{
    principal:String,
    instance:InstanceRef,
}
fn valid(text:&str)->bool{
    !text.trim().is_empty()&&text.len()<=256&&!text.chars().any(char::is_control)
}
impl OwnerLaunchBinding{
    fn validate(&self)->Result<(),&'static str>{
        if !valid(&self.principal)||!valid(&self.instance.node.0)||!valid(&self.instance.instance_id){
            return Err("invalid owner launch metadata");
        }
        Ok(())
    }
    fn encode(&self)->Result<String,&'static str>{
        self.validate()?;
        let encoded=serde_json::to_string(self).map_err(|_|"invalid owner launch metadata")?;
        if encoded.len()>MAX_BINDING{return Err("invalid owner launch metadata");}
        Ok(encoded)
    }
    /// Reject mismatched runner arguments and duplicate/unknown fields.
    /// No default principal, node or instance exists.
    pub fn from_launch(raw:Option<&str>,args:&[String])->Result<Option<Self>,&'static str>{
        let Some(raw)=raw else{return Ok(None);};
        if raw.len()>MAX_BINDING{return Err("invalid owner launch metadata");}
        let value:Self=serde_json::from_str(raw).map_err(|_|"invalid owner launch metadata")?;
        value.validate()?;
        let expected=["--harness","claude","--node",value.instance.node.0.as_str(),
            "--instance",value.instance.instance_id.as_str()];
        if args.iter().map(String::as_str).ne(expected){
            return Err("owner launch metadata does not match exact runner");
        }
        Ok(Some(value))
    }
    pub(super) fn address(&self, native_session_id: String) -> crate::domain::address::SessionAddress {
        crate::domain::address::SessionAddress { instance: self.instance.clone(), native_session_id }
    }

    pub(super) fn principal_id(&self) -> &str { &self.principal }

    /// Recheck against the actual protected owner context; metadata alone
    /// does not grant event admission or access to the owner resource.
    pub fn matches_verified(&self,principal:&VerifiedPrincipal,instance:&InstanceRef)->bool{
        self.principal==principal.id.0&&&self.instance==instance
    }
    /// Carry only the already-validated metadata to the trusted detached
    /// worker. There is intentionally no method returning VerifiedPrincipal.
    pub fn forward_to_detached(&self,command:&mut Command)->Result<(),&'static str>{
        command.env_remove(OWNER_BINDING_ENV).env(OWNER_BINDING_ENV,self.encode()?);
        Ok(())
    }
}

/// The programs that hold the detached Claude worker, so the only ones that may get the owner metadata.
pub fn native_worker(executable:&Path)->bool{
    matches!(executable.file_name().and_then(|name|name.to_str()),Some("herder_claude_ahap"|"herder_native_stdio"))
}

/// Pure: a new runner takes over the owner metadata of a verified one only as the same native worker for exactly the
/// same instance: what a herder restart with that program would give it.
pub fn survives_swap(verified:bool,env:&[(String,String)],executable:&Path,args:&[String])->bool{
    let metadata=env.iter().filter(|(key,_)|key==OWNER_BINDING_ENV).collect::<Vec<_>>();
    verified && metadata.len()==1 && native_worker(executable)
        && OwnerLaunchBinding::from_launch(Some(&metadata[0].1),args).is_ok()
}

/// Called by the protected owner composition after it has verified the
/// profile. Ordinary AHAP router launches pass None. Profile-supplied values
/// of the reserved key are always removed, including duplicate entries.
pub fn install_verified_owner_metadata(
    env:&mut Vec<(String,String)>, principal:Option<&VerifiedPrincipal>,instance:&InstanceRef,
    native_claude_worker:bool,
)->Result<(),&'static str>{
    env.retain(|(name,_)|name!=OWNER_BINDING_ENV);
    if let Some(principal)=principal.filter(|_|native_claude_worker){
        let binding=OwnerLaunchBinding{principal:principal.id.0.clone(),instance:instance.clone()};
        env.push((OWNER_BINDING_ENV.into(),binding.encode()?));
    }
    Ok(())
}

#[cfg(test)]
mod tests{
    use super::*;
    use crate::{auth::identity::PrincipalId,domain::address::NodeRef};
    fn instance()->InstanceRef{InstanceRef{node:NodeRef("host".into()),instance_id:"instance".into()}}
    fn args()->Vec<String>{["--harness","claude","--node","host","--instance","instance"].map(str::to_owned).to_vec()}
    fn spoof()->Vec<(String,String)>{vec![("PATH".into(),"/usr/bin".into()),(OWNER_BINDING_ENV.into(),"untrusted".into()),(OWNER_BINDING_ENV.into(),"also-untrusted".into())]}
    #[test]
    fn metadata_survives_a_swap_only_for_the_same_verified_native_instance(){
        let mut env=vec![("PATH".into(),"/usr/bin".into())];
        let principal=VerifiedPrincipal{id:PrincipalId("verified".into())};
        assert!(!survives_swap(true,&env,Path::new("/b/herder_native_stdio"),&args()));
        install_verified_owner_metadata(&mut env,Some(&principal),&instance(),true).unwrap();
        let mut other=args();other[5]="other".into();
        for (verified,program,args,kept) in [
            (true,"/b/herder_native_stdio",args(),true),
            (true,"/b/herder_claude_ahap",args(),true),
            (false,"/b/herder_native_stdio",args(),false),
            (true,"/b/claude",args(),false),
            (true,"/b/herder_native_stdio",other,false),
        ]{assert_eq!(survives_swap(verified,&env,Path::new(program),&args),kept,"{verified} {program}");}
        assert!(!survives_swap(true,&spoof(),Path::new("/b/herder_native_stdio"),&args()));
    }
    #[test]
    fn only_verified_native_owner_can_install_reserved_launch_metadata(){
        let principal=VerifiedPrincipal{id:PrincipalId("verified".into())};
        for (verified,native) in [(None,true),(Some(&principal),false)]{
            let mut env=spoof();install_verified_owner_metadata(&mut env,verified,&instance(),native).unwrap();
            assert_eq!(env,vec![("PATH".into(),"/usr/bin".into())]);
        }
        let mut env=spoof();install_verified_owner_metadata(&mut env,Some(&principal),&instance(),true).unwrap();
        let data=env.iter().filter(|(key,_)|key==OWNER_BINDING_ENV).collect::<Vec<_>>();
        assert_eq!(data.len(),1);
        let binding=OwnerLaunchBinding::from_launch(Some(&data[0].1),&args()).unwrap().unwrap();
        assert_eq!(binding.principal,"verified");
        assert_eq!(binding.instance,instance());
        let mut wrong=args();wrong[3]="wrong-host".into();
        assert!(OwnerLaunchBinding::from_launch(Some(&data[0].1),&wrong).is_err());
        assert!(OwnerLaunchBinding::from_launch(Some("untrusted"),&args()).is_err());
        assert_eq!(OwnerLaunchBinding::from_launch(None,&args()).unwrap(),None);
        // No provider/owner credentials or IPC authorization are introduced.
        let mut command=Command::new("fixture");binding.forward_to_detached(&mut command).unwrap();
        assert_eq!(command.get_envs().filter(|(key,val)|key.to_str()==Some(OWNER_BINDING_ENV)&&val.is_some()).count(),1);
    }
}
