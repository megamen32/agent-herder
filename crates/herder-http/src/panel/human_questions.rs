//! Central owner inbox. Ordinary requests stay in their protected Notice
//! resolution protocol; workflow and typed Codex/Claude input use exact native routes.
use super::{Error, Panel, error};
use axum::{Json, Router, extract::State, http::StatusCode, routing::{get, post}};
use serde::Deserialize;
use serde_json::{Value,json};
use std::collections::{BTreeMap,BTreeSet};
mod turns;
mod why;
mod forms;
mod common;
pub(crate) mod shared;
use common::{digest,project};
use herder::{
    adapters::{claude::HARNESS as CHOICE_SOURCE, profiles::{THREAD_OWNER as TEXT_SOURCE, WEB_HOST}},
    application::scoped_stop::mcp_task_server::QuestionAdapter,
};
pub(crate) use common::answer;

fn workflow_rows(runs: &Value) -> Option<Vec<Value>> {
    let rows = runs["runs"].as_array()?;
    Some(rows.iter().flat_map(|run| {
        let run_id = run["id"].as_str().filter(|v| !v.is_empty());
        let questions = run["human_questions"].as_array().into_iter().flatten();
        questions.filter_map(move |q| {
            let run_id = run_id?;
            if run["state"] != "waiting" { return None; }
            let question_id = q["question_id"].as_str().filter(|v| !v.is_empty())?;
            let text = q["question"].as_str().filter(|v| !v.trim().is_empty())?;
            let options: Vec<_> = q["options"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            Some(json!({
                "id":format!("workflow:{run_id}:{question_id}"),"kind":"user","question":text,
                "source":"workflow","status":"pending","read_only":false,"title":run["metadata"]["workflow_name"].as_str().unwrap_or(run_id),
                "run_id":run_id,"question_id":question_id,"options":options,"native_form":q["native_form"]==true,"_key":q["form_key"],
                "asked_at":q["created_at"]
            }))
        })
    }).collect())
}

/// Each source gets this long; a slower one is reported failed and the rows
/// of all the others still come back.
pub(super) const SOURCE_SECONDS: u64 = 15;
async fn within<T>(work: impl std::future::Future<Output = T>, limit: std::time::Duration) -> Option<T> {
    tokio::time::timeout(limit, work).await.ok()
}

fn web_inbox_matches(web_inventory: bool, instance: &str, host: &str, configured: &str) -> bool {
    web_inventory && (instance == configured || host == configured)
}

#[test]
fn web_inbox_needs_both_a_declared_reader_and_the_configured_source() {
    assert!(web_inbox_matches(true, "selected", "node", "selected"));
    assert!(web_inbox_matches(true, "instance", "selected", "selected"));
    assert!(!web_inbox_matches(false, "selected", "node", "selected"));
    assert!(!web_inbox_matches(true, "other", "node", "selected"));
}

/// Called only from the owner-authorized HTTP route/notification service.
/// Read each current owner instance once; no fanout across all its sessions.
/// Every row carries `origin`: its source key, the same name as in
/// `failed_sources`; `sources` lists every source asked.
async fn snapshot(panel: &Panel, limit: std::time::Duration) -> Result<Value, Error> {
    let sources = panel.sources();
    let gate = &turns::gate();
    let ordinary = futures_util::future::join_all(sources.iter().map(|source| async move {
        turns::read(gate,limit,||source.server.panel_human_requests(source.instance.clone(),source.host.clone(),source.harness.clone())).await
    }));
    let codex = futures_util::future::join_all(sources.iter().filter(|s|s.server.question_adapter()==Some(QuestionAdapter::Codex)).map(|source| async move {
        (source,turns::read(gate,limit,||source.server.panel_codex_questions(source.instance.clone(),source.host.clone(),source.harness.clone())).await)
    }));
    let claude = futures_util::future::join_all(sources.iter().filter(|s|s.server.question_adapter()==Some(QuestionAdapter::Claude)).map(|source| async move {
        (source,turns::read(gate,limit,||source.server.panel_claude_questions(source.instance.clone(),source.host.clone(),source.harness.clone())).await)
    }));
    let workflows = async {within(panel.call("workflow_runs",json!({"state":"waiting","limit":500})),limit).await.and_then(Result::ok)};
    let goals=async {within(panel.call("goal_list",json!({"brief":false})),limit).await.and_then(Result::ok)};
    let web_source=std::env::var("AGENT_HERDER_WEB_QUESTION_SOURCE").ok();
    let web_registered=sources.iter().any(|s|web_inbox_matches(
        herder::adapters::profiles::profile(&s.harness).web_inventory,
        &s.instance,&s.host,web_source.as_deref().unwrap_or(WEB_HOST),
    ));
    let web=async {
        if web_registered {within(herder::adapters::claude::web_questions(),limit).await.unwrap_or((vec![],true))} else {(vec![],false)}
    };
    let (ordinary,workflows,codex,claude,goals,forms,(web_rows,web_failed)) = tokio::join!(ordinary,workflows,codex,claude,goals,forms::list(&sources),web);
    for source in sources.iter() { deliver_kept(source); }
    let mut failed=BTreeSet::<String>::new();
    let mut asked=BTreeSet::<String>::from(["workflow".to_owned(),"goal".to_owned()]);
    let mut covered=BTreeMap::new();
    let mut partial = false;
    let mut items = BTreeMap::new();
    let mut insert = |mut row:Value,origin:&str| {
        if let Some(id) = row["id"].as_str().map(str::to_owned) {
            if !row["origin"].is_string() {row["origin"]=json!(origin);}
            items.entry(id).or_insert(row);
        }
    };
    if web_registered {asked.insert(WEB_HOST.into());}
    if web_failed {failed.insert(WEB_HOST.into());}
    for mut row in web_rows {
        // This source is read-only and cannot select a native answer adapter.
        if let Some(fields)=row.as_object_mut() {fields.remove("_route");}
        insert(row,WEB_HOST);
    }
    match workflows {
        Some(value) => {
            if value["runs"].as_array().is_some_and(|rows| rows.len()>=500) { partial=true; }
            if let Some(rows)=workflow_rows(&value) { for row in rows {
                if let Some(key)=row["_key"].as_str(){covered.insert(key.to_owned(),row);}else{insert(row,"workflow");}
            } }
            else { partial=true; }
        }
        None => partial=true,
    }
    if partial {failed.insert("workflow".into());}
    for (name,rows,unavailable) in forms {
        asked.insert(name.clone());
        if unavailable {failed.insert(name.clone());}
        for row in rows {
            if let Some(workflow)=covered.get_mut(row["_key"].as_str().unwrap_or_default()) {
                workflow["title"]=row["title"].clone();
                workflow["session"]=row["session"].clone();
                if row["fields"].as_array().is_some_and(|f|f.len()==1) {
                    workflow["fields"]=row["fields"].clone();
                    workflow["fields"][0]["id"]=json!("answer");
                }
            } else {insert(row,&name);}
        }
    }
    for row in covered.into_values(){insert(row,"workflow");}
    if let Some(tasks)=goals.as_ref().and_then(|v|v["tasks"].as_array()) {
        for row in tasks.iter().filter_map(common::goal){insert(row,"goal");}
    } else {failed.insert("goal".into());}
    for (source,result) in sources.iter().zip(ordinary) {
        let name=format!("human_request:{}:{}",source.host,source.instance);
        asked.insert(name.clone());
        let (rows,mut said)=why::rows(result.as_ref());
        for row in &rows {
            if let Some(item)=ordinary_row(row) {insert(item,&name);} else {said=Some(why::UNREADABLE_ROW.into());}
        }
        why::note(&name,said.as_deref());
        if said.is_some() {failed.insert(name);}
    }
    for (source,result) in codex {
        let name=format!("{TEXT_SOURCE}:{}:{}",source.host,source.instance);
        asked.insert(name.clone());
        let (rows,mut said)=why::rows(result.as_ref());
        for row in &rows {
            if let Some(item)=codex_row(row, &source.host, &source.harness) {insert(item,&name);} else {said=Some(why::UNREADABLE_ROW.into());}
        }
        why::note(&name,said.as_deref());
        if said.is_some() {failed.insert(name);}
    }
    // Reject duplicate Claude question IDs rather than silently choosing a
    // different owner source. The native ID binds the registered target.
    let mut claude_items=BTreeMap::new();
    let mut ambiguous=BTreeSet::new();
    for (source,result) in claude {
        let host=&source.host;
        let name=format!("{CHOICE_SOURCE}:{host}:{}",source.instance);
        asked.insert(name.clone());
        let (rows,mut said)=why::rows(result.as_ref());
        for row in &rows {
            if let Some(mut item)=claude_row(row,host,&source.harness) {
                item["origin"]=json!(name);
                let id=item["id"].as_str().unwrap().to_owned();
                if claude_items.insert(id.clone(),item).is_some() {ambiguous.insert(id);said=Some("the same question from two sources".into());}
            } else {said=Some(why::UNREADABLE_ROW.into());}
        }
        why::note(&name,said.as_deref());
        if said.is_some() {failed.insert(name);}
    }
    for (id,item) in claude_items {if !ambiguous.contains(&id) {insert(item,CHOICE_SOURCE);}}
    // Dot pickers come from reads herder already made: a local memory, never a
    // request, so nothing here can be slow or fail.
    asked.insert("chatgpt_dot".into());
    for item in herder_http::dot_questions::open() {insert(item,"chatgpt_dot");}
    for item in items.values_mut().filter(|q|!q["title"].is_string() && q["kind"]!="secret") {
        let session=&item["session"];
        if let Some(title)=sources.iter().find(|s|session["hostId"]==s.host.as_str() && session["harness"]==s.harness.as_str())
            .and_then(|s|s.cached_title(session["nativeSessionId"].as_str()?)) {item["title"]=json!(title);}
    }
    Ok(json!({"questions":items.into_values().collect::<Vec<_>>(),"partial":!failed.is_empty(),"failed_sources":failed,"sources":asked}))
}

/// The loop and open pages share one snapshot (see [`shared`]).
pub(super) async fn pending(panel:&Panel)->Result<Value,Error>{pending_within(panel,0).await}
async fn pending_within(panel:&Panel,age:i64)->Result<Value,Error>{
    let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
    shared::through(&panel.host,now,age,||async{
        let mut data=snapshot(panel,std::time::Duration::from_secs(SOURCE_SECONDS)).await?;
        for row in data["questions"].as_array_mut().unwrap(){project(row);}
        Ok::<Value,Error>(data)
    }).await
}

/// Owner answers kept but not confirmed go out apart from the list: the page
/// and the notice loop never wait for a slow chat. One try per source at a
/// time; the store spaces tries with a growing pause.
fn deliver_kept(source:&super::listing::Source) {
    static BUSY:std::sync::Mutex<BTreeSet<String>>=std::sync::Mutex::new(BTreeSet::new());
    let name=format!("{}:{}:{}",source.host,source.instance,source.harness);
    if !BUSY.lock().unwrap_or_else(|e|e.into_inner()).insert(name.clone()) {return;}
    let (server,instance,host,harness)=(source.server.clone(),source.instance.clone(),source.host.clone(),source.harness.clone());
    tokio::spawn(async move {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(300),server.panel_human_deliver_kept(instance,host,harness)).await;
        BUSY.lock().unwrap_or_else(|e|e.into_inner()).remove(&name);
    });
}

