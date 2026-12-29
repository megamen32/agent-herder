//! The existing Claude worker's bidirectional CLI stream layer. This module
//! owns only the input pipe, framing and per-turn question dispatch. A caller
//! starts the already-owned CLI with AGENT_STREAM_ARGS and forwards stdout
//! frames plus authenticated owner choices. It never creates a provider
//! session, exposes permissions, or claims delivery from a local write.
use crate::adapters::claude::native_questions::{
    ControlEvent, DispatchOutcome, PendingQuestion, QuestionDispatcher, QuestionError, QuestionScope,
    MAX_QUESTION_FRAME, MAX_STREAM_FRAME,
};
use serde_json::{Value,json};
use std::{collections::BTreeMap,io::{self,Write}};

/// Exact flags observed in the integrity-verified SDK 0.3.207 implementation.
/// The caller separately supplies the existing session/resume and permission
/// mode, cwd and allowed-tools policy; these flags do not broaden them.
pub const AGENT_STREAM_ARGS: &[&str] = &[
    "--output-format","stream-json","--verbose","--input-format","stream-json",
    "--permission-prompt-tool","stdio",
];

#[derive(Debug)]
pub enum StreamError {
    Transport(io::Error),
    Question(QuestionError),
    InvalidFrame,
    InitializationRejected,
    NotReady,
}
impl From<QuestionError> for StreamError {
    fn from(error:QuestionError)->Self{Self::Question(error)}
}
impl From<io::Error> for StreamError {
    fn from(error:io::Error)->Self{Self::Transport(error)}
}

#[derive(Debug,PartialEq,Eq)]
pub enum StreamEvent {
    Initialized,
    Question(ControlEvent),
    OrdinaryPermissionDenied(DispatchOutcome),
    Other,
}

enum Stage<W:Write> {
    Initializing(W),
    Ready(QuestionDispatcher<W>),
    Closed,
}

pub struct NativeStream<W:Write> {
    scope:QuestionScope,
    init_id:String,
    prompt:Option<String>,
    stage:Stage<W>,
}

fn write_frame(writer:&mut impl Write, frame:&Value)->Result<(),StreamError>{
    let mut bytes=serde_json::to_vec(frame).map_err(|_|StreamError::InvalidFrame)?;
    if bytes.len()>=MAX_STREAM_FRAME{return Err(StreamError::InvalidFrame);}
    bytes.push(b'\n');
    writer.write_all(&bytes)?;
    writer.flush()?;
    Ok(())
}

impl<W:Write> NativeStream<W> {
    /// Send only the pinned SDK initialize control frame first. No user
    /// message is emitted until the same stream acknowledges initialization.
    pub fn begin(scope:QuestionScope,prompt:String,mut writer:W)->Result<Self,StreamError>{
        if [&scope.principal,&scope.instance,&scope.session,&scope.turn,&scope.connection].iter()
            .any(|value|value.trim().is_empty()||value.len()>512||value.chars().any(char::is_control))
            || prompt.is_empty() || prompt.len()>MAX_STREAM_FRAME {
            return Err(StreamError::InvalidFrame);
        }
        let init_id=format!("herder-initialize-{}",scope.connection);
        write_frame(&mut writer,&json!({"type":"control_request","request_id":init_id,
            "request":{"subtype":"initialize"}}))?;
        Ok(Self{scope,init_id,prompt:Some(prompt),stage:Stage::Initializing(writer)})
    }

    /// The caller forwards a single complete stdout JSONL frame from this
    /// exact child, not a row read from a different session transcript.
    pub fn receive(&mut self,raw:&[u8])->Result<StreamEvent,StreamError>{
        if raw.len()>MAX_STREAM_FRAME{return Err(StreamError::InvalidFrame);}
        let frame:Value=serde_json::from_slice(raw).map_err(|_|StreamError::InvalidFrame)?;
        if matches!(&self.stage,Stage::Initializing(_)) {
            if frame["type"]=="control_response" && raw.len()>MAX_QUESTION_FRAME {
                self.close();
                return Err(StreamError::InvalidFrame);
            }
            if frame["type"]!="control_response" || frame["response"]["request_id"].as_str()!=Some(self.init_id.as_str()){
                // An early question before initialization is a protocol
                // failure, never an implicit authorization.
                if frame["type"]=="control_request"{self.close();return Err(StreamError::InitializationRejected);}
                return Ok(StreamEvent::Other);
            }
            if frame["response"]["subtype"]!="success"{
                self.close();return Err(StreamError::InitializationRejected);
            }
            let Stage::Initializing(mut writer)=std::mem::replace(&mut self.stage,Stage::Closed) else{
                return Err(StreamError::NotReady);
            };
            let prompt=self.prompt.take().ok_or(StreamError::NotReady)?;
            // SDKUserMessage uses the exact existing session supplied by the
            // worker. The prompt is sent once on this same input handle.
            write_frame(&mut writer,&json!({"type":"user",
                "message":{"role":"user","content":[{"type":"text","text":prompt}]},
                "parent_tool_use_id":null,"session_id":self.scope.session}))?;
            self.stage=Stage::Ready(QuestionDispatcher::new(self.scope.clone(),writer)?);
            return Ok(StreamEvent::Initialized);
        }
        let Stage::Ready(dispatcher)=&mut self.stage else{return Err(StreamError::NotReady);};
        let event=dispatcher.observe_value(&frame,raw.len())?;
        if event==ControlEvent::Other && frame["type"]=="control_request"
            && frame["request"]["subtype"]=="can_use_tool" && frame["request"]["tool_name"]!="AskUserQuestion" {
            return Ok(StreamEvent::OrdinaryPermissionDenied(dispatcher.deny_nonquestion_permission(&frame)?));
        }
        Ok(if event==ControlEvent::Other{StreamEvent::Other}else{StreamEvent::Question(event)})
    }

    /// Owner queue reads the exact current outstanding forms, not an
    /// inferred assistant message. The caller must enforce owner ACL.
    pub fn pending(&self)->Vec<PendingQuestion>{
        match &self.stage{
            Stage::Ready(dispatcher)=>dispatcher.questions().cloned().collect(),
            _=>Vec::new(),
        }
    }

    pub fn answer(&mut self,scope:&QuestionScope,id:&str,selections:&BTreeMap<String,Vec<String>>)
        ->Result<DispatchOutcome,StreamError>{
        let Stage::Ready(dispatcher)=&mut self.stage else{return Err(StreamError::NotReady);};
        Ok(dispatcher.answer(scope,id,selections)?)
    }
    pub fn decline(&mut self,scope:&QuestionScope,id:&str)->Result<DispatchOutcome,StreamError>{
        let Stage::Ready(dispatcher)=&mut self.stage else{return Err(StreamError::NotReady);};
        Ok(dispatcher.decline(scope,id)?)
    }
    /// The owner process closes the pipe when the native child exits. This
    /// cannot retroactively mark a question resolved.
    pub fn close(&mut self){
        if let Stage::Ready(dispatcher)=&mut self.stage{dispatcher.close();}
        self.stage=Stage::Closed;
        self.prompt=None;
    }
}

#[cfg(test)]
#[path = "native_stream/tests.rs"]
pub(super) mod tests;
