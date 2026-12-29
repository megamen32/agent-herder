//! Registry for owned child endpoints, not an authority store. All owner
//! operations take the authenticated principal and exact native address.
use super::super::owner_ipc::{OwnerChannel, OwnerDispatch, OwnerEvent};
use crate::{
    adapters::claude::native_questions::PendingQuestion,
    auth::identity::VerifiedPrincipal,
    domain::address::SessionAddress,
};
use std::{
    collections::{BTreeMap,BTreeSet},
    io,
    sync::{Arc,Mutex},
    thread,
    time::Duration,
};

struct Turn {
    channel: OwnerChannel,
    resolved: BTreeSet<String>,
}
type Shared = Arc<Mutex<Turn>>;

pub(in crate::adapters::claude) struct Registry {
    turns: Mutex<BTreeMap<(String,String),Shared>>,
    invalidate: Arc<dyn Fn()+Send+Sync>,
}
impl Registry {
    pub(in crate::adapters::claude) fn new(invalidate: Arc<dyn Fn()+Send+Sync>) -> Self {
        Self{turns:Mutex::new(BTreeMap::new()),invalidate}
    }

    pub(in crate::adapters::claude) fn register(&self, native:String, turn:String, channel:OwnerChannel) -> io::Result<()> {
        let mut turns=self.turns.lock().map_err(|_|io::ErrorKind::Other)?;
        turns.retain(|_,entry|entry.lock().is_ok_and(|entry|!entry.channel.is_closed()));
        if turns.len()>=128 || turns.contains_key(&(native.clone(),turn.clone())){
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let entry=Arc::new(Mutex::new(Turn{channel,resolved:BTreeSet::new()}));
        turns.insert((native,turn),Arc::clone(&entry));
        let invalidate=Arc::clone(&self.invalidate);
        // Only this actor reads the native endpoint. The mutex is released
        // while idle; owner reads and exact typed answer writes stay available.
        thread::spawn(move||loop{
            let changed={
                let Ok(mut entry)=entry.lock() else{return;};
                if entry.channel.is_closed(){return;}
                match entry.channel.ready(){
                    Ok(false)=>false,
                    Ok(true)=>match entry.channel.receive(){
                        Ok(Some(OwnerEvent::NativeResolved(id)))=>{entry.resolved.insert(id);true}
                        Ok(Some(_))=>true,
                        _=>{entry.channel.close();true}
                    },
                    Err(_)=>{entry.channel.close();true}
                }
            };
            if changed {invalidate();}
            else{thread::sleep(Duration::from_millis(20));}
        });
        Ok(())
    }

    fn exact(&self,address:&SessionAddress,turn:&str)->io::Result<Shared>{
        self.turns.lock().map_err(|_|io::ErrorKind::Other)?
            .get(&(address.native_session_id.clone(),turn.into())).cloned()
            .ok_or(io::ErrorKind::NotFound.into())
    }

    pub(in crate::adapters::claude) fn generation_for(&self,principal:&VerifiedPrincipal,address:&SessionAddress,turn:&str)->io::Result<String>{
        let entry=self.exact(address,turn)?;
        let entry=entry.lock().map_err(|_|io::ErrorKind::Other)?;
        entry.channel.generation_for(principal,address,turn).ok_or(io::ErrorKind::PermissionDenied.into())
    }

    pub(in crate::adapters::claude) fn pending(&self,principal:&VerifiedPrincipal,address:&SessionAddress,turn:&str,generation:&str)->io::Result<Vec<PendingQuestion>>{
        let entry=self.exact(address,turn)?;
        let entry=entry.lock().map_err(|_|io::ErrorKind::Other)?;
        if !entry.channel.scope_matches(principal,address,turn,generation){return Err(io::ErrorKind::PermissionDenied.into());}
        Ok(entry.channel.pending().cloned().collect())
    }

    pub(in crate::adapters::claude) fn answer(&self,principal:&VerifiedPrincipal,address:&SessionAddress,turn:&str,generation:&str,id:&str,selections:BTreeMap<String,Vec<String>>)->io::Result<OwnerDispatch>{
        let entry=self.exact(address,turn)?;
        let result=entry.lock().map_err(|_|io::ErrorKind::Other)?
            .channel.answer(principal,address,turn,generation,id,selections);
        if result.is_ok(){(self.invalidate)();}
        result
    }

    pub(in crate::adapters::claude) fn resolved(&self,principal:&VerifiedPrincipal,address:&SessionAddress,turn:&str,generation:&str,id:&str)->io::Result<bool>{
        let entry=self.exact(address,turn)?;
        let entry=entry.lock().map_err(|_|io::ErrorKind::Other)?;
        // Receipt identity must survive channel EOF, but cannot grant access.
        if !entry.channel.receipt_scope_matches(principal,address,turn,generation){return Err(io::ErrorKind::PermissionDenied.into());}
        Ok(entry.resolved.contains(id))
    }
}
impl Drop for Registry {
    fn drop(&mut self){
        if let Ok(turns)=self.turns.lock(){
            for entry in turns.values(){if let Ok(mut entry)=entry.lock(){entry.channel.close();}}
        }
    }
}