/// The owner adapter exposes only verified display fields; never forward
/// receipt, answer, incident detail or a secret prompt. A user question is
/// answered here (herder keeps the answer); a secret one stays read-only.
fn ordinary_row(row:&Value)->Option<Value> {
    let kind=row["kind"].as_str()?;
    let user=match kind {"user"=>true,"secret"=>false,_=>return None};
    let read_only=row["read_only"].as_bool()?;
    if row["source"]!="human_request" || row["status"]!="pending" || (!user && !read_only) {return None;}
    let id=row["id"].as_str()?;
    let session=row["session"].as_object()?;
    let (host,harness,native)=(session.get("hostId")?.as_str()?,session.get("harness")?.as_str()?,session.get("nativeSessionId")?.as_str()?);
    let mut item=json!({"id":id,"kind":kind,"source":"human_request","status":"pending","read_only":read_only,
        "session":{"hostId":host,"harness":harness,"nativeSessionId":native}});
    if let Some(title)=session.get("title") { item["session"]["title"]=title.clone(); }
    if let Some(project)=row["project"].as_str() { item["project"]=json!(project); }
    if let Some(created)=row["created_at"].as_str() { item["created_at"]=json!(created); }
    if user {item["question"]=json!(row["question"].as_str()?);}
    if row["delivery"]=="unconfirmed" {item["delivery"]=json!("unconfirmed");}
    if user && read_only && row["reply_in_chat"]==true && row["delivery"]!="unconfirmed" {
        item["reply_in_chat"]=json!(true);
    }
    if !read_only {
        let options=row["options"].as_array().map_or(&[][..],Vec::as_slice);
        if options.len()>herder::application::human_request::choices::MAX_OPTIONS
            || options.iter().any(|o|!o["label"].as_str().is_some_and(|l|bounded(l,1024))) {return None;}
        let free=row["allow_free_text"].as_bool().unwrap_or(true);
        item["fields"]=json!([{"id":"answer","question":row["question"],"options":options,
            "multi":row["multi"]==true,"allow_free_text":free}]);
    }
    Some(item)
}

