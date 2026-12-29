//! Central owner inbox. Ordinary requests stay in their protected Notice
//! resolution protocol; workflow and typed Codex input use exact native routes.
use super::{Error, Panel, error};
use axum::{Json, Router, extract::State, http::StatusCode, routing::{get, post}};
use serde::Deserialize;
use serde_json::{Value,json};
use std::collections::BTreeMap;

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
                "source":"workflow","status":"pending","read_only":false,
                "run_id":run_id,"question_id":question_id,"options":options,"native_form":q["native_form"]==true,
                "project":run["project"],"created_at":q["created_at"],"session":{"title":run["title"],"harness":run["harness"]}
            }))
        })
    }).collect())
}

/// Called only from the owner-authorized HTTP route/notification service.
/// Read each current owner instance once; no fanout across all its sessions.
pub(super) async fn pending(panel: &Panel) -> Result<Value, Error> {
    let sources = panel.sources();
    let ordinary = futures_util::future::join_all(sources.iter().map(|source| async move {
        source.server.panel_human_requests(source.instance.clone(),source.host.clone(),source.harness.clone()).await
    }));
    let codex = futures_util::future::join_all(sources.iter().filter(|source|source.harness=="codex").map(|source| async move {
        source.server.panel_codex_questions(source.instance.clone(),source.host.clone(),source.harness.clone()).await
    }));
    let workflows = panel.call("workflow_runs",json!({"state":"waiting","limit":500}));
    let (ordinary,workflows,codex) = tokio::join!(ordinary,workflows,codex);
    let mut partial = false;
    let mut items = BTreeMap::new();
    let mut insert = |row:Value| {
        if let Some(id) = row["id"].as_str().map(str::to_owned) {
            items.entry(id).or_insert(row);
        }
    };
    match workflows {
        Ok(value) => {
            if value["runs"].as_array().is_some_and(|rows| rows.len()>=500) { partial=true; }
            if let Some(rows)=workflow_rows(&value) { for row in rows { insert(row); } }
            else { partial=true; }
        }
        Err(_) => partial=true,
    }
    for result in ordinary {
        let Some(result)=result else { partial=true;continue; };
        if result.is_error==Some(true) { partial=true;continue; }
        let Some(data)=result.structured_content else { partial=true;continue; };
        if data["partial"]==true { partial=true; }
        let Some(rows)=data["questions"].as_array() else { partial=true;continue; };
        for row in rows {
            // The owner adapter exposes only verified display fields; never
            // forward receipt, answer, incident detail or a secret prompt.
            if row["source"]!="human_request" || row["status"]!="pending" || row["read_only"]!=true { partial=true;continue; }
            let (Some(id),Some(kind),Some(session))=(row["id"].as_str(),row["kind"].as_str(),row["session"].as_object()) else { partial=true;continue; };
            if !matches!(kind,"user"|"secret") { partial=true;continue; }
            let (Some(host),Some(harness),Some(native))=(session.get("hostId").and_then(Value::as_str),session.get("harness").and_then(Value::as_str),session.get("nativeSessionId").and_then(Value::as_str)) else { partial=true;continue; };
            let mut item=json!({"id":id,"kind":kind,"source":"human_request","status":"pending","read_only":true,
                "session":{"hostId":host,"harness":harness,"nativeSessionId":native}});
            if let Some(title)=session.get("title") { item["session"]["title"]=title.clone(); }
            if let Some(project)=row["project"].as_str() { item["project"]=json!(project); }
            if let Some(created)=row["created_at"].as_str() { item["created_at"]=json!(created); }
            if kind=="user" { if let Some(text)=row["question"].as_str(){item["question"]=json!(text);} }
            insert(item);
        }
    }
    for result in codex {
        let Some(data)=result.filter(|r|r.is_error!=Some(true)).and_then(|r|r.structured_content) else {partial=true;continue;};
        if data["partial"]==true {partial=true;}
        let Some(rows)=data["questions"].as_array() else {partial=true;continue;};
        for row in rows {
            if let Some(item)=codex_row(row) {insert(item);} else {partial=true;}
        }
    }
    Ok(json!({"questions":items.into_values().collect::<Vec<_>>(),"partial":partial}))
}

