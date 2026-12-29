//! Private RPC is accepted only on an initialized subscribed owned stdio
//! stream; no generic AHAP method or externally listening endpoint exists.
use super::registry::Registry;
use super::super::owner_binding::OwnerLaunchBinding;
use crate::adapters::{
    ahap_contract::{EventKind,HarnessEvent},
    ahap_dispatch::{Call,Fault,Profile,connection::{Input,Observation},stdio},
    claude::private_questions::{self as protocol,Answer,Target},
};
use serde::Deserialize;
use serde_json::{Value,json};
use std::{
    io,
    sync::{Arc,atomic::{AtomicBool,Ordering},mpsc},
    thread,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {jsonrpc:String,id:u64,method:String,params:Value}

fn reply(id:u64,result:Result<Value,&'static str>)->Value{
    match result{
        Ok(value)=>json!({"jsonrpc":"2.0","id":id,"result":value}),
        Err(code)=>json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":code}}),
    }
}
fn invalidation()->HarnessEvent{
    HarnessEvent{kind:EventKind::SessionUpdated,harness:"claude".into(),session_id:None,at:None,
        native_type:Some("human_question.invalidated".into()),status:None,message_id:None,
        permission_id:None,completion_state:None,data:None}
}

fn private(raw:&[u8],launch:&OwnerLaunchBinding,registry:&Registry,active:&AtomicBool)->Option<Value>{
    let value:Value=serde_json::from_slice(raw).ok()?;
    let method=value["method"].as_str()?;
    if !protocol::is_private(method){return None;}
    let id=value["id"].as_u64()?;
    let Ok(request)=serde_json::from_value::<Request>(value) else{return Some(reply(id,Err("invalid private question request")));};
    if request.jsonrpc!="2.0"{return Some(reply(id,Err("invalid private question request")));}
    let result=(||->Result<Value,&'static str>{
        match request.method.as_str(){
            protocol::LIST if request.params.as_object().is_some_and(|o|o.is_empty())=>{
                // Only the verified parent can issue this private list; mere
                // generic init/subscription is insufficient to start native turns.
                let questions=registry.list_from_launch(launch).map_err(|_|"question registry unavailable")?;
                active.store(true,Ordering::Release);
                Ok(json!({"questions":questions}))
            }
            protocol::ANSWER if active.load(Ordering::Acquire)=>{
                let answer:Answer=serde_json::from_value(request.params).map_err(|_|"invalid question answer")?;
                if !protocol::valid_id(&answer.id)||!protocol::valid_session(&answer.native_session_id)||!protocol::valid_answer(&answer.answers){
                    return Err("invalid question answer");
                }
                registry.answer_from_launch(launch,&answer.native_session_id,&answer.id,answer.answers)
                    .map_err(|_|"question unavailable")?;
                Ok(json!({"status":"submitted_unconfirmed"}))
            }
            protocol::RECEIPT if active.load(Ordering::Acquire)=>{
                let target:Target=serde_json::from_value(request.params).map_err(|_|"invalid question target")?;
                if !protocol::valid_id(&target.id)||!protocol::valid_session(&target.native_session_id){
                    return Err("invalid question target");
                }
                let resolved=registry.receipt_from_launch(launch,&target.native_session_id,&target.id)
                    .map_err(|_|"question unavailable")?;
                Ok(json!({"status":if resolved {"resolved"}else{"submitted_unconfirmed"}}))
            }
            _=>Err("private question method unavailable")
        }
    })();
    Some(reply(request.id,result))
}

pub(super) fn serve(
    profile:&Profile<'_>,launch:&OwnerLaunchBinding,output:impl io::Write,
    watch:impl FnOnce(Arc<Registry>,Arc<AtomicBool>),
    mut invoke:impl FnMut(&Call,Option<&Registry>)->Result<Value,Fault>,
)->io::Result<()>{
    let (send,recv)=mpsc::sync_channel::<io::Result<Input>>(32);
    let inputs=send.clone();
    thread::spawn(move||{
        for event in stdio::frames(io::stdin().lock()){
            if inputs.send(event).is_err(){return;}
        }
        let _=inputs.send(Err(io::ErrorKind::UnexpectedEof.into()));
    });
    let dirty=Arc::new(AtomicBool::new(false));
    let event_dirty=Arc::clone(&dirty);
    let registry=Arc::new(Registry::new(Arc::new(move||{
        if send.try_send(Ok(Input::Event(invalidation()))).is_err(){
            event_dirty.store(true,Ordering::Release);
        }
    })));
    let active=Arc::new(AtomicBool::new(false));
    watch(Arc::clone(&registry),Arc::clone(&active));
    let stream=std::iter::from_fn(||{
        if dirty.swap(false,Ordering::AcqRel){Some(Ok(Input::Event(invalidation())))}
        else{recv.recv().ok()}
    });
    stdio::serve_owned_claude_stream(profile,stream,output,
        |call|Observation::Reply(invoke(call,active.load(Ordering::Acquire).then_some(&*registry))),
        |line|private(line,launch,&registry,&active))
}
