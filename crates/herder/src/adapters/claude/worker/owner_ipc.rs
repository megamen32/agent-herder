//! Anonymous per-spawn control channel for an already-authorized owner.
//! Neither endpoint listens on a filesystem or network address. The owner
//! authority supplies a VerifiedPrincipal and exact SessionAddress, never
//! values asserted by the detached worker or HTTP caller. No bearer token,
//! authority DB access, or permission grant is transmitted to the child.
use crate::{
    adapters::claude::native_questions::{ControlEvent,DispatchOutcome,PendingQuestion,QuestionScope},
    auth::identity::VerifiedPrincipal,
    domain::address::SessionAddress,
};
use serde::{Deserialize,Serialize,de::DeserializeOwned};
use sha2::{Digest,Sha256};
use std::{
    collections::{BTreeMap,BTreeSet},env,
    io::{self,BufRead,BufReader,Read,Write},
    os::{fd::{AsRawFd,FromRawFd,RawFd},unix::{net::UnixStream,process::CommandExt}},
    process::{Child,Command},
    time::Duration,
};

pub(super) const GENERATION_ENV:&str="HERDER_CLAUDE_QUESTION_GENERATION";
pub(super) const FD_ENV:&str="HERDER_CLAUDE_QUESTION_IPC_FD";
const MAX_FRAME:usize=64*1024;
const MAX_PENDING:usize=8;
const MAX_QUESTIONS:usize=128;
type Result<T>=io::Result<T>;
type Selections=BTreeMap<String,Vec<String>>;

fn invalid()->io::Error{io::Error::new(io::ErrorKind::InvalidData,"invalid owner question control frame")}
fn denied()->io::Error{io::Error::new(io::ErrorKind::PermissionDenied,"owner question binding mismatch")}
fn valid(value:&str,max:usize)->bool{
    !value.trim().is_empty()&&value.len()<=max&&!value.chars().any(char::is_control)
}
fn valid_question_id(value:&str)->bool{
    value.strip_prefix("claude:").is_some_and(|id|id.len()==64&&id.bytes().all(|b|b.is_ascii_hexdigit()))
}

/// Internal server-derived binding, not a credential and not user-settable
/// through this module's API. The child receives it only on the inherited FD.
#[derive(Clone,Debug,Serialize,Deserialize,PartialEq,Eq)]
#[serde(deny_unknown_fields)]
struct Binding{
    principal:String,
    address:SessionAddress,
    turn:String,
    generation:String,
}
impl Binding{
    fn new(principal:&VerifiedPrincipal,address:&SessionAddress,turn:&str,generation:&str)->Result<Self>{
        let value=Self{principal:principal.id.0.clone(),address:address.clone(),turn:turn.into(),generation:generation.into()};
        value.validate()?;
        Ok(value)
    }
    fn validate(&self)->Result<()>{
        if [&self.principal,&self.address.instance.node.0,&self.address.instance.instance_id,
            &self.address.native_session_id,&self.turn,&self.generation].iter().any(|value|!valid(value,256))
            ||serde_json::to_string(&self.address.instance).map_err(|_|denied())?.len()>512{
            return Err(denied());
        }
        Ok(())
    }
    fn id(&self)->Result<String>{
        let bytes=serde_json::to_vec(self).map_err(|_|invalid())?;
        Ok(Sha256::digest(bytes).iter().map(|b|format!("{b:02x}")).collect())
    }
    fn dispatcher_scope(&self)->QuestionScope{
        QuestionScope{principal:self.principal.clone(),
            instance:serde_json::to_string(&self.address.instance).expect("typed instance"),
            session:self.address.native_session_id.clone(),turn:self.turn.clone(),
            connection:self.generation.clone()}
    }
}
#[derive(Serialize,Deserialize)]
#[serde(tag="kind",rename_all="snake_case",deny_unknown_fields)]
enum ParentFrame{
    Bind{scope:Binding},
    Start{binding:String},
    Answer{binding:String,id:String,selections:Selections},
    Decline{binding:String,id:String},
}
#[derive(Serialize,Deserialize)]
#[serde(tag="kind",rename_all="snake_case",deny_unknown_fields)]
enum ChildFrame{
    Bound{binding:String},
    Pending{binding:String,question:PendingQuestion},
    Submitted{binding:String,id:String,outcome:DispatchOutcome},
    Resolved{binding:String,id:String},
    Cancelled{binding:String,id:String},
}

