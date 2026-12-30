use serde_json::Value;
use super::*;

impl OwnerApp {
    pub(super) fn codex_question(&self,identity:&ConnectionIdentity,op:catalog::HumanRequest)->Result<Value,&'static str> {
        use catalog::HumanRequest::*;
        use serde_json::json;
        let Caller::Principal(principal)=identity.caller() else {return Err("unauthorized");};
        let (instance_ref,host_id,harness)=match &op {
            CodexListForPanel{instance_ref,host_id,harness}|CodexAnswerForPanel{instance_ref,host_id,harness,..}=>(instance_ref,host_id,harness),
            _=>return Err("unsupported"),
        };
        if principal.id!=self.policy.principal || instance_ref!=&self.instance.instance_id ||
            host_id!=&self.instance.node.0 || harness!=&self.policy.harness || harness!=profiles::THREAD_OWNER {return Err("unauthorized");}
        let control=self.interrupt.create.native_control();
        match op {
            CodexListForPanel{host_id,harness,..}=>{
                let mut questions=Vec::new();
                for mut row in control.pending_user_input()? {
                    let Some(thread)=row["thread_id"].as_str().map(str::to_owned) else {continue;};
                    let Ok((_,address,_))=super::super::owner_reads::authorize_reference(identity,&self.policy,&self.instance,&thread) else {continue;};
                    if address.instance!=self.instance || address.native_session_id!=thread {continue;}
                    row.as_object_mut().expect("typed row").remove("thread_id");
                    row["session"]=json!({"hostId":host_id,"harness":harness,"nativeSessionId":thread});
                    questions.push(row);
                }
                Ok(json!({"questions":questions,"partial":false}))
            }
            CodexAnswerForPanel{session_ref,native_session_id,id,answers,..}=>{
                let session=SessionRef(session_ref);
                let read=self.policy.session_read_grant(&principal.id,&self.instance,&session).map_err(|_|"scope_unavailable")?.ok_or("unauthorized")?;
                let write=self.policy.session_write_grant(&principal.id,&self.instance,&session).map_err(|_|"scope_unavailable")?.ok_or("unauthorized")?;
                let grants=[read];
                let (address,generation)=self.authority.resolve_session_read(identity,&grants,&session,&self.instance).map_err(|_|"unauthorized")?;
                if address.instance!=self.instance || address.native_session_id!=native_session_id || generation!=self.policy.generation {return Err("unauthorized");}
                self.authority.resolve_session(identity,&[write],&session,&self.instance).map_err(|_|"unauthorized")?;
                if self.authority.human_stop_held(identity,&grants,&session,&self.instance).map_err(|_|"scope_unavailable")? {return Err("human_stop_held");}
                match control.answer_user_input(&address,&id,&answers) {
                    Ok(true)=>Ok(json!({"status":"resolved"})),
                    Ok(false)|Err("codex_question_submission_unconfirmed")=>Ok(json!({"status":"submitted_unconfirmed"})),
                    Err(code)=>Err(code),
                }
            }
            _=>Err("unsupported"),
        }
    }
}
