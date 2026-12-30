//! Authenticated owner-only private native Claude forms. Never permit a
//! public MCP request or a runner-supplied identity to grant authority.
use super::*;
use herder::{
    adapters::{ahap::AhapError,claude::native_questions::PendingQuestion},
    application::scoped_stop::create_prompt::FreshSessionGrantPolicy,
    auth::identity::{Caller,ConnectionIdentity},
    domain::address::SessionRef,
    mcp::catalog::HumanRequest,
};
use serde_json::{Value,json};

impl App {
    pub(super) fn claude_question(&self,identity:&ConnectionIdentity,op:HumanRequest)->Result<Value,&'static str>{
        let Caller::Principal(principal)=identity.caller() else{return Err("unauthorized");};
        let (instance_ref,host_id,harness)=match &op {
            HumanRequest::ClaudeListForPanel{instance_ref,host_id,harness}|
            HumanRequest::ClaudeAnswerForPanel{instance_ref,host_id,harness,..}=>(instance_ref,host_id,harness),
            _=>return Err("unsupported"),
        };
        if principal.id!=self.policy.principal || instance_ref!=&self.instance.instance_id ||
            host_id!=&self.instance.node.0 || harness!=&self.harness || harness!=&self.policy.harness ||
            harness!=herder::adapters::claude::HARNESS {return Err("unauthorized");}
        match op{
            HumanRequest::ClaudeListForPanel{host_id,harness,..}=>{
                let list=match self.adapter.owned_claude_questions(principal){
                    Ok(list)=>list,
                    // Non-native/older Claude runner: no typed form capability.
                    Err(AhapError::Unsupported)=>return Ok(json!({"questions":[],"partial":false})),
                    Err(_)=>return Err("claude_question_unavailable"),
                };
                let rows=list["questions"].as_array().ok_or("claude_question_unavailable")?;
                let mut questions=Vec::new();
                for row in rows{
                    let Some(native)=row["native_session_id"].as_str() else{continue;};
                    let Ok((session,address,_))=super::super::owner_reads::authorize_reference(identity,&self.policy,&self.instance,native) else{continue;};
                    if address.instance!=self.instance||address.native_session_id!=native{continue;}
                    // Display no form unless this principal retains an exact
                    // read grant for this canonical native session.
                    let Some(grant)=self.policy.session_read_grant(&principal.id,&self.instance,&session)
                        .map_err(|_|"scope_unavailable")? else{continue;};
                    let Ok((resolved,generation))=self.authority.resolve_session_read(identity,&[grant],&session,&self.instance) else{continue;};
                    if resolved!=address||generation!=self.policy.generation{continue;}
                    let Ok(form)=serde_json::from_value::<PendingQuestion>(row["question"].clone()) else{continue;};
                    if !valid_form(&form){continue;}
                    questions.push(json!({"id":form.id,"kind":"user","source":herder::adapters::claude::HARNESS,"status":"pending","read_only":false,
                        "session":{"hostId":host_id,"harness":harness,"nativeSessionId":native},
                        "fields":form.fields.into_iter().map(|field|json!({
                            "id":field.id,"question":field.question,"options":field.options,"descriptions":field.descriptions,
                            "allow_free_text":false,"multi_select":field.multi_select
                        })).collect::<Vec<_>>()}));
                }
                Ok(json!({"questions":questions,"partial":false}))
            }
            HumanRequest::ClaudeAnswerForPanel{session_ref,native_session_id,id,answers,..}=>{
                let session=SessionRef(session_ref);
                let read=self.policy.session_read_grant(&principal.id,&self.instance,&session)
                    .map_err(|_|"scope_unavailable")?.ok_or("unauthorized")?;
                let write=self.policy.session_write_grant(&principal.id,&self.instance,&session)
                    .map_err(|_|"scope_unavailable")?.ok_or("unauthorized")?;
                let grants=[read];
                let (address,generation)=self.authority.resolve_session_read(identity,&grants,&session,&self.instance)
                    .map_err(|_|"unauthorized")?;
                if address.instance!=self.instance||address.native_session_id!=native_session_id||generation!=self.policy.generation{
                    return Err("unauthorized");
                }
                let (write_address,write_generation)=self.authority.resolve_session(identity,&[write],&session,&self.instance)
                    .map_err(|_|"unauthorized")?;
                if write_address!=address||write_generation!=generation{return Err("unauthorized");}
                if self.authority.human_stop_held(identity,&grants,&session,&self.instance)
                    .map_err(|_|"scope_unavailable")?{return Err("human_stop_held");}
                match self.adapter.owned_claude_question_answer(principal,&address,&id,answers){
                    Ok(true)=>Ok(json!({"status":"resolved"})),
                    Ok(false)|Err(AhapError::OutcomeUnknown)=>Ok(json!({"status":"submitted_unconfirmed"})),
                    Err(_)=>Err("claude_question_unavailable"),
                }
            }
            _=>Err("unsupported")
        }
    }
}

fn valid_form(form:&PendingQuestion)->bool{
    form.id.strip_prefix("claude:").is_some_and(|id|id.len()==64&&id.bytes().all(|b|b.is_ascii_hexdigit()))
        &&(1..=4).contains(&form.fields.len())&&form.fields.iter().all(|field|
            !field.id.is_empty()&&field.id.len()<=32&&!field.question.is_empty()&&field.question.len()<=4096
            &&!field.allow_free_text&&(2..=4).contains(&field.options.len())
            &&field.options.iter().all(|option|!option.is_empty()&&option.len()<=256))
}
