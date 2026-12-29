//! Specific Codex 0.180.0 item/tool/requestUserInput server requests only.
//! Wire reference: rust-v0.180.0 app-server-protocol ToolRequestUserInputParams,
//! ToolRequestUserInputResponse and ServerRequestResolvedNotification schemas,
//! and app-server-test-client/src/request_user_input.rs (labels/user_note).
use super::*;
use sha2::{Digest,Sha256};
use std::collections::{BTreeMap,BTreeSet};
use std::sync::mpsc::TryRecvError;

const METHOD: &str = "item/tool/requestUserInput";
const MAX_PENDING: usize = 256;
const MAX_SETTLED: usize = 4096;

#[derive(Clone,Debug,PartialEq,Eq)]
struct Field {
    id:String,
    text:String,
    options:Vec<String>,
    free:bool,
}
#[derive(Clone,Debug,PartialEq,Eq)]
struct Pending {
    id:Value,
    thread:String,
    turn:String,
    item:String,
    blocking:bool,
    secret:bool,
    fields:Vec<Field>,
}
fn text(v:&Value,max:usize)->Option<&str> {
    v.as_str().filter(|s| !s.trim().is_empty() && s.len()<=max)
}
fn wire_id(v:&Value)->bool { v.as_i64().is_some() || text(v,256).is_some() }
fn optional_bool(v:&Value,key:&str)->Option<bool> {
    match v.get(key) { None=>Some(false),Some(v)=>v.as_bool() }
}
pub(super) fn may_change_questions(event:&Value)->bool {
    matches!(event["method"].as_str(),Some(METHOD|"serverRequest/resolved"|"turn/completed"))
}
fn parse(event:&Value)->Option<Pending> {
    if event["method"]!=METHOD || !wire_id(&event["id"]) {return None;}
    let p=&event["params"];
    let qs=p["questions"].as_array()?;
    if qs.is_empty() || qs.len()>20 {return None;}
    let mut ids=BTreeSet::new();
    let mut fields=Vec::new();
    let mut secret=false;
    for q in qs {
        let id=text(&q["id"],256)?.to_owned();
        if !ids.insert(id.clone()) {return None;}
        q["header"].as_str()?;
        let private=optional_bool(q,"isSecret")?;
        secret |= private;
        let free=optional_bool(q,"isOther")?;
        // Never retain a secret question's content or labels in the inbox.
        if private {continue;}
        let prompt=text(&q["question"],4096)?.to_owned();
        let mut options=Vec::new();
        if !q["options"].is_null() {
            let qs=q["options"].as_array()?;
            if qs.len()>20 {return None;}
            for o in qs {
                let label=text(&o["label"],256)?.to_owned();
                o["description"].as_str()?;
                if options.contains(&label) {return None;}
                options.push(label);
            }
        }
        let free=free || options.is_empty();
        fields.push(Field{id,text:prompt,options,free});
    }
    if secret {fields.clear();}
    Some(Pending {
        id:event["id"].clone(),thread:text(&p["threadId"],512)?.to_owned(),
        turn:text(&p["turnId"],512)?.to_owned(),item:text(&p["itemId"],512)?.to_owned(),
        blocking:p["isBlocking"].as_bool()?,secret,fields,
    })
}

#[cfg(not(windows))]
fn connection_epoch() -> io::Result<String> {
    crate::process::remote::random_id()
}