fn codex_row(row:&Value,expected_host:&str,harness:&str)->Option<Value> {
    let id=row["id"].as_str().filter(|id|valid_codex_id(id))?;
    let kind=row["kind"].as_str()?;
    let secret=kind=="secret";
    if !matches!(kind,"user"|"secret") || row["status"]!="pending"
        || row["read_only"].as_bool()!=Some(secret) || row["session"]["harness"]!=harness || row["session"]["hostId"]!=expected_host {return None;}
    let host=row["session"]["hostId"].as_str()?;
    let native=row["session"]["nativeSessionId"].as_str()?;
    let mut item=json!({"id":id,"kind":kind,"source":TEXT_SOURCE,"_route":"native_text","status":"pending","read_only":secret,
        "session":{"hostId":host,"harness":harness,"nativeSessionId":native}});
    if let Some(title)=row["session"]["title"].as_str() { item["session"]["title"]=json!(title); }
    if let Some(project)=row["project"].as_str() { item["project"]=json!(project); }
    if let Some(created)=row["created_at"].as_str() { item["created_at"]=json!(created); }
    if !secret {
        let fields=row["fields"].as_array()?;
        if fields.is_empty() || fields.len()>32 {return None;}
        let fields=fields.iter().map(|f|Some(json!({"id":f["id"].as_str()?,"question":f["question"].as_str()?,
            "options":f["options"].as_array()?.iter().map(Value::as_str).collect::<Option<Vec<_>>>()?,
            "descriptions":f["descriptions"],"allow_free_text":f["allow_free_text"].as_bool()?}))).collect::<Option<Vec<_>>>()?;
        item["fields"]=json!(fields);
    }
    Some(item)
}
fn valid_codex_id(id:&str)->bool {
    id.strip_prefix("codex:").is_some_and(|v|v.len()==64&&v.bytes().all(|b|b.is_ascii_hexdigit()))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields,rename_all="camelCase")]
