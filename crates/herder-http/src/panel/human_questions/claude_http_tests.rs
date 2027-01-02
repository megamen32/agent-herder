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
    let server=tokio::spawn(async move {axum::serve(listener,crate::panel::routes(panel,None,false,false,false)).await.unwrap()});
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
    let value = snapshot(&panel, std::time::Duration::from_millis(200), None)
        .await
        .unwrap();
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