#[cfg(windows)]
fn connection_epoch() -> io::Result<String> {
    // Use the OS CSPRNG, as in the native owned-stdio nonce witness. No
    // entropy fallback can create a replayable connection identifier.
    use std::{ffi::c_void, ptr::null_mut};
    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptGenRandom(algorithm: *mut c_void, bytes: *mut u8, size: u32, flags: u32) -> i32;
    }
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 2;
    let mut bytes = [0u8; 32];
    if unsafe { BCryptGenRandom(null_mut(), bytes.as_mut_ptr(), bytes.len() as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG) } != 0 {
        return Err(io::Error::other("Codex connection entropy unavailable"));
    }
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub(super) struct Inbox {
    epoch:Option<String>,
    pending:BTreeMap<String,Pending>,
    settled:BTreeSet<String>,
    disabled:bool,
}
impl Inbox {
    pub(super) fn new()->Self {
        Self{epoch:connection_epoch().ok(),pending:BTreeMap::new(),settled:BTreeSet::new(),disabled:false}
    }
    fn token(&self,p:&Pending)->Option<String> {
        let bytes=serde_json::to_vec(&json!([self.epoch.as_deref()?,p.id,p.thread,p.turn,p.item])).ok()?;
        let digest=Sha256::digest(bytes);
        let hex=digest.iter().map(|b|format!("{b:02x}")).collect::<String>();
        Some(format!("codex:{hex}"))
    }
    fn close(&mut self,token:&str) {
        self.pending.remove(token);
        if self.settled.len()>=MAX_SETTLED {self.disable();return;}
        self.settled.insert(token.to_owned());
    }
    pub(super) fn disable(&mut self) {
        self.pending.clear();
        self.disabled=true;
    }
    pub(super) fn observe(&mut self,event:&Value) {
        if self.disabled {return;}
        if event["method"]==METHOD {
            let Some(p)=parse(event) else {return;};
            let Some(token)=self.token(&p) else {self.disable();return;};
            if self.settled.contains(&token) {return;}
            if let Some(old)=self.pending.get(&token) {
                if old!=&p {self.close(&token);}
                return;
            }
            // One outstanding server id at a time on this exact connection.
            if let Some(other)=self.pending.iter().find(|(_,old)|old.id==p.id).map(|(key,_)|key.clone()) {
                self.close(&other);self.close(&token);return;
            }
            if self.pending.len()>=MAX_PENDING {self.disable();return;}
            self.pending.insert(token,p);
        } else {
            let params=&event["params"];
            let closed:Vec<_>=self.pending.iter().filter(|(_,p)| {
                params["threadId"]==p.thread && match event["method"].as_str() {
                    Some("serverRequest/resolved")=>params["requestId"]==p.id,
                    Some("turn/completed")=>params["turn"]["id"]==p.turn,
                    _=>false,
                }
            }).map(|(key,_)|key.clone()).collect();
            for key in closed {self.close(&key);}
        }
    }
    fn display(&self)->Vec<Value> {
        self.pending.iter().map(|(token,p)|{
            let mut item=json!({"id":token,"thread_id":p.thread,"kind":if p.secret {"secret"} else {"user"},
                "blocking":p.blocking,"read_only":p.secret,"source":"codex","status":"pending"});
            if !p.secret {
                item["fields"]=json!(p.fields.iter().map(|f|json!({"id":f.id,"question":f.text,"options":f.options,"allow_free_text":f.free})).collect::<Vec<_>>());
            }
            item
        }).collect()
    }
    fn prepare(&mut self,token:&str,thread:&str,answers:&BTreeMap<String,String>)->Result<(Value,String,Value),&'static str> {
        let p=self.pending.get(token).ok_or("codex_question_not_pending")?;
        if self.disabled || p.thread!=thread || p.secret || p.fields.len()!=answers.len() {return Err("invalid_codex_question_answer");}
        let mut wire=serde_json::Map::new();
        for f in &p.fields {
            let answer=answers.get(&f.id).map(|v|v.trim()).filter(|v|!v.is_empty()&&v.len()<=4096).ok_or("invalid_codex_question_answer")?;
            let answer=if f.options.iter().any(|label|label==answer) {answer.to_owned()}
                else if f.free {format!("user_note: {answer}")}
                else {return Err("invalid_codex_question_answer");};
            wire.insert(f.id.clone(),json!({"answers":[answer]}));
        }
        let id=p.id.clone();let thread=p.thread.clone();
        let payload=json!({"id":id,"result":{"answers":wire}});
        // Consume before the one write; a lost acknowledgement must not replay.
        self.close(token);
        crate::mcp::catalog_watch::question_changed();
        Ok((id,thread,payload))
    }
}
impl CodexConnection {
    pub(super) fn remember_notification(&mut self,event:Value) {
        self.user_input.observe(&event);
        self.notifications.push(event);
    }
    fn poll_user_input(&mut self)->Result<(),&'static str> {
        if self.unavailable() {self.user_input.disable();return Err("codex_question_source_unavailable");}
        // No new native RPC or process. Drain observations already delivered to
        // this reader only, outside an in-flight request.
        for _ in 0..2048 {
            match self.incoming.try_recv() {
                Ok(Ok(event)) if event["method"].is_string()=>self.remember_notification(event),
                Ok(Ok(_))=>{}, // late result, never a request to answer
                Err(TryRecvError::Empty)=>return if self.user_input.disabled {Err("codex_question_source_unavailable")} else {Ok(())},
                Ok(Err(_))|Err(TryRecvError::Disconnected)=>{
                    self.outgoing.take();self.user_input.disable();return Err("codex_question_source_unavailable");
                }
            }
        }
        Err("codex_question_source_busy")
    }
    pub(in crate::adapters::codex) fn pending_user_input(&mut self)->Result<Vec<Value>,&'static str> {
        self.poll_user_input()?;
        Ok(self.user_input.display())
    }
    pub(in crate::adapters::codex) fn answer_user_input(&mut self,token:&str,thread:&str,answers:&BTreeMap<String,String>,timeout:Duration)->Result<bool,&'static str> {
        self.poll_user_input()?;
        let (id,thread,payload)=self.user_input.prepare(token,thread,answers)?;
        let text=serde_json::to_string(&payload).map_err(|_|"invalid_codex_question_answer")?;
        let deadline=Instant::now().checked_add(timeout).ok_or("codex_question_source_unavailable")?;
        let resolved=|event:&Value|event["method"]=="serverRequest/resolved" && event["params"]["threadId"]==thread && event["params"]["requestId"]==id;
        // A server may reuse a resolved id. An old buffered resolution is
        // never the acknowledgement of this new response.
        self.notifications.retain(|event|!resolved(event));
        self.send(text,Some(deadline),|source|RpcError::NotificationWrite{method:"item/tool/requestUserInput response".into(),source})
            .map_err(|_|"codex_question_submission_unconfirmed")?;
        // A server resolution is not an approval or proof of answer text. A
        // successful write without this event is explicitly not confirmed.
        Ok(self.wait_notification(deadline.saturating_duration_since(Instant::now()),resolved).is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn question()->Value {
        json!({"id":8,"method":METHOD,"params":{"threadId":"thread","turnId":"turn","itemId":"item","isBlocking":true,
            "questions":[{"id":"q","header":"Question","question":"Which?","options":[{"label":"A","description":"A"}]}]}})
    }
    #[cfg(windows)]
    #[test]
    fn windows_connection_epoch_is_native_and_distinct() {
        let first = connection_epoch().expect("Windows OS entropy unavailable");
        let second = connection_epoch().expect("Windows OS entropy unavailable");
        assert!(first.len() == 64 && first.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert!(second.len() == 64 && second.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert!(first != second, "OS entropy repeated a connection epoch");
    }

    #[test]
    fn exact_connection_epoch_and_native_resolution_invalidate_tokens() {
        let q=question();
        let mut a=Inbox::new();
        let mut b=Inbox::new();
        a.observe(&q);b.observe(&q);
        let token=a.display()[0]["id"].as_str().unwrap().to_owned();
        assert_ne!(b.display()[0]["id"],token);
        let answers=BTreeMap::from([("q".into(),"A".into())]);
        assert!(b.prepare(&token,"thread",&answers).is_err());
        a.observe(&json!({"method":"serverRequest/resolved","params":{"threadId":"foreign","requestId":8}}));
        assert_eq!(a.display().len(),1);
        a.observe(&json!({"method":"serverRequest/resolved","params":{"threadId":"thread","requestId":8}}));
        assert!(a.display().is_empty());
        a.observe(&q);
        assert!(a.prepare(&token,"thread",&answers).is_err());
        let next=b.display()[0]["id"].as_str().unwrap().to_owned();
        b.disable();
        assert!(b.prepare(&next,"thread",&answers).is_err());
    }
}