/// One descriptor per endpoint. BufReader has no duplicated writer handle.
struct Pipe(BufReader<UnixStream>);
impl Pipe{
    fn new(socket:UnixStream)->Self{Self(BufReader::new(socket))}
    fn timeouts(&self,value:Option<Duration>)->Result<()>{
        self.0.get_ref().set_read_timeout(value)?;
        self.0.get_ref().set_write_timeout(value)
    }
    fn send<T:Serialize>(&mut self,frame:&T)->Result<()>{
        let mut bytes=serde_json::to_vec(frame).map_err(|_|invalid())?;
        if bytes.len()>=MAX_FRAME{return Err(invalid());}
        bytes.push(b'\n');
        self.0.get_mut().write_all(&bytes)?;
        self.0.get_mut().flush()
    }
    fn receive<T:DeserializeOwned>(&mut self)->Result<Option<T>>{
        let mut bytes=Vec::new();
        (&mut self.0).take((MAX_FRAME+1) as u64).read_until(b'\n',&mut bytes)?;
        if bytes.is_empty(){return Ok(None);}
        if bytes.len()>MAX_FRAME||bytes.last()!=Some(&b'\n'){return Err(invalid());}
        serde_json::from_slice(&bytes).map(Some).map_err(|_|invalid())
    }
    fn ready(&self) -> Result<bool> {
        if !self.0.buffer().is_empty() { return Ok(true); }
        let mut fd = libc::pollfd { fd:self.0.get_ref().as_raw_fd(), events:libc::POLLIN, revents:0 };
        let rc = unsafe { libc::poll(&mut fd, 1, 0) };
        if rc < 0 { return Err(io::Error::last_os_error()); }
        Ok(rc > 0)
    }
    fn close(&self){let _=self.0.get_ref().shutdown(std::net::Shutdown::Both);}
}
fn cloexec(fd:RawFd)->Result<()>{
    let flags=unsafe{libc::fcntl(fd,libc::F_GETFD)};
    if flags<0||unsafe{libc::fcntl(fd,libc::F_SETFD,flags|libc::FD_CLOEXEC)}<0{
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
fn ensure_cloexec(fd:RawFd)->Result<()>{
    let flags=unsafe{libc::fcntl(fd,libc::F_GETFD)};
    if flags<0||flags&libc::FD_CLOEXEC==0{return Err(denied());}
    Ok(())
}

#[derive(Clone,Debug,PartialEq,Eq)]
pub enum OwnerEvent{
    Pending(PendingQuestion),
    Submitted{id:String,outcome:DispatchOutcome},
    NativeResolved(String),
    NativeCancelled(String),
}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum OwnerDispatch{
    QueuedAwaitingChild,
    IpcWriteUnconfirmed,
}

/// Distinguish a definite pre-exec failure from an ambiguous post-spawn
/// handshake. The latter must not roll back durable input admission.
pub(super) enum SpawnFailure {
    BeforeSpawn(io::Error),
    AfterSpawn(io::Error),
}
impl From<io::Error> for SpawnFailure {
    fn from(error:io::Error)->Self{Self::BeforeSpawn(error)}
}
impl SpawnFailure {
    fn into_error(self)->io::Error{
        match self {Self::BeforeSpawn(e)|Self::AfterSpawn(e)=>e}
    }
}

/// Only the owner API retains this endpoint and projection. An IPC write is
/// not a native acceptance; a verified worker receipt is a separate event.
pub struct OwnerChannel{
    pipe:Pipe,
    scope:Binding,
    binding:String,
    pending:BTreeMap<String,PendingQuestion>,
    inflight:BTreeSet<String>,
    submitted:BTreeSet<String>,
    seen:BTreeSet<String>,
    closed:bool,
}
impl OwnerChannel{
    /// Spawn only from an already-authorized owner context, never from a
    /// request's claimed identity. The caller supplies its existing exact
    /// session/turn/generation and trusted executable/arguments. On failure
    /// only this actual child is stopped.
    pub fn spawn(
        command:Command, principal:&VerifiedPrincipal,address:&SessionAddress,turn:&str,generation:&str,
    )->Result<(Self,Child)>{
        Self::spawn_scope(command, Binding::new(principal,address,turn,generation)?).map_err(SpawnFailure::into_error)
    }

    // The already-owned runner may bind its own child without minting a
    // VerifiedPrincipal. This metadata never authorizes a list or answer.
    pub(super) fn spawn_for_launch(
        command: Command, launch: &super::owner_binding::OwnerLaunchBinding,
        native: &str, turn: &str, generation: &str,
    ) -> std::result::Result<(Self, Child),SpawnFailure> {
        let scope = Binding {
            principal: launch.principal_id().into(),
            address: launch.address(native.into()),
            turn: turn.into(), generation: generation.into(),
        };
        scope.validate()?;
        Self::spawn_scope(command, scope)
    }

    fn spawn_scope(mut command: Command, scope: Binding) -> std::result::Result<(Self, Child),SpawnFailure> {
        let binding=scope.id()?;
        let (parent,child)=UnixStream::pair()?;
        ensure_cloexec(parent.as_raw_fd())?;
        ensure_cloexec(child.as_raw_fd())?;
        let fd=child.as_raw_fd();
        // Preserve the usual worker spawn boundary. The FD number is only
        // metadata; no owner token or new authentication material is added.
        crate::child_env::strip_owner_credentials(&mut command);
        command.env(FD_ENV,fd.to_string()).env(GENERATION_ENV,&scope.generation);
        // SAFETY: after fork and before exec, only fcntl on the single owned
        // child descriptor. The parent socket stays CLOEXEC; no other FD's
        // flags are changed. Consuming Command closes the child end in parent.
        unsafe{command.pre_exec(move||{
            let fd=child.as_raw_fd();
            let flags=libc::fcntl(fd,libc::F_GETFD);
            if flags<0||libc::fcntl(fd,libc::F_SETFD,flags&!libc::FD_CLOEXEC)<0{
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });}
        let mut child=command.spawn()?;
        drop(command);
        let mut pipe=Pipe::new(parent);
        let handshake=(||->Result<()>{
            pipe.timeouts(Some(Duration::from_secs(5)))?;
            pipe.send(&ParentFrame::Bind{scope:scope.clone()})?;
            match pipe.receive::<ChildFrame>()?{
                Some(ChildFrame::Bound{binding:response}) if response==binding=>{},
                _=>return Err(denied()),
            }
            pipe.timeouts(Some(Duration::from_secs(2)))?;
            // The child must not start native CLI until the parent saw its
            // exact binding witness and sent this final complete frame.
            pipe.send(&ParentFrame::Start{binding:binding.clone()})
        })();
        if let Err(error)=handshake{
            pipe.close();
            let _=child.kill();
            let _=child.wait();
            return Err(SpawnFailure::AfterSpawn(error));
        }
        Ok((Self{pipe,scope,binding,pending:BTreeMap::new(),inflight:BTreeSet::new(),
            submitted:BTreeSet::new(),seen:BTreeSet::new(),closed:false},child))
    }
    pub fn pending(&self)->impl Iterator<Item=&PendingQuestion>{self.pending.values()}
    pub(super) fn launch_matches(&self,launch:&super::owner_binding::OwnerLaunchBinding)->bool{
        self.scope.principal==launch.principal_id()
            && self.scope.address==launch.address(self.scope.address.native_session_id.clone())
    }
    pub(super) fn has_seen(&self,id:&str)->bool{self.seen.contains(id)}
    // The verified parent is the authority for this private stdio call.
    // The worker only checks its own exact launch/child binding.
    pub(super) fn answer_from_launch(&mut self,launch:&super::owner_binding::OwnerLaunchBinding,id:&str,selections:Selections)->Result<OwnerDispatch>{
        if self.closed||!self.launch_matches(launch){return Err(denied());}
        let pending=self.pending.get(id).ok_or_else(denied)?;
        if !valid_selections(pending,&selections){return Err(invalid());}
        self.dispatch(id,ParentFrame::Answer{binding:self.binding.clone(),id:id.into(),selections})
    }
    pub(super) fn ready(&self) -> Result<bool> { self.pipe.ready() }
    pub(super) fn scope_matches(&self, principal:&VerifiedPrincipal, address:&SessionAddress, turn:&str,generation:&str)->bool {
        self.exact_owner(principal,address,turn,generation).is_ok()
    }
    pub(super) fn generation_for(&self,principal:&VerifiedPrincipal,address:&SessionAddress,turn:&str)->Option<String>{
        (!self.closed && self.scope.principal==principal.id.0 && &self.scope.address==address && self.scope.turn==turn)
            .then(||self.scope.generation.clone())
    }
    pub(super) fn receipt_scope_matches(&self,principal:&VerifiedPrincipal,address:&SessionAddress,turn:&str,generation:&str)->bool {
        Binding::new(principal,address,turn,generation).is_ok_and(|scope|scope==self.scope)
    }
    pub(super) fn is_closed(&self)->bool { self.closed }

    pub fn receive(&mut self)->Result<Option<OwnerEvent>>{
        let result=self.receive_inner();
        if result.is_err()||matches!(&result,Ok(None)){self.close();}
        result
    }
    fn receive_inner(&mut self)->Result<Option<OwnerEvent>>{
        if self.closed{return Ok(None);}
        let Some(frame)=self.pipe.receive::<ChildFrame>()? else{return Ok(None);};
        let event=match frame{
            ChildFrame::Bound{..}=>return Err(invalid()),
            ChildFrame::Pending{binding,question} if binding==self.binding=>{
                if !valid_question_id(&question.id)||self.pending.len()>=MAX_PENDING
                    ||self.seen.len()>=MAX_QUESTIONS||!self.seen.insert(question.id.clone()){
                    return Err(invalid());
                }
                // Validate the same typed form before exposing it as actionable.
                if !valid_form(&question){return Err(invalid());}
                self.pending.insert(question.id.clone(),question.clone());
                OwnerEvent::Pending(question)
            }
            ChildFrame::Submitted{binding,id,outcome} if binding==self.binding=>{
                if !self.inflight.remove(&id)||!self.submitted.insert(id.clone()){return Err(invalid());}
                OwnerEvent::Submitted{id,outcome}
            }
            ChildFrame::Resolved{binding,id} if binding==self.binding=>{
                if !self.submitted.remove(&id){return Err(invalid());}
                OwnerEvent::NativeResolved(id)
            }
            ChildFrame::Cancelled{binding,id} if binding==self.binding=>{
                if self.pending.remove(&id).is_none()&&!self.inflight.remove(&id)&&!self.submitted.remove(&id){
                    return Err(invalid());
                }
                OwnerEvent::NativeCancelled(id)
            }
            _=>return Err(denied()),
        };
        Ok(Some(event))
    }

    fn exact_owner(&self,principal:&VerifiedPrincipal,address:&SessionAddress,turn:&str,generation:&str)->Result<()>{
        if self.closed||Binding::new(principal,address,turn,generation)?!=self.scope{return Err(denied());}
        Ok(())
    }
    pub fn answer(&mut self,principal:&VerifiedPrincipal,address:&SessionAddress,turn:&str,generation:&str,id:&str,selections:Selections)->Result<OwnerDispatch>{
        self.exact_owner(principal,address,turn,generation)?;
        let pending=self.pending.get(id).ok_or_else(denied)?;
        if !valid_selections(pending,&selections){return Err(invalid());}
        self.dispatch(id,ParentFrame::Answer{binding:self.binding.clone(),id:id.into(),selections})
    }
    pub fn decline(&mut self,principal:&VerifiedPrincipal,address:&SessionAddress,turn:&str,generation:&str,id:&str)->Result<OwnerDispatch>{
        self.exact_owner(principal,address,turn,generation)?;
        self.dispatch(id,ParentFrame::Decline{binding:self.binding.clone(),id:id.into()})
    }
    fn dispatch(&mut self,id:&str,frame:ParentFrame)->Result<OwnerDispatch>{
        if self.pending.remove(id).is_none(){return Err(denied());}
        self.inflight.insert(id.into());
        // Retire before writing because a partial IPC frame is not proof of
        // absence. Native result and write outcome remain separate.
        Ok(match self.pipe.send(&frame){
            Ok(())=>OwnerDispatch::QueuedAwaitingChild,
            Err(_)=>OwnerDispatch::IpcWriteUnconfirmed,
        })
    }
    pub fn close(&mut self){
        self.pipe.close();self.closed=true;self.pending.clear();self.inflight.clear();self.submitted.clear();
    }
}

fn valid_form(form:&PendingQuestion)->bool{
    let mut ids=BTreeSet::new();
    let mut questions=BTreeSet::new();
    (1..=4).contains(&form.fields.len())&&form.fields.iter().all(|field|
        valid(&field.id,32)&&ids.insert(&field.id)&&valid(&field.question,4096)&&valid(&field.header,128)
        &&questions.insert(&field.question)&&!field.allow_free_text&&(2..=4).contains(&field.options.len())
        &&field.descriptions.len()==field.options.len()&&field.descriptions.iter().all(|description|valid(description,4096))
        &&field.options.iter().all(|label|
            valid(label,256)&&(!field.multi_select||!label.contains(',')))
        &&field.options.iter().collect::<BTreeSet<_>>().len()==field.options.len())
}
fn valid_selections(form:&PendingQuestion,selections:&Selections)->bool{
    selections.len()==form.fields.len()&&form.fields.iter().all(|field|
        selections.get(&field.id).is_some_and(|labels|!labels.is_empty()&&(field.multi_select||labels.len()==1)
            &&labels.iter().collect::<BTreeSet<_>>().len()==labels.len()&&labels.iter().all(|label|field.options.contains(label))))
}

#[derive(Debug,PartialEq,Eq)]
pub enum OwnerCommand{
    Answer{id:String,selections:Selections},
    Decline{id:String},
}
pub struct ChildChannel{
    pipe:Pipe,
    scope:Binding,
    binding:String,
    pending:BTreeMap<String,PendingQuestion>,
    inflight:BTreeSet<String>,
    submitted:BTreeSet<String>,
    seen:BTreeSet<String>,
}
impl ChildChannel{
    /// # Safety
    /// Only call in the trusted detached-worker entry point reached by
    /// OwnerChannel::spawn: that invocation owns the inherited descriptor.
    /// Never adopt a descriptor named by an untrusted request or arbitrary
    /// CLI argument. The expected address/turn/generation must already come
    /// from that exact worker's bound launch state.
    pub unsafe fn from_inherited(address:&SessionAddress,turn:&str,generation:&str)->Result<Self>{
        let fd:RawFd=env::var(FD_ENV).ok().and_then(|v|v.parse().ok()).filter(|fd|*fd>=3).ok_or_else(denied)?;
        // Restore CLOEXEC BEFORE any nested CLI spawn. An environment string
        // alone cannot give another process a usable descriptor.
        cloexec(fd)?;
        // SAFETY: trusted entrypoint owns this descriptor as documented.
        let socket=unsafe{UnixStream::from_raw_fd(fd)};
        if !socket.local_addr()?.is_unnamed()||!socket.peer_addr()?.is_unnamed(){return Err(denied());}
        let mut pipe=Pipe::new(socket);
        pipe.timeouts(Some(Duration::from_secs(5)))?;
        let Some(ParentFrame::Bind{scope})=pipe.receive::<ParentFrame>()? else{return Err(denied());};
        scope.validate()?;
        if &scope.address!=address||scope.turn!=turn||scope.generation!=generation{return Err(denied());}
        let binding=scope.id()?;
        pipe.send(&ChildFrame::Bound{binding:binding.clone()})?;
        match pipe.receive::<ParentFrame>()? {
            Some(ParentFrame::Start{binding:check}) if check==binding=>{},
            _=>return Err(denied()),
        }
        pipe.timeouts(None)?;
        Ok(Self{pipe,scope,binding,pending:BTreeMap::new(),inflight:BTreeSet::new(),
            submitted:BTreeSet::new(),seen:BTreeSet::new()})
    }

    pub fn dispatcher_scope(&self)->QuestionScope{self.scope.dispatcher_scope()}
    pub(super) fn ready(&self) -> Result<bool> { self.pipe.ready() }


    /// Only project typed events from the exact child's native dispatcher.
    pub fn publish(&mut self,event:ControlEvent)->Result<()>{
        let frame=match event{
            ControlEvent::Pending(question)=>{
                if !valid_question_id(&question.id)||!valid_form(&question)
                    ||self.pending.len()>=MAX_PENDING||self.seen.len()>=MAX_QUESTIONS||!self.seen.insert(question.id.clone()){
                    return Err(invalid());
                }
                self.pending.insert(question.id.clone(),question.clone());
                ChildFrame::Pending{binding:self.binding.clone(),question}
            }
            ControlEvent::NativeResolved(id)=>{
                if !self.submitted.remove(&id){return Err(invalid());}
                ChildFrame::Resolved{binding:self.binding.clone(),id}
            }
            ControlEvent::NativeCancelled(id)=>{
                if self.pending.remove(&id).is_none()&&!self.inflight.remove(&id)&&!self.submitted.remove(&id){
                    return Err(invalid());
                }
                ChildFrame::Cancelled{binding:self.binding.clone(),id}
            }
            ControlEvent::Closed=>{self.pipe.close();return Ok(());}
            _=>return Ok(()),
        };
        self.pipe.send(&frame)
    }

    pub fn receive(&mut self)->Result<Option<OwnerCommand>>{
        let result=self.receive_inner();
        if result.is_err()||matches!(&result,Ok(None)){self.pipe.close();}
        result
    }
    fn receive_inner(&mut self)->Result<Option<OwnerCommand>>{
        let Some(frame)=self.pipe.receive::<ParentFrame>()? else{return Ok(None);};
        let (id,command)=match frame{
            ParentFrame::Answer{binding,id,selections} if binding==self.binding=>{
                if !valid_selections(self.pending.get(&id).ok_or_else(denied)?,&selections){return Err(invalid());}
                (id.clone(),OwnerCommand::Answer{id,selections})
            }
            ParentFrame::Decline{binding,id} if binding==self.binding=>(id.clone(),OwnerCommand::Decline{id}),
            _=>return Err(denied()),
        };
        if self.pending.remove(&id).is_none()||!self.inflight.insert(id){return Err(denied());}
        Ok(Some(command))
    }

    pub fn submitted(&mut self,id:&str,outcome:DispatchOutcome)->Result<()>{
        if !self.inflight.remove(id)||!self.submitted.insert(id.into()){return Err(denied());}
        self.pipe.send(&ChildFrame::Submitted{binding:self.binding.clone(),id:id.into(),outcome})
    }
}

#[cfg(test)]
#[path = "owner_ipc/tests.rs"]
mod tests;