fn codex_row(row:&Value)->Option<Value> {
    let id=row["id"].as_str().filter(|id|valid_codex_id(id))?;
    let kind=row["kind"].as_str()?;
    let secret=kind=="secret";
    if !matches!(kind,"user"|"secret") || row["source"]!="codex" || row["status"]!="pending"
        || row["read_only"].as_bool()!=Some(secret) || row["session"]["harness"]!="codex" {return None;}
    let host=row["session"]["hostId"].as_str()?;
    let native=row["session"]["nativeSessionId"].as_str()?;
    let mut item=json!({"id":id,"kind":kind,"source":"codex","status":"pending","read_only":secret,
        "session":{"hostId":host,"harness":"codex","nativeSessionId":native}});
    if let Some(title)=row["session"]["title"].as_str() { item["session"]["title"]=json!(title); }
    if let Some(project)=row["project"].as_str() { item["project"]=json!(project); }
    if let Some(created)=row["created_at"].as_str() { item["created_at"]=json!(created); }
    if !secret {
        let fields=row["fields"].as_array()?;
        if fields.is_empty() || fields.len()>32 {return None;}
        let fields=fields.iter().map(|f|Some(json!({"id":f["id"].as_str()?,"question":f["question"].as_str()?,
            "options":f["options"].as_array()?.iter().map(Value::as_str).collect::<Option<Vec<_>>>()?,
            "allow_free_text":f["allow_free_text"].as_bool()?}))).collect::<Option<Vec<_>>>()?;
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
    if !valid_codex_id(&id)||harness!="codex"||host_id.is_empty()||native_session_id.is_empty()||answers.is_empty()||answers.len()>32
        || answers.iter().any(|(key,value)|key.is_empty()||key.len()>256||value.trim().is_empty()||value.len()>4096) {
        return Err(error(StatusCode::BAD_REQUEST,"invalid_codex_question_answer"));
    }
    let (panel,mapping)=panel.target(&harness,Some(&host_id),&native_session_id).await?;
    let (Some(session_ref),Some(instance_ref))=(mapping["session_ref"].as_str(),mapping["owner"]["instance_ref"].as_str()) else {
        return Err(error(StatusCode::NOT_FOUND,"unknown session"));
    };
    let result=panel.server.now().panel_codex_answer(instance_ref.into(),host_id,harness,session_ref.into(),native_session_id,id,answers).await;
    let Some(result)=result else {return Ok((StatusCode::ACCEPTED,Json(json!({"ok":false,"status":"submitted_unconfirmed"}))));};
    let data=result.structured_content.unwrap_or_default();
    if result.is_error==Some(true) {
        return Err(error(StatusCode::CONFLICT,data["code"].as_str().unwrap_or("codex_question_unavailable")));
    }
    if data["status"]=="resolved" {Ok((StatusCode::OK,Json(json!({"ok":true,"status":"resolved"}))))}
    else {Ok((StatusCode::ACCEPTED,Json(json!({"ok":false,"status":"submitted_unconfirmed"}))))}
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer { run_id:String, question_id:String, text:String }

fn answer_arguments(answer: Answer) -> Result<Value, Error> {
    if answer.run_id.trim().is_empty() || answer.run_id.len()>256 || answer.question_id.trim().is_empty()
        || answer.question_id.len()>256 || answer.text.trim().is_empty() || answer.text.len()>4096
    { return Err(error(StatusCode::BAD_REQUEST,"invalid_human_question_answer")); }
    Ok(json!({"run_id":answer.run_id,"question_id":answer.question_id,"text":answer.text}))
}

async fn read(State(panel):State<Panel>) -> Result<Json<Value>,Error> { pending(&panel).await.map(Json) }
async fn answer(State(panel):State<Panel>,Json(answer):Json<Answer>) -> Result<Json<Value>,Error> {
    let arguments=answer_arguments(answer)?;
    // The existing application verifies the caller, run affinity, pending
    // question id and exact child delivery/native form; no second route.
    panel.call("workflow_answer",arguments).await?;
    Ok(Json(json!({"ok":true})))
}
pub(super) fn routes()->Router<Panel> {
    Router::new().route("/api/human-questions",get(read)).route("/api/human-questions/answer",post(answer)).route("/api/human-questions/codex-answer",post(codex_answer))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn codex_secret_projection_never_forwards_fields_or_raw_prompt() {
        let id=format!("codex:{}","a".repeat(64));
        let row=json!({"id":id,"kind":"secret","source":"codex","status":"pending","read_only":true,
            "session":{"hostId":"h","harness":"codex","nativeSessionId":"n"},"question":"private",
            "fields":[{"id":"secret","question":"DO_NOT_EXPOSE"}]});
        let item=codex_row(&row).unwrap();
        assert!(item.get("fields").is_none());
        assert!(item.get("question").is_none());
        assert!(!item.to_string().contains("DO_NOT_EXPOSE"));
    }
    #[test]
    fn only_typed_waiting_questions_appear_and_answer_cannot_target_another_source() {
        let rows=workflow_rows(&json!({"runs":[
            {"id":"r","state":"waiting","human_questions":[{"question_id":"q1","question":"Which?","options":["A","B"],"native_form":true}]},
            {"id":"done","state":"completed","human_questions":[{"question_id":"q1","question":"stale"}]},
        ]})).unwrap();
        assert_eq!(rows.len(),1);
        assert_eq!(rows[0]["id"],"workflow:r:q1");
        assert_eq!(rows[0]["native_form"],true);
        assert_eq!(answer_arguments(Answer{run_id:"r".into(),question_id:"q1".into(),text:"A".into()}).unwrap(),
            json!({"run_id":"r","question_id":"q1","text":"A"}));
        assert!(serde_json::from_value::<Answer>(json!({"run_id":"r","question_id":"q1","text":"A","kind":"secret"})).is_err());
    }
}