struct CodexSession {host_id:String,harness:String,native_session_id:String}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CodexAnswer {id:String,session:CodexSession,answers:BTreeMap<String,String>}
async fn codex_answer(State(panel):State<Panel>,Json(answer):Json<CodexAnswer>)->Result<(StatusCode,Json<Value>),Error> {
    let CodexAnswer{id,session:CodexSession{host_id,harness,native_session_id},answers}=answer;
    if !valid_codex_id(&id)||host_id.is_empty()||native_session_id.is_empty()||answers.is_empty()||answers.len()>32
        || answers.iter().any(|(key,value)|key.is_empty()||key.len()>256||value.trim().is_empty()||value.len()>4096) {
        return Err(error(StatusCode::BAD_REQUEST,"invalid_codex_question_answer"));
    }
    let (panel,mapping)=panel.target(&harness,Some(&host_id),&native_session_id).await?;
    let (Some(session_ref),Some(instance_ref))=(mapping["session_ref"].as_str(),mapping["owner"]["instance_ref"].as_str()) else {
        return Err(error(StatusCode::NOT_FOUND,"unknown session"));
    };
    if panel.server.now().question_adapter()!=Some(QuestionAdapter::Codex) {
        return Err(error(StatusCode::CONFLICT,"codex_question_unavailable"));
    }
    let result=panel.server.now().panel_codex_answer(instance_ref.into(),host_id,harness,session_ref.into(),native_session_id,id,answers).await;
    let Some(result)=result else {return Ok((StatusCode::ACCEPTED,Json(json!({"ok":false,"status":"submitted_unconfirmed"}))));};
    let data=result.structured_content.unwrap_or_default();
    if result.is_error==Some(true) {
        return Err(error(StatusCode::CONFLICT,data["code"].as_str().unwrap_or("codex_question_unavailable")));
    }
    if data["status"]=="resolved" {Ok((StatusCode::OK,Json(json!({"ok":true,"status":"resolved"}))))}
    else {Ok((StatusCode::ACCEPTED,Json(json!({"ok":false,"status":"submitted_unconfirmed"}))))}
}

