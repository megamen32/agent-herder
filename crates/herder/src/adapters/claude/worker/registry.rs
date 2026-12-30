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
const MAX_REGISTRY_ENTRIES: usize = 128;

pub(in crate::adapters::claude) struct Registry {
    turns: Mutex<BTreeMap<(String,String),Shared>>,
    resumed: Mutex<BTreeSet<(String,String)>>,
    invalidate: Arc<dyn Fn()+Send+Sync>,
}
impl Registry {
    pub(in crate::adapters::claude) fn new(invalidate: Arc<dyn Fn()+Send+Sync>) -> Self {
        Self{turns:Mutex::new(BTreeMap::new()),resumed:Mutex::new(BTreeSet::new()),invalidate}
    }

    /// The one recovery decision about a turn's entry. A turn this runner
    /// already resumed, or one whose helper channel is still open, must never
    /// start a second process. The closed entry of a proven-dead process
    /// yields exactly one resume and is replaced by the new generation.
    fn resumable(resumed_here:bool,has_entry:bool,entry_closed:bool)->bool{
        !resumed_here&&(!has_entry||entry_closed)
    }

    /// Grants the turn's single resume of this runner: removes the dead
    /// process's closed entry so the resumed generation registers in its
    /// place, and remembers that the resume was spent. False means the
    /// caller must not start a second process.
    pub(in crate::adapters::claude) fn claim_resume(&self,native:&str,turn:&str)->io::Result<bool>{
        let key=(native.to_owned(),turn.to_owned());
        let resumed_here=self.resumed.lock().map_err(|_|io::ErrorKind::Other)?.contains(&key);
        let mut turns=self.turns.lock().map_err(|_|io::ErrorKind::Other)?;
        let has_entry=turns.contains_key(&key);
        let entry_closed=turns.get(&key).is_some_and(|entry|
            entry.lock().map(|row|row.channel.is_closed()).unwrap_or(false));
        if !Self::resumable(resumed_here,has_entry,entry_closed){return Ok(false);}
        turns.remove(&key);
        drop(turns);
        let mut resumed = self.resumed.lock().map_err(|_|io::ErrorKind::Other)?;
        if resumed.len() >= MAX_REGISTRY_ENTRIES {
            if let Some(oldest) = resumed.iter().next().cloned() {
                resumed.remove(&oldest);
            }
        }
        resumed.insert(key);
        Ok(true)
    }

    pub(in crate::adapters::claude) fn register(&self, native:String, turn:String, channel:OwnerChannel) -> io::Result<()> {
        let mut turns=self.turns.lock().map_err(|_|io::ErrorKind::Other)?;
        // Preserve exact recently resolved receipts after child EOF. Only
        // evict closed entries at the bounded registry capacity.
        if turns.len()>=MAX_REGISTRY_ENTRIES {
            if let Some(key)=turns.iter().find_map(|(key,entry)|
                entry.lock().ok().filter(|row|row.channel.is_closed()).map(|_|key.clone())){
                turns.remove(&key);
            }
        }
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

    pub(super) fn list_from_launch(&self,launch:&super::super::owner_binding::OwnerLaunchBinding)->io::Result<Vec<serde_json::Value>>{
        let turns=self.turns.lock().map_err(|_|io::ErrorKind::Other)?;
        let mut rows=Vec::new();
        for ((native,_),turn) in turns.iter(){
            let turn=turn.lock().map_err(|_|io::ErrorKind::Other)?;
            if !turn.channel.launch_matches(launch)||turn.channel.is_closed(){continue;}
            for question in turn.channel.pending(){
                rows.push(serde_json::json!({"native_session_id":native,"question":question}));
            }
        }
        Ok(rows)
    }

    fn from_launch(&self,launch:&super::super::owner_binding::OwnerLaunchBinding,native:&str,id:&str)->io::Result<Shared>{
        let turns=self.turns.lock().map_err(|_|io::ErrorKind::Other)?;
        let mut found=None;
        for ((candidate,_),turn) in turns.iter(){
            if candidate!=native{continue;}
            let entry=turn.lock().map_err(|_|io::ErrorKind::Other)?;
            if entry.channel.launch_matches(launch)&&entry.channel.has_seen(id){
                if found.is_some(){return Err(io::ErrorKind::InvalidData.into());}
                found=Some(Arc::clone(turn));
            }
        }
        found.ok_or(io::ErrorKind::NotFound.into())
    }

    pub(super) fn answer_from_launch(&self,launch:&super::super::owner_binding::OwnerLaunchBinding,native:&str,id:&str,selections:BTreeMap<String,Vec<String>>)->io::Result<OwnerDispatch>{
        let entry=self.from_launch(launch,native,id)?;
        let result=entry.lock().map_err(|_|io::ErrorKind::Other)?
            .channel.answer_from_launch(launch,id,selections);
        if result.is_ok(){(self.invalidate)();}
        result
    }

    pub(super) fn receipt_from_launch(&self,launch:&super::super::owner_binding::OwnerLaunchBinding,native:&str,id:&str)->io::Result<bool>{
        let entry=self.from_launch(launch,native,id)?;
        let entry=entry.lock().map_err(|_|io::ErrorKind::Other)?;
        Ok(entry.resolved.contains(id))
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

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn only_a_dead_process_entry_yields_the_one_resume(){
        for (resumed,entry,closed,expected) in [
            (false,false,false,true),   // no entry: a fresh runner resumes its cut turns
            (false,true,true,true),     // the closed entry of the dead process: one resume
            (false,true,false,false),   // an open channel: the helper still lives
            (true,false,false,false),   // already resumed here: never a second process
            (true,true,true,false),
        ]{
            assert_eq!(Registry::resumable(resumed,entry,closed),expected);
        }
    }
}

#[cfg(test)]
mod resumed_capacity_tests {
    use super::*;

    #[test]
    fn resumed_claims_are_bounded() {
        let registry = Registry::new(Arc::new(|| {}));
        for index in 0..(MAX_REGISTRY_ENTRIES + 1) {
            assert!(registry.claim_resume("native", &format!("turn-{index}" )format!("turn-{index}")).unwrap());
        }
        assert_eq!(registry.resumed.lock().unwrap().len(), MAX_REGISTRY_ENTRIES);
    }
}
