use super::{ahap_dispatch::{Call, Fault, Profile, stdio},fast_agent::{inventory,project_history}};
use crate::application::models::fast_agent_config;
use serde_json::{Value,json};
use std::{collections::HashMap,env,fs,io,path::{Path,PathBuf}};
mod runtime;
use runtime::*;

const FAILED:Fault=Fault{code:-32000,message:"Fast Agent unavailable",data:None};
fn methods(enabled:bool)->Vec<&'static str>{
    let mut names=vec!["init","listSessions","getSession","getSessionMessages","listModels","readModelCatalog"];
    if enabled {names.extend(["createSession","resumeSession","sendMessage","stopSession"])}
    names
}
fn catalog(live:&Value,config:&Value,ids:bool)->Value{
    let mut models:Vec<_>=live.as_array().into_iter().flatten().filter(|r|r["key_status"]=="available")
        .filter_map(|r|r["expanded"].as_str()).filter(|s|!s.is_empty()).map(str::to_owned).collect();
    let source=if models.is_empty(){
        models=fast_agent_config(config).into_iter().map(|m|m.id).collect();
        "config"
    }else{"live"};
    let mut seen=std::collections::HashSet::new();
    models.retain(|m|!m.is_empty() && seen.insert(m.clone()));
    if ids {json!(models)} else {json!({"source":source,"models":models.iter().map(|m|json!({"id":m})).collect::<Vec<_>>()})}
}
struct State {
    home:PathBuf, cwd:PathBuf, host:String, bin:Option<PathBuf>, jobs:HashMap<String,Job>,
}
fn session(s:&Value,dir:&Path,msgs:&[Value],host:&str,cwd:&Path,owned:bool,active:bool,failed:bool)->Value{
    let id=s["session_id"].as_str().unwrap_or_default();
    let m=&s["metadata"];
    let x=&m["extras"];
    let c=&s["continuation"];
    let agents=&c["agents"];
    let archived=[s,m,x].iter().any(|o|o["archived"]==true)||dir.iter().any(|p|matches!(p.to_str(),Some("archive"|"archived"|".archive"|".archived")));
    let managed=x["herderManaged"]==true || x["healthRecovery"].is_boolean();
    let writable=owned && managed && !archived && dir.file_name()==Some(id.as_ref())
        && !id.is_empty() && !id.starts_with('-') && id.bytes().all(|b|b.is_ascii_alphanumeric()||b"_-".contains(&b));
    let execution=&s["execution"]["status"];
    let status=match execution.as_str(){
        _ if active=>"running", _ if failed=>"error",
        Some("active"|"running")=>"running",Some("failed"|"error")=>"error",
        Some("waiting"|"needs_input")=>"needs_input",Some("completed"|"stopped")=>"stopped",_=>"idle"
    };
    let requested=x["model"].as_str();
    let model=s["model"].as_str().or(agents[c["active_agent"].as_str().unwrap_or_default()]["model"].as_str())
        .or_else(||agents.as_object()?.values().find_map(|a|a["model"].as_str())).or(requested).or(m["model"].as_str());
    let model=requested.filter(|r|r.starts_with("anthropic.MiniMax-") && r.strip_prefix("anthropic.")==model).or(model);
    let title=m["title"].as_str().or(m["label"].as_str()).or(m["first_user_preview"].as_str()).unwrap_or(id);
    let usage=&s["analysis"]["usage_summary"];
    let mut row=json!({"id":format!("fast-agent:{id}"),"harness":"fast-agent","hostId":host,"status":status,
        "title":title.chars().take(240).collect::<String>(),"needsPermission":status=="needs_input",
        "cwd":c["cwd"].as_str().or(m["cwd"].as_str()).unwrap_or(cwd.to_str().unwrap_or("/")),
        "lastActivity":s["last_activity"].as_str().or(s["created_at"].as_str()).unwrap_or("1970-01-01T00:00:00Z"),
        "messageCount":msgs.len(),"model":model,"lastMessage":msgs.iter().rev().filter_map(|v|v["text"].as_str()).find(|t|!t.is_empty()).map(|t|t.chars().take(300).collect::<String>()),
        "meta":{"nativeSessionId":id,"source":"fast-agent-persisted-home","sessionDirectory":dir,"createdAt":s["created_at"],
            "readOnly":!writable,"archived":archived,"healthRecovery":x["healthRecovery"]==true,"herderManaged":managed,
            "executionStatus":execution,"input_tokens":usage["prompt_tokens"],"output_tokens":usage["completion_tokens"],"total_tokens":usage["total_tokens"]}});
    if failed {row["meta"]["lastError"]=json!("Fast Agent delivery failed")}
    row.as_object_mut().unwrap().retain(|_,v|!v.is_null());
    row
}
impl State {
    fn rows(&self,filter:Option<&str>)->Result<Vec<(Value,Vec<Value>)>,Fault>{
        if !self.home.join("sessions").try_exists().map_err(|_|FAILED)? {return Ok(vec![])}
        let (records,partial)=inventory(&self.home,filter).map_err(|_|FAILED)?;
        if partial && self.bin.is_some(){return Err(FAILED)}
        let mut rows=vec![];
        for (id,record) in records {
            let Some((dir,s,h))=record else {continue};
            let messages=project_history(&id,&h).map_err(|_|FAILED)?;
            let failed=fs::read(dir.join("herder-execution.json")).ok().and_then(|b|serde_json::from_slice::<Value>(&b).ok())
                .is_some_and(|r|r["error"].is_string()||r["ok"]==false);
            let row=session(&s,dir.strip_prefix(&self.home).unwrap(),&messages,&self.host,&self.cwd,self.bin.is_some(),self.jobs.contains_key(&id),failed);
            rows.push((row,messages));
        }
        Ok(rows)
    }
    fn invoke(&mut self,call:&Call)->Result<Value,Fault>{
        self.jobs.retain(|_,j|!j.finished());
        let p=&call.params;
        let opts=p.options.as_ref().unwrap_or(&Value::Null);
        let key=p.id.as_deref().unwrap_or_default();
        let id=key.strip_prefix("fast-agent:").unwrap_or(key);
        let method=call.method();
        match method {
            "init"=>Ok(Value::Null),
            "listModels"|"readModelCatalog"=>{
                let config=fs::read(self.home.join("fast-agent.yaml")).ok().and_then(|b|serde_yaml_ng::from_slice(&b).ok()).unwrap_or_default();
                let live=self.presets().unwrap_or_default();
                Ok(catalog(&live,&config,method=="listModels"))
            }
            "listSessions"=>{
                let mut rows:Vec<_>=self.rows(None)?.into_iter().map(|r|r.0).filter(|r|opts["cwd"].is_null()||opts["cwd"]==r["cwd"]).collect();
                rows.sort_by(|a,b|b["lastActivity"].as_str().cmp(&a["lastActivity"].as_str()));
                Ok(Value::Array(rows))
            }
            "createSession"=>self.create(opts),
            "stopSession"=>Ok(json!({"ok":p.input_id.is_none() && self.jobs.remove(id).is_some()})),
            _=>{
                let (mut row,mut msgs)=self.rows(Some(id))?.pop().unwrap_or_default();
                match method {
                    "getSession"=>{if !row.is_null(){row["id"]=json!(key)} Ok(row)},
                    "getSessionMessages" if row.is_null()=>Ok(Value::Null),
                    "getSessionMessages"=>Ok(Value::Array(msgs.split_off(msgs.len().saturating_sub(p.limit.unwrap_or(3) as usize)))),
                    _ if row["meta"]["readOnly"]!=false=>Ok(json!({"ok":false,"error":"Missing or read-only Fast Agent session"})),
                    "resumeSession"=>Ok(json!({"ok":true})),
                    "sendMessage"=>self.send(id,&row,opts),
                    _=>Err(FAILED)
                }
            }
        }
    }
}
pub fn serve()->io::Result<()> {
    let home=PathBuf::from(env::var_os("FAST_AGENT_HOME").ok_or(io::ErrorKind::NotFound)?).canonicalize()?;
    let enabled=env::var("HERDER_FAST_AGENT_RUNTIME").as_deref()==Ok("1") && env::var_os("HERDER_FAST_AGENT_OWN_HOME").as_deref()==Some(home.as_os_str());
    let bin=if enabled {Some(PathBuf::from(env::var_os("FAST_AGENT_BIN").ok_or(io::ErrorKind::NotFound)?).canonicalize()?)} else {None};
    let mut state=State{home,bin,host:env::var("HERDER_HOST_ID").unwrap_or("local".into()),cwd:env::current_dir()?,jobs:HashMap::new()};
    let profile=Profile::new("fast-agent",&methods(enabled)).unwrap();
    stdio::serve(&profile,io::stdin().lock(),io::stdout().lock(),|c|state.invoke(c))
}
