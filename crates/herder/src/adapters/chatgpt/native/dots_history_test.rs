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
                let value=if let Some(value)=response.get("envelope") {
                    value.clone()
                } else if response["status"]==429 {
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
    ChatGptReader::from_connection(connection,&fake.scope,false)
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

fn envelope(scope:&str,tbo:Value,page:Value)->Value {
    json!({"envelope":{"origin":"https://chatgpt.com","scope":scope,"network":true,"value":{"tbo":tbo,"page":page}}})
}
fn document()->Value {json!({"id":TBO,"messaging_room_id":ROOM,"owner_account_user_id":"owner"})}

#[tokio::test]
async fn first_page_shape_drift_retains_legacy_projection_and_never_pages() {
    let mut unknown=page([1,2,3]); unknown["items"][1]=json!({"future":"shape"});
    let mut malformed_id=page([1,2,3]); malformed_id["items"][1]["id"]=json!(false);
    let mut bad_time=page([1,2,3]); bad_time["items"][1]["created_at"]=json!("not a timestamp");
    let disorder=page([3,1,2]);
    let mut conflict=page([1,1,3]); conflict["items"][1]["content"]["text"]=json!("different words");
    let mut missing_doc=document(); missing_doc.as_object_mut().unwrap().remove("id");
    for (case,tbo,first,limit,expected) in [
        ("unknown",document(),unknown,30,vec![1,3]),
        ("malformed-id",document(),malformed_id,30,vec![1,3]),
        ("bad-time",document(),bad_time,2,vec![2,3]),
        ("disorder",document(),disorder,30,vec![3,1,2]),
        ("conflict",document(),conflict,30,vec![1,3]),
        ("missing-doc",missing_doc,page([1,2,3]),2,vec![2,3]),
    ] {
        let scope="d".repeat(64);
        let fake=Arc::new(Fake {scope:scope.clone(),response:vec![envelope(&scope,tbo,first)],calls:Mutex::new(vec![])});
        let mut reader=fixture_reader(fake.clone(),&format!("dot-fallback-{case}")).await;
        let snapshot=reader.dot_history_snapshot(&dots::session_id(TBO).unwrap(),limit).await.unwrap();
        assert_eq!(snapshot.messages.into_iter().map(|row|row.id).collect::<Vec<_>>(),expected.into_iter().map(id).collect::<Vec<_>>(),"{case}");
        assert_eq!(snapshot.omitted,Some(true));
        assert_eq!(fake.calls.lock().unwrap().len(),1);
    }
}

#[tokio::test]
async fn explicit_foreign_identity_cannot_use_legacy_projection() {
    let scope="e".repeat(64);
    let mut malformed=page([1,2,3]); malformed["items"][1]=Value::Null;
    let mut cases=Vec::new();
    for key in ["room_id","messaging_room_id","tbo_id","owner_account_user_id"] {
        let mut foreign=malformed.clone(); foreign[key]=json!("foreign");
        cases.push((key.to_owned(),envelope(&scope,document(),foreign)));
    }
    let mut wrong_doc=document(); wrong_doc["id"]=json!("foreign");
    cases.push(("document".into(),envelope(&scope,wrong_doc,malformed.clone())));
    for (key,value) in [("origin","https://example.invalid"),("scope","foreign")] {
        let mut response=envelope(&scope,document(),malformed.clone());
        response["envelope"][key]=json!(value);
        cases.push((key.into(),response));
    }
    for (case,response) in cases {
        let fake=Arc::new(Fake {scope:scope.clone(),response:vec![response],calls:Mutex::new(vec![])});
        let mut reader=fixture_reader(fake.clone(),&format!("dot-foreign-{case}")).await;
        assert!(reader.dot_history_snapshot(&dots::session_id(TBO).unwrap(),30).await.is_err(),"{case}");
        assert_eq!(fake.calls.lock().unwrap().len(),1);
    }
}

/// Live 26.12 (pro100): every read of the room asked for up to ten pages again and held the runner for up to 45 s.
#[tokio::test]
async fn a_second_read_of_the_room_asks_only_for_the_newest_page() {
    let scope="9".repeat(64);
    let response=[page(21..=40),page(1..=20),page(23..=42),page(50..=59),page(38..=49)].map(|page|envelope(&scope,document(),page)).to_vec();
    let fake=Arc::new(Fake{scope,response,calls:Mutex::new(vec![])});
    let mut reader=fixture_reader(fake.clone(),"dots-history-memory").await;
    let mut read=async || {
        let snapshot=reader.dot_history_snapshot(&dots::session_id(TBO).unwrap(),30).await.unwrap();
        snapshot.messages.into_iter().map(|row|row.id).collect::<Vec<_>>()
    };
    assert_eq!(read().await,(11..=40).map(id).collect::<Vec<_>>());
    assert_eq!(fake.calls.lock().unwrap().len(),2);
    assert_eq!(read().await,(13..=42).map(id).collect::<Vec<_>>());
    assert_eq!(fake.calls.lock().unwrap().len(),3,"what was loaded before is not asked for again");
    // Nothing in common with what is remembered: messages in between may be missing, so older pages are asked for
    // until one reaches it.
    assert_eq!(read().await,(30..=59).map(id).collect::<Vec<_>>());
    assert_eq!(fake.calls.lock().unwrap()[4]["before"],id(50));
    assert_eq!(fake.calls.lock().unwrap().len(),5);
}
