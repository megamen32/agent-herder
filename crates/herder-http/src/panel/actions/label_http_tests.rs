//! Actual panel HTTP; only owner registry is faked, no native adapter.
#[cfg(test)]
const FIXTURE_HARNESS: &str = "codex";

use super::*;
use herder::{application::scoped_stop::{ScopedAuthority,mcp_task_server::ScopedTaskServer},auth::identity::{Caller,ConnectionIdentity,PrincipalId,VerifiedPrincipal},mcp::transport::{ApplicationFuture,ApplicationPort}};
use rmcp::model::CallToolResult;
use std::{sync::Arc,path::{Path,PathBuf}};

struct Registry(u8);
impl ApplicationPort for Registry {
    fn call<'a>(&'a self,identity:&'a ConnectionIdentity,request:catalog::Request)->ApplicationFuture<'a>{
        Box::pin(async move{
            assert!(matches!(identity.caller(),Caller::Principal(p) if p.id.0=="fixture-owner"));
            let catalog::Request::Session(catalog::Session::Resolve{harness,native_session_id,node_ref})=request else {panic!("unexpected native operation {request:?}")};
            match node_ref.as_deref(){
                Some(host @ ("a"|"b")) if harness==FIXTURE_HARNESS && native_session_id=="same" => Some(CallToolResult::structured(json!({"session_ref":format!("ref-{host}-{}",self.0),"complete":true,"owner":{"instance_ref":format!("instance-{host}-{}",self.0),"node_ref":host,"harness":harness,"native_session_id":native_session_id}}))),
                _=>Some(CallToolResult::structured_error(json!({"code":"native_session_not_registered","effect":"none"}))),
            }
        })
    }
}
fn panel(dir:&Path,epoch:u8)->Panel{
    let authority=Arc::new(ScopedAuthority::new(dir.join("db"),dir.join("gate"),"fixture".into()).unwrap());
    let owner=Arc::new(ScopedTaskServer::new(ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal{id:PrincipalId("fixture-owner".into())}),None),vec![],authority,Arc::new(Registry(epoch))));
    Panel{sources:crate::panel::fixed_sources(vec![crate::panel::Source::new(&format!("instance-a-{epoch}"),"a",FIXTURE_HARNESS,owner.clone()),crate::panel::Source::new(&format!("instance-b-{epoch}"),"b",FIXTURE_HARNESS,owner.clone())]),server:owner.into(),harness:FIXTURE_HARNESS.into(),host:"a".into()}
}
#[tokio::test]
async fn label_http_exact_host_restart_and_no_native_rename(){
    let dir=tempfile::tempdir().unwrap();
    let store=dir.path().join("labels");
    let initial=panel(dir.path(),1);
    let serve=|panel:Panel,store:PathBuf| async move {
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base=format!("http://{}/api/sessions/label",listener.local_addr().unwrap());
        let router=crate::panel::routes(panel,None,false,false).layer(axum::Extension(labels::LabelDirectory(store)));
        let task=tokio::spawn(async move{axum::serve(listener,router).await.unwrap()});
        (base,task)
    };
    let client=reqwest::Client::builder().no_proxy().build().unwrap();
    let (base,server)=serve(initial,store.clone()).await;
    let get=|base:&str,host:&str|client.get(base).query(&[("harness","codex"),("sessionId","same"),("hostId",host)]);
    let a=get(&base,"a").send().await.unwrap();
    assert_eq!(a.status(),reqwest::StatusCode::OK);
    assert_eq!(a.json::<Value>().await.unwrap()["label"],json!({}));
    let set=|base:&str,host:&str,fields:Value|{
        let mut body=json!({"harness":"codex","sessionId":"same","hostId":host});
        body.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        client.post(base).json(&body)
    };
    let saved=set(&base,"a",json!({"project":"  project A  ","goal":"first"})).send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
    assert_eq!((saved["ok"].clone(),saved["renamed"].clone()),(json!(true),json!(false)));
    set(&base,"b",json!({"project":"project B"})).send().await.unwrap().error_for_status().unwrap();
    set(&base,"a",json!({"stage":"second","goal":""})).send().await.unwrap().error_for_status().unwrap();
    assert!(!get(&base,"foreign").send().await.unwrap().status().is_success());
    assert!(!client.get(&base).query(&[("harness","codex"),("sessionId","same")]).send().await.unwrap().status().is_success());
    server.abort();
    let (base,server)=serve(panel(dir.path(),2),store.clone()).await;
    assert_eq!(get(&base,"a").send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap()["label"],json!({"project":"project A","stage":"second","goal":""}));
    assert_eq!(get(&base,"b").send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap()["label"],json!({"project":"project B"}));
    let (x,y)=tokio::join!(set(&base,"a",json!({"project":"concurrent"})).send(),set(&base,"a",json!({"goal":"new goal"})).send());
    x.unwrap().error_for_status().unwrap();y.unwrap().error_for_status().unwrap();
    assert_eq!(get(&base,"a").send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap()["label"],json!({"project":"concurrent","goal":"new goal","stage":"second"}));
    assert!(!set(&base,"a",json!({"goal":null})).send().await.unwrap().status().is_success());
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&store).unwrap().permissions().mode()&0o777,0o700);
    for entry in std::fs::read_dir(&store).unwrap(){
        let path=entry.unwrap().path();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode()&0o777,0o600);
        if path.extension().is_some_and(|x|x=="json") && std::fs::read_to_string(&path).unwrap().contains("concurrent"){
            std::fs::write(path,b"invalid json").unwrap();
        }
    }
    assert_eq!(get(&base,"a").send().await.unwrap().status(),reqwest::StatusCode::SERVICE_UNAVAILABLE);
    server.abort();
}
