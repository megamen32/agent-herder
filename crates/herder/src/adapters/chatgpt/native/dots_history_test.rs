//! Actual limited Dot reader, with only the page/transport boundary faked. No account or real browser.
use super::*;
use crate::{adapters::{browser::page::PageConnection,cdp::CdpTargetIdentity},application::{browser_chat_parent::BrowserMcp,completion::ParentSinkError}};
use std::sync::{Arc,Mutex};

const TBO:&str="11111111-2222-4333-8444-555555555555~0123456789abcdef0123456789abcdef";
const ROOM:&str="0123456789abcdef0123456789abcdef";
fn id(n:u32)->String {format!("{ROOM}~m{n:02}")}
fn page(numbers: impl IntoIterator<Item=u32>)->Value {
    json!({"items":numbers.into_iter().map(|n|json!({"id":id(n),"created_at":format!("2026-12-20T10:{n:02}:00Z"),"account_user_id":"owner","content":{"text":format!("row {n}")},"deleted_at":null})).collect::<Vec<_>>(),"prev_cursor":null,"next_cursor":null})
}
struct Fake {
    scope:String,
    response:Vec<Value>,
    calls:Mutex<Vec<Value>>,
}
impl BrowserMcp for Fake {
    fn call(&self,tool:&str,args:Value)->Result<Value,ParentSinkError> {
        crate::adapters::browser::schema_check::assert_valid(tool,&args);
        Ok(match tool {
            "browser_tab_claim"=>json!({"lease":{"leaseId":"lease-1"},"sessionId":"session"}),
            "browser_cdp"=>{
                let expression=args["params"]["expression"].as_str().unwrap_or_default();
                if !expression.starts_with("/* herder.chatgpt.dotRead */") {
                    return Ok(json!({"result":{"value":true}}));
                }
                let parameters:Value=serde_json::from_str(expression.rsplit_once(",\n").unwrap().1.strip_suffix(')').unwrap()).unwrap();
                let mut calls=self.calls.lock().unwrap();
                let response=self.response.get(calls.len()).expect("unexpected extra read").clone();
                calls.push(parameters);
                let value=if response["status"]==429 {
                    json!({"origin":"https://chatgpt.com","scope":self.scope,"error":"provider","status":429,"retryAfter":"30"})
                } else {
                    json!({"origin":"https://chatgpt.com","scope":self.scope,"network":true,"value":{"tbo":{"id":TBO,"messaging_room_id":ROOM,"owner_account_user_id":"owner"},"page":response}})
                };
                json!({"result":{"value":value}})
            }
            _=>Value::Null,
        })
    }
}
async fn fixture_reader(fake:Arc<Fake>,profile:&str)->ChatGptReader {
    let identity=CdpTargetIdentity {node_id:"fixture".into(),instance_id:"fixture".into(),browser_context_id:profile.into(),target_id:String::new()};
    let connection=PageConnection::claim_bezbrowser(fake.clone(),profile.into(),identity,Some("bezbrowser-tab-5"),"https://chatgpt.com",None,None).await.unwrap();
    ChatGptReader::from_extension(connection,&fake.scope,false)
}
#[tokio::test]
async fn limited_dot_reader_uses_two_exact_pages_and_no_unnecessary_third_read() {
    let fake=Arc::new(Fake {scope:"a".repeat(64),response:vec![page(21..=40),page(1..=20)],calls:Mutex::new(vec![])});
    let mut reader=fixture_reader(fake.clone(),"dot-before-success").await;
    let snapshot=reader.dot_history_snapshot(&dots::session_id(TBO).unwrap(),30).await.unwrap();
    assert_eq!(snapshot.messages.into_iter().map(|row|row.id).collect::<Vec<_>>(),(11..=40).map(id).collect::<Vec<_>>());
    assert_eq!(snapshot.omitted,Some(true));
    let calls=fake.calls.lock().unwrap();
    assert_eq!(calls.len(),2);
    assert_eq!(calls[0]["history"],true); assert_eq!(calls[0]["limit"],20); assert!(calls[0].get("before").is_none());
    assert_eq!(calls[1]["before"],id(21)); assert_eq!(calls[1]["limit"],20);
    assert!(calls.iter().all(|args|args["tbo"]==TBO));
}
#[tokio::test]
async fn later_rate_limit_keeps_the_verified_suffix_but_first_failure_stays_failure() {
    let fake=Arc::new(Fake {scope:"b".repeat(64),response:vec![page(21..=40),json!({"status":429})],calls:Mutex::new(vec![])});
    let mut reader=fixture_reader(fake.clone(),"dot-before-refused").await;
    let snapshot=reader.dot_history_snapshot(&dots::session_id(TBO).unwrap(),30).await.unwrap();
    assert_eq!(snapshot.messages.into_iter().map(|row|row.id).collect::<Vec<_>>(),(21..=40).map(id).collect::<Vec<_>>());
    assert_eq!(snapshot.omitted,Some(true));
    assert_eq!(fake.calls.lock().unwrap().len(),2);
    let fake=Arc::new(Fake {scope:"c".repeat(64),response:vec![json!({"status":429})],calls:Mutex::new(vec![])});
    let mut second=fixture_reader(fake.clone(),"dot-before-first-refused").await;
    assert!(matches!(second.dot_history_snapshot(&dots::session_id(TBO).unwrap(),30).await,Err(ChatGptReadError::ProviderStatus(429))));
    assert_eq!(fake.calls.lock().unwrap().len(),1);
}