fn valid_claude_id(id:&str)->bool {
    id.strip_prefix("claude:").is_some_and(|v|v.len()==64&&v.bytes().all(|b|b.is_ascii_digit()||matches!(b,b'a'..=b'f')))
}
fn bounded(value:&str,limit:usize)->bool {
    !value.trim().is_empty() && value.len()<=limit && !value.chars().any(char::is_control)
}
fn field_id(value:&str)->bool {
    bounded(value,256)&&!matches!(value,"__proto__"|"constructor"|"prototype")
}
fn claude_row(row:&Value,expected_host:&str,harness:&str)->Option<Value> {
    let id=row["id"].as_str().filter(|id|valid_claude_id(id))?;
    if row["kind"]!="user"||row["status"]!="pending"||row["read_only"]!=false||
        row["session"]["harness"]!=harness {return None;}
    let host=row["session"]["hostId"].as_str().filter(|h|*h==expected_host&&bounded(h,512))?;
    let native=row["session"]["nativeSessionId"].as_str().filter(|s|bounded(s,512))?;
    let fields=row["fields"].as_array()?;
    if fields.is_empty()||fields.len()>32 {return None;}
    let mut seen=BTreeSet::new();
    let mut projected=Vec::new();
    for field in fields {
        let fid=field["id"].as_str().filter(|s|field_id(s))?;
        let question=field["question"].as_str().filter(|s|!s.trim().is_empty()&&s.len()<=16384)?;
        if !seen.insert(fid)||field["allow_free_text"]!=false {return None;}
        let multi=field["multi_select"].as_bool()?;
        let options=field["options"].as_array()?.iter().map(Value::as_str).collect::<Option<Vec<_>>>()?;
        if options.is_empty()||options.len()>64||options.iter().any(|s|!bounded(s,4096))||
            options.iter().copied().collect::<BTreeSet<_>>().len()!=options.len() {return None;}
        projected.push(json!({"id":fid,"question":question,"options":options,"descriptions":field["descriptions"],"allow_free_text":false,"multi_select":multi}));
    }
    Some(json!({"id":id,"kind":"user","source":CHOICE_SOURCE,"_route":"native_choice","status":"pending","read_only":false,
        "session":{"hostId":host,"harness":harness,"nativeSessionId":native},"fields":projected}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaudeAnswer {id:String,session:CodexSession,answers:BTreeMap<String,Vec<String>>}
async fn claude_answer(State(panel):State<Panel>,Json(answer):Json<ClaudeAnswer>)->Result<(StatusCode,Json<Value>),Error> {
    let ClaudeAnswer{id,session:CodexSession{host_id,harness,native_session_id},answers}=answer;
    if !valid_claude_id(&id)||!bounded(&host_id,512)||!bounded(&native_session_id,512)||
        answers.is_empty()||answers.len()>32||answers.iter().any(|(key,values)|
            !field_id(key)||values.is_empty()||values.len()>64||values.iter().any(|v|!bounded(v,4096))||
            values.iter().collect::<BTreeSet<_>>().len()!=values.len()) {
        return Err(error(StatusCode::BAD_REQUEST,"invalid_claude_question_answer"));
    }
    // Same exact owner registry as Codex; never accept instance/session refs
    // supplied by the UI. Native dispatcher re-reads the exact pending ID
    // and validates the whole option selection before any provider effect.
    let (panel,mapping)=panel.target(&harness,Some(&host_id),&native_session_id).await
        .map_err(|_|error(StatusCode::CONFLICT,"claude_question_unavailable"))?;
    let (Some(session_ref),Some(instance_ref))=(mapping["session_ref"].as_str(),mapping["owner"]["instance_ref"].as_str()) else {
        return Err(error(StatusCode::CONFLICT,"claude_question_unavailable"));
    };
    if panel.server.now().question_adapter()!=Some(QuestionAdapter::Claude) {
        return Err(error(StatusCode::CONFLICT,"claude_question_unavailable"));
    }
    let result=panel.server.now().panel_claude_answer(instance_ref.into(),host_id,harness,session_ref.into(),native_session_id,id,answers).await;
    let Some(result)=result else {return Ok((StatusCode::ACCEPTED,Json(json!({"ok":false,"status":"submitted_unconfirmed"}))));};
    let data=result.structured_content.unwrap_or_default();
    if result.is_error==Some(true) {
        return Err(error(StatusCode::CONFLICT,data["code"].as_str().unwrap_or("claude_question_unavailable")));
    }
    if data["status"]=="resolved" {Ok((StatusCode::OK,Json(json!({"ok":true,"status":"resolved"}))))}
    else {Ok((StatusCode::ACCEPTED,Json(json!({"ok":false,"status":"submitted_unconfirmed"}))))}
}

async fn read(State(panel):State<Panel>) -> Result<Json<Value>,Error> { pending_within(&panel,shared::PAGE_SECONDS).await.map(Json) }
pub(super) fn routes()->Router<Panel> {
    Router::new().route("/api/human-questions",get(read)).route("/api/human-questions/reply",post(common::reply))
}

#[cfg(test)]
mod slow_delivery_tests {
    use super::*;
    use herder::{application::scoped_stop::{ScopedAuthority,mcp_task_server::ScopedTaskServer},
        auth::identity::{Caller,ConnectionIdentity,PrincipalId,VerifiedPrincipal},
        mcp::{catalog,transport::{ApplicationFuture,ApplicationPort}}};
    use rmcp::model::CallToolResult;
    use std::sync::{Arc,atomic::{AtomicUsize,Ordering}};

    /// A chat that never confirms: each delivery hangs far longer than a page read.
    struct SlowChat(AtomicUsize);
    impl ApplicationPort for SlowChat {
        fn call<'a>(&'a self,_:&'a ConnectionIdentity,request:catalog::Request)->ApplicationFuture<'a>{
            Box::pin(async move {
                let value=match request {
                    catalog::Request::HumanRequest(catalog::HumanRequest::ListForPanel{..})=>json!({"questions":[{
                        "id":"human_request:instance:q","kind":"user","source":"human_request","status":"pending","read_only":true,
                        "delivery":"unconfirmed","session":{"hostId":"host","harness":"chatgpt","nativeSessionId":"n"},
                        "question":"Ответ сохранён, доставка не подтверждена. Вопрос: Какой цвет?"}],"partial":false}),
                    catalog::Request::HumanRequest(catalog::HumanRequest::DeliverKeptForPanel{..})=>{
                        self.0.fetch_add(1,Ordering::SeqCst);
                        tokio::time::sleep(std::time::Duration::from_secs(600)).await;
                        json!({"attempted":1})
                    }
                    _=>json!({"runs":[],"tasks":[]}),
                };
                Some(CallToolResult::structured(value))
            })
        }
    }

    #[tokio::test]
    async fn the_inbox_answers_before_a_slow_chat_gets_its_kept_answer() {
        let dir=tempfile::tempdir().unwrap();
        let authority=Arc::new(ScopedAuthority::new(dir.path().join("db"),dir.path().join("gate"),"fixture".into()).unwrap());
        let chat=Arc::new(SlowChat(AtomicUsize::new(0)));
        let server=Arc::new(ScopedTaskServer::new(ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal{id:PrincipalId("fixture".into())}),None),vec![],authority,chat.clone()));
        let panel=Panel{sources:crate::panel::fixed_sources(vec![crate::panel::Source::new("instance","host","chatgpt",server.clone())]),
            server:server.into(),harness:"chatgpt".into(),host:"host".into()};
        for _ in 0..2 {
            let data=tokio::time::timeout(std::time::Duration::from_secs(10),pending(&panel)).await.expect("the list does not wait for delivery").unwrap();
            let row=&data["questions"][0];
            assert_eq!((row["read_only"].clone(),row["delivery"].clone()),(json!(true),json!("unconfirmed")),"{data}");
            assert!(row["question"].as_str().unwrap().starts_with("Ответ сохранён, доставка не подтверждена"));
        }
        tokio::time::timeout(std::time::Duration::from_secs(5),async{while chat.0.load(Ordering::SeqCst)==0 {tokio::task::yield_now().await;}}).await.unwrap();
        assert_eq!(chat.0.load(Ordering::SeqCst),1,"delivery runs apart from the list, one try per source at a time");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_ordinary_user_question_is_answered_in_the_inbox_and_a_secret_stays_read_only() {
        let session=json!({"hostId":"h","harness":"chatgpt","nativeSessionId":"n"});
        let user=json!({"id":"human_request:i:q","kind":"user","source":"human_request","status":"pending","read_only":false,
            "session":session,"question":"Какой цвет?","options":[{"label":"Синий","description":"советую"},{"label":"Красный"}],
            "multi":false,"allow_free_text":false,"receipt":"never forwarded"});
        let secret=json!({"id":"human_request:i:s","kind":"secret","source":"human_request","status":"pending","read_only":true,
            "session":session,"question":"PRIVATE"});
        let row=ordinary_row(&user).unwrap();
        assert_eq!(row["read_only"],false);
        assert_eq!(row["fields"][0]["options"][0]["label"],"Синий");
        assert_eq!(row["fields"][0]["allow_free_text"],false);
        assert!(row.get("receipt").is_none());
        let mut projected=row.clone();
        common::project(&mut projected);
        assert_eq!(projected["fields"][0]["options"][0]["description"],"советую");
        let hidden=ordinary_row(&secret).unwrap();
        assert_eq!(hidden["read_only"],true);
        assert!(!hidden.to_string().contains("PRIVATE"));
        assert!(hidden.get("reply_in_chat").is_none());
        let mut plain=user.clone();
        plain["read_only"]=json!(true);
        plain["reply_in_chat"]=json!(true);
        assert_eq!(ordinary_row(&plain).unwrap()["reply_in_chat"],true);
        plain["delivery"]=json!("unconfirmed");
        assert!(ordinary_row(&plain).unwrap().get("reply_in_chat").is_none());
        let too_many=json!(["1","2","3","4","5","6","7"].map(|l|json!({"label":l})));
        let mut filed=user.clone();
        filed["read_only"]=json!(true);
        let filed=ordinary_row(&filed).unwrap();
        assert!(filed["read_only"]==true && filed.get("fields").is_none(),"a question herder filed itself is shown, not answered");
        for (index,(key,value)) in [("read_only",json!("no")),("options",too_many),("kind",json!("other")),("status",json!("answered"))].into_iter().enumerate() {
            let mut bad=user.clone();
            bad[key]=value;
            assert!(ordinary_row(&bad).is_none(),"case {index}");
        }
        let mut writable_secret=secret.clone();
        writable_secret["read_only"]=json!(false);
        assert!(ordinary_row(&writable_secret).is_none(),"a secret is never answered here");
    }
    #[test]
    fn codex_secret_projection_never_forwards_fields_or_raw_prompt() {
        let id=format!("codex:{}","a".repeat(64));
        let row=json!({"id":id,"kind":"secret","source":"codex","status":"pending","read_only":true,
            "session":{"hostId":"h","harness":"codex","nativeSessionId":"n"},"question":"private",
            "fields":[{"id":"secret","question":"DO_NOT_EXPOSE"}]});
        let item=codex_row(&row,"h","codex").unwrap();
        assert!(codex_row(&row,"wrong-host","codex").is_none());
        assert!(item.get("fields").is_none());
        assert!(item.get("question").is_none());
        assert!(!item.to_string().contains("DO_NOT_EXPOSE"));
    }
    #[test]
    fn only_typed_waiting_questions_appear() {
        let rows=workflow_rows(&json!({"runs":[
            {"id":"r","state":"waiting","human_questions":[{"question_id":"q1","question":"Which?","options":["A","B"],"native_form":true}]},
            {"id":"done","state":"completed","human_questions":[{"question_id":"q1","question":"stale"}]},
        ]})).unwrap();
        assert_eq!(rows.len(),1);
        assert_eq!(rows[0]["id"],"workflow:r:q1");
        assert_eq!(rows[0]["native_form"],true);
    }
}

#[cfg(test)]
mod claude_http_tests {
    use super::*;
    use herder::{
        application::scoped_stop::{ScopedAuthority,mcp_task_server::ScopedTaskServer},
        auth::identity::{Caller,ConnectionIdentity,PrincipalId,VerifiedPrincipal},
        mcp::{catalog,transport::{ApplicationFuture,ApplicationPort}},
    };
    use rmcp::model::CallToolResult;
    use std::sync::{Arc,atomic::{AtomicBool,AtomicUsize,Ordering},Mutex};

    fn question_id(letter:char)->String {format!("claude:{}",letter.to_string().repeat(64))}
    fn card(id:&str,host:&str)->Value {
        json!({"id":id,"kind":"user","source":"claude","status":"pending","read_only":false,
            "session":{"hostId":host,"harness":"claude","nativeSessionId":"fixture-session"},
            "fields":[{"id":"one","question":"Which?","options":["A","B"],"allow_free_text":false,"multi_select":false},
                {"id":"many","question":"Which items?","options":["X","Y","Z"],"allow_free_text":false,"multi_select":true}],
            "internal_secret":"must not escape"})
    }
    struct ClaudeOwner {answers:AtomicUsize, effects:AtomicUsize, closed:Mutex<BTreeSet<String>>, foreign:AtomicBool, slow:AtomicBool}
    impl ApplicationPort for ClaudeOwner {
        fn call<'a>(&'a self,identity:&'a ConnectionIdentity,request:catalog::Request)->ApplicationFuture<'a>{
            Box::pin(async move {
                assert!(matches!(identity.caller(),Caller::Principal(p) if p.id.0=="fixture-owner"));
                match request {
                    catalog::Request::Coordination{name:"goal_list",..}=>Some(CallToolResult::structured(json!({"tasks":[]}))),
                    catalog::Request::Session(catalog::Session::Resolve{harness,native_session_id,node_ref})=>{
                        if harness!="claude"||native_session_id!="fixture-session"||node_ref.as_deref()!=Some("fixture-host"){
                            return Some(CallToolResult::structured_error(json!({"code":"native_session_not_registered","effect":"none"})));
                        }
                        Some(CallToolResult::structured(json!({"session_ref":"session:fixture","owner":{
                            "instance_ref":"fixture-instance","node_ref":"fixture-host","harness":"claude","native_session_id":"fixture-session"}})))
                    }
                    catalog::Request::HumanRequest(catalog::HumanRequest::ListForPanel{..})=>
                        Some(CallToolResult::structured(json!({"questions":[],"partial":false}))),
                    catalog::Request::Workflow(catalog::Workflow::Runs{..}) if self.slow.load(Ordering::SeqCst)=>
                        Some(CallToolResult::structured(json!({"runs":[{"id":"r","state":"waiting",
                            "human_questions":[{"question_id":"q1","question":"Ship?","options":["Yes","No"]}]}]}))),
                    catalog::Request::HumanRequest(catalog::HumanRequest::DeliverKeptForPanel{..})=>
                        Some(CallToolResult::structured(json!({"attempted":0}))),
                    catalog::Request::Workflow(catalog::Workflow::Runs{..})=>
                        Some(CallToolResult::structured(json!({"runs":[]}))),
                    catalog::Request::HumanRequest(catalog::HumanRequest::ClaudeListForPanel{instance_ref,host_id,harness})=>{
                        assert_eq!((instance_ref.as_str(),host_id.as_str(),harness.as_str()),("fixture-instance","fixture-host","claude"));
                        // A timer, not `pending()`: a read runs on its own thread, which
                        // the end of the test can stop only at a timer.
                        if self.slow.load(Ordering::SeqCst) {tokio::time::sleep(std::time::Duration::from_secs(600)).await;}
                        let closed=self.closed.lock().unwrap();
                        let mut cards=Vec::new();
                        if self.foreign.load(Ordering::SeqCst) {cards.push(card(&question_id('f'),"foreign-host"));}
                        for id in [question_id('a'),question_id('b')] {
                            if !closed.contains(&id) {cards.push(card(&id,"fixture-host"));}
                        }
                        Some(CallToolResult::structured(json!({"questions":cards,"partial":false})))
                    }
                    catalog::Request::HumanRequest(catalog::HumanRequest::ClaudeAnswerForPanel{
                        instance_ref,host_id,harness,session_ref,native_session_id,id,answers
                    })=>{
                        assert_eq!((instance_ref.as_str(),host_id.as_str(),harness.as_str(),session_ref.as_str(),native_session_id.as_str()),
                            ("fixture-instance","fixture-host","claude","session:fixture","fixture-session"));
                        self.answers.fetch_add(1,Ordering::SeqCst);
                        let expected=BTreeMap::from([("one".to_owned(),vec!["B".to_owned()]),("many".to_owned(),vec!["X".to_owned(),"Z".to_owned()])]);
                        let mut closed=self.closed.lock().unwrap();
                        if answers!=expected || ![question_id('a'),question_id('b')].contains(&id) || !closed.insert(id.clone()) {
                            return Some(CallToolResult::structured_error(json!({"code":"claude_question_stale_or_denied","effect":"none"})));
                        }
                        self.effects.fetch_add(1,Ordering::SeqCst);
                        Some(CallToolResult::structured(json!({"status":if id==question_id('a'){"resolved"}else{"submitted_unconfirmed"}})))
                    }
                    other=>panic!("unexpected request {other:?}"),
                }
            })
        }
    }

    #[tokio::test]
    async fn claude_question_answers_once_through_common_reply_route() {
        let dir=tempfile::tempdir().unwrap();
        let authority=Arc::new(ScopedAuthority::new(dir.path().join("db"),dir.path().join("gate"),"fixture".into()).unwrap());
        let fixture=Arc::new(ClaudeOwner{answers:AtomicUsize::new(0),effects:AtomicUsize::new(0),closed:Mutex::new(BTreeSet::new()),foreign:AtomicBool::new(true),slow:AtomicBool::new(false)});
        let owner=Arc::new(ScopedTaskServer::new(ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal{id:PrincipalId("fixture-owner".into())}),None),vec![],authority,fixture.clone()).with_question_adapter(Some(QuestionAdapter::Claude)));
        let panel=Panel{sources:crate::panel::fixed_sources(vec![crate::panel::Source::new("fixture-instance","fixture-host","claude",owner.clone())]),server:owner.into(),harness:"claude".into(),host:"fixture-host".into()};
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base=format!("http://{}",listener.local_addr().unwrap());
        let server=tokio::spawn(async move {axum::serve(listener,crate::panel::routes(panel,None,false,false)).await.unwrap()});
        let client=reqwest::Client::builder().no_proxy().build().unwrap();
        let read=||client.get(format!("{base}/api/human-questions"));
        let listing=read().send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
        let rows=listing["questions"].as_array().unwrap();
        assert_eq!(rows.len(),2);
        assert_eq!(listing["partial"],true); // foreign row rejected, not silently accepted
        assert!(rows.iter().all(|r|r["session"]["hostId"]=="fixture-host"&&r.get("internal_secret").is_none()));
        assert_eq!(rows[0]["fields"][1]["multi"],true);
        assert_eq!(fixture.effects.load(Ordering::SeqCst),0);
        let url=format!("{base}/api/human-questions/reply");
        let payload=|id:String|json!({"id":id,"answers":{"one":["B"],"many":["X","Z"]}});
        // A row from another host never entered the inbox, so it is not answerable.
        let foreign=client.post(&url).json(&payload(question_id('f'))).send().await.unwrap();
        assert_ne!(foreign.json::<Value>().await.unwrap()["status"],"answered");
        assert_eq!(fixture.answers.load(Ordering::SeqCst),0);
        // A rejected row marks the source unavailable; replies then stay unconfirmed.
        fixture.foreign.store(false,Ordering::SeqCst);
        let duplicate=json!({"id":question_id('a'),"answers":{"one":["B"],"many":["X","X"]}});
        assert_eq!(client.post(&url).json(&duplicate).send().await.unwrap().status(),reqwest::StatusCode::BAD_REQUEST);
        assert_eq!(fixture.answers.load(Ordering::SeqCst),0);
        let reply=client.post(&url).json(&payload(question_id('a'))).send().await.unwrap();
        assert_eq!(reply.status(),reqwest::StatusCode::OK);
        assert_eq!(reply.json::<Value>().await.unwrap(),json!({"ok":true,"status":"answered"}));
        // A second press (another device, the notification) is told it is closed.
        let replay=client.post(&url).json(&payload(question_id('a'))).send().await.unwrap();
        assert_eq!(replay.json::<Value>().await.unwrap(),json!({"ok":false,"status":"already_closed"}));
        assert_eq!(fixture.effects.load(Ordering::SeqCst),1);
        let unconfirmed=client.post(&url).json(&payload(question_id('b'))).send().await.unwrap();
        assert_eq!(unconfirmed.json::<Value>().await.unwrap(),json!({"ok":false,"status":"unconfirmed"}));
        assert_eq!(fixture.effects.load(Ordering::SeqCst),2);
        for old in ["answer","codex-answer","claude-answer"]{
            let gone=client.post(format!("{base}/api/human-questions/{old}")).json(&payload(question_id('a'))).send().await.unwrap();
            assert!(matches!(gone.status().as_u16(),404|405),"{old}: {}",gone.status());
        }
        let after=read().send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
        assert!(after["questions"].as_array().unwrap().is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn a_source_slower_than_its_limit_does_not_hold_up_the_others() {
        let dir=tempfile::tempdir().unwrap();
        let authority=Arc::new(ScopedAuthority::new(dir.path().join("db"),dir.path().join("gate"),"fixture".into()).unwrap());
        let fixture=Arc::new(ClaudeOwner{answers:AtomicUsize::new(0),effects:AtomicUsize::new(0),closed:Mutex::new(BTreeSet::new()),foreign:AtomicBool::new(false),slow:AtomicBool::new(true)});
        let owner=Arc::new(ScopedTaskServer::new(ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal{id:PrincipalId("fixture-owner".into())}),None),vec![],authority,fixture.clone()).with_question_adapter(Some(QuestionAdapter::Claude)));
        let panel=Panel{sources:crate::panel::fixed_sources(vec![crate::panel::Source::new("fixture-instance","fixture-host","claude",owner.clone())]),server:owner.into(),harness:"claude".into(),host:"fixture-host".into()};
        let started=std::time::Instant::now();
        // The Claude source never answers; the workflow question still arrives.
        let value=snapshot(&panel,std::time::Duration::from_millis(200)).await.unwrap();
        assert!(started.elapsed()<std::time::Duration::from_secs(10));
        let rows=value["questions"].as_array().unwrap();
        assert_eq!(rows.len(),1);
        assert_eq!(rows[0]["id"],"workflow:r:q1");
        assert_eq!(rows[0]["origin"],"workflow");
        assert_eq!(value["failed_sources"],json!(["claude:fixture-host:fixture-instance"]));
        let asked:Vec<_>=value["sources"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        for name in ["workflow","goal","claude:fixture-host:fixture-instance","human_request:fixture-host:fixture-instance"]{
            assert!(asked.contains(&name),"{name}");
        }
    }
}
