//! Tests of the Web Push store, keys and the fake push service.
use super::*;
fn fixture(endpoint:&str)->Subscription{
    // Public RFC-format test keys; no real browser subscription or network.
    let private=web_push_native::p256::SecretKey::from_slice(&[2_u8;32]).unwrap();
    use web_push_native::p256::elliptic_curve::sec1::ToSec1Point;
    Subscription{name:"Desktop".into(),endpoint:endpoint.into(),expiration_time:None,keys:Keys{
        p256dh:URL_SAFE_NO_PAD.encode(private.public_key().to_sec1_point(false).as_bytes()),
        auth:URL_SAFE_NO_PAD.encode([7_u8;16])}}
}
#[test]
fn only_vendor_https_endpoints_and_valid_browser_keys_are_accepted(){
    for endpoint in ["https://fcm.googleapis.com/fcm/send/fixture","https://updates.push.services.mozilla.com/wpush/v2/fixture","https://web.push.apple.com/fixture"]{
        assert!(subscription_keys(&fixture(endpoint)).is_some());
    }
    for endpoint in ["http://fcm.googleapis.com/fcm/send/fixture","https://127.0.0.1/fixture","https://fcm.googleapis.com.evil.example/token",
        "https://fcm.googleapis.com@evil.example/token","https://fcm.googleapis.com:444/token","https://web.push.apple.com/token#fragment"]{
        assert!(!allowed_endpoint(endpoint));
    }
    let mut bad=fixture("https://fcm.googleapis.com/fcm/send/fixture");bad.keys.auth="invalid".into();
    assert!(subscription_keys(&bad).is_none());
}
#[test]
fn durable_owner_binding_and_dedup_never_grants_foreign_device(){
    let mut store=Store::new(Connection::open_in_memory().unwrap()).unwrap();
    let sub=fixture("https://fcm.googleapis.com/fcm/send/fixture");
    assert_eq!(store.save("alice","key",&sub,100).unwrap(),Save::Saved);
    assert_eq!(store.save("bob","key",&sub,100).unwrap(),Save::ForeignEndpoint);
    assert!(store.subscriptions("bob","key").unwrap().is_empty());
    store.remove("bob",&sub.endpoint).unwrap();
    assert_eq!(store.subscriptions("alice","key").unwrap().len(),1);
    store.observe("alice",&["workflow:r:q".into()],900).unwrap();
    assert!(store.claim("alice",&sub.endpoint,"workflow:r:q",1000).unwrap());
    assert!(!store.claim("alice",&sub.endpoint,"workflow:r:q",1010).unwrap());
    assert!(store.claim("alice",&sub.endpoint,"workflow:r:q",1060).unwrap());
    store.accepted("alice",&sub.endpoint,"workflow:r:q").unwrap();
    assert!(!store.claim("alice",&sub.endpoint,"workflow:r:q",5000).unwrap());
    assert_eq!(store.save("alice","key",&sub,5500).unwrap(),Save::Saved);
    assert!(!store.claim("alice",&sub.endpoint,"workflow:r:q",6000).unwrap());
    store.remove("alice",&sub.endpoint).unwrap();
    assert_eq!(store.save("bob","key",&sub,7000).unwrap(),Save::Saved);
}
fn look(rows:&[(&str,&str)],sources:&[&str],failed:&[&str])->Read{
    Read{rows:rows.iter().map(|(i,o)|((*i).to_owned(),(*o).to_owned())).collect(),
        sources:sources.iter().map(|s|(*s).to_owned()).collect(),failed:failed.iter().map(|s|(*s).to_owned()).collect()}
}
const CODEX:&str="codex:h:codex-local";
#[test]
fn a_source_failing_for_ever_does_not_silence_a_new_question_of_another(){
    let mut store=Store::new(Connection::open_in_memory().unwrap()).unwrap();
    let sub=fixture("https://fcm.googleapis.com/fcm/send/fixture");
    assert_eq!(store.save("o","key",&sub,100).unwrap(),Save::Saved);
    // codex never answers; goal answers. Old pending goal question is baseline.
    store.record("o",&look(&[("workflow:r:old","goal")],&["goal",CODEX],&[CODEX]),120).unwrap();
    assert!(!store.claim("o",&sub.endpoint,"workflow:r:old",121).unwrap());
    store.record("o",&look(&[("workflow:r:old","goal"),("workflow:r:new","goal")],&["goal",CODEX],&[CODEX]),140).unwrap();
    assert!(store.claim("o",&sub.endpoint,"workflow:r:new",141).unwrap());
    store.accepted("o",&sub.endpoint,"workflow:r:new").unwrap();
    assert!(!store.claim("o",&sub.endpoint,"workflow:r:new",500).unwrap());
}
#[test]
fn question_asked_while_herder_was_down_rings_once_after_start(){
    let dir=tempfile::tempdir().unwrap();
    let path=dir.path().join("subscriptions.sqlite");
    let sub=fixture("https://fcm.googleapis.com/fcm/send/fixture");
    let mut store=Store::new(Connection::open(&path).unwrap()).unwrap();
    assert_eq!(store.save("o","key",&sub,100).unwrap(),Save::Saved);
    store.record("o",&look(&[("workflow:r:old","workflow")],&["workflow"],&[]),120).unwrap();
    drop(store);
    // Restart. The question asked meanwhile is new, the old one stays baseline.
    let store=Store::new(Connection::open(&path).unwrap()).unwrap();
    let rows=[("workflow:r:old","workflow"),("workflow:r:while-down","workflow")];
    store.record("o",&look(&rows,&["workflow"],&[]),900).unwrap();
    assert!(!store.claim("o",&sub.endpoint,"workflow:r:old",901).unwrap());
    assert!(store.claim("o",&sub.endpoint,"workflow:r:while-down",901).unwrap());
    store.accepted("o",&sub.endpoint,"workflow:r:while-down").unwrap();
    drop(store);
    // Another restart: nothing rings twice.
    let store=Store::new(Connection::open(&path).unwrap()).unwrap();
    store.record("o",&look(&rows,&["workflow"],&[]),2000).unwrap();
    for (id,_) in rows{assert!(!store.claim("o",&sub.endpoint,id,2001).unwrap(),"{id}");}
}
#[test]
fn question_older_than_the_device_never_rings_after_restart_or_late_first_answer(){
    let dir=tempfile::tempdir().unwrap();
    let path=dir.path().join("subscriptions.sqlite");
    let sub=fixture("https://fcm.googleapis.com/fcm/send/fixture");
    let mut store=Store::new(Connection::open(&path).unwrap()).unwrap();
    // Seen days before the device subscribed (no device: no look; legacy row).
    store.observe("o",&["workflow:r:ancient".into()],50).unwrap();
    assert_eq!(store.save("o","key",&sub,100).unwrap(),Save::Saved);
    // codex is down at first; its old question is not seen yet.
    store.record("o",&look(&[("workflow:r:ancient","workflow")],&["workflow",CODEX],&[CODEX]),120).unwrap();
    assert!(!store.claim("o",&sub.endpoint,"workflow:r:ancient",121).unwrap());
    drop(store);
    let store=Store::new(Connection::open(&path).unwrap()).unwrap();
    // codex answers for the first time after the restart: its rows are its baseline.
    let codex_old=format!("codex:{}","a".repeat(64));
    let rows=[("workflow:r:ancient","workflow"),(codex_old.as_str(),CODEX)];
    store.record("o",&look(&rows,&["workflow",CODEX],&[]),900).unwrap();
    for (id,_) in rows{assert!(!store.claim("o",&sub.endpoint,id,901).unwrap(),"{id}");}
    assert!(store.failing("o").unwrap().is_empty());
    // A second device later hears neither; a really new codex question rings on both.
    let mut store=store;
    let phone=fixture("https://web.push.apple.com/phone");
    assert_eq!(store.save("o","key",&phone,1000).unwrap(),Save::Saved);
    let codex_new=format!("codex:{}","b".repeat(64));
    store.record("o",&look(&[(codex_old.as_str(),CODEX),(codex_new.as_str(),CODEX)],&["workflow",CODEX],&[]),1100).unwrap();
    assert!(!store.claim("o",&phone.endpoint,&codex_old,1101).unwrap());
    assert!(store.claim("o",&phone.endpoint,&codex_new,1101).unwrap());
    assert!(store.claim("o",&sub.endpoint,&codex_new,1101).unwrap());
}
#[test]
fn last_device_leaving_resets_baselines_so_unheard_questions_never_ring(){
    let mut store=Store::new(Connection::open_in_memory().unwrap()).unwrap();
    let sub=fixture("https://fcm.googleapis.com/fcm/send/fixture");
    assert_eq!(store.save("o","key",&sub,100).unwrap(),Save::Saved);
    store.record("o",&look(&[],&["goal"],&[]),120).unwrap();
    store.remove("o",&sub.endpoint).unwrap();
    store.reset("o").unwrap();
    // Asked while nobody listened; then a new first device subscribes.
    assert_eq!(store.save("o","key",&sub,500).unwrap(),Save::Saved);
    store.record("o",&look(&[("goal:unheard","goal")],&["goal"],&[]),520).unwrap();
    assert!(!store.claim("o",&sub.endpoint,"goal:unheard",521).unwrap());
}
#[test]
fn silent_sources_survive_restart_and_leave_on_answer(){
    let dir=tempfile::tempdir().unwrap();
    let path=dir.path().join("subscriptions.sqlite");
    let store=Store::new(Connection::open(&path).unwrap()).unwrap();
    store.record("o",&look(&[],&["goal",CODEX],&[CODEX]),100).unwrap();
    drop(store);
    let store=Store::new(Connection::open(&path).unwrap()).unwrap();
    store.record("o",&look(&[],&["goal",CODEX],&[CODEX]),1000).unwrap();
    assert_eq!(silent(&store.failing("o").unwrap(),1000),vec![(CODEX.to_owned(),100)]);
    store.record("o",&look(&[],&["goal",CODEX],&[]),1100).unwrap();
    assert!(silent(&store.failing("o").unwrap(),1100).is_empty());
}
#[test]
fn read_of_maps_rows_to_their_source(){
    let value=json!({"questions":[{"id":"workflow:r:q","origin":"workflow"},{"id":"goal:x"}],
        "sources":["workflow","goal",CODEX],"failed_sources":[CODEX]});
    let notices=vec![("workflow:r:q".to_owned(),json!({})),("goal:x".to_owned(),json!({}))];
    let read=read_of(&value,&notices);
    assert_eq!(read.rows,vec![("workflow:r:q".to_owned(),"workflow".to_owned())]);
    assert_eq!(read.sources.len(),3);
    assert!(read.failed.contains(CODEX));
}
/// Every source of the list, with fake rows in the shape `human_questions::snapshot`
/// gives them (each with its `origin`): a question already waiting when the device
/// subscribed stays quiet, a new one rings exactly once, a read-only one rings
/// without buttons, and a kept, unconfirmed answer never rings again.
#[test]
fn a_new_question_of_every_source_rings_once(){
    let fields=json!([{"id":"answer","question":"Release now?","options":[{"label":"Ship"},{"label":"Wait"}],"multi":false,"allow_free_text":false}]);
    // (source key as in `sources` and `failed_sources`, card source, id prefix, read_only)
    let table:Vec<(String,&'static str,String,bool)>=vec![
        ("workflow".into(),"workflow","workflow:r:".into(),false),
        ("goal".into(),"goal","goal:".into(),false),
        ("opencode:h:i".into(),"opencode","opencode:h:".into(),false),
        ("human_request:h:i".into(),"human_request","human_request:i:".into(),false),
        ("human_request:h:j".into(),"human_request","human_request:j:".into(),true),
        ("codex:h:i".into(),"codex","codex:".into(),false),
        ("claude:h:i".into(),"claude","claude:".into(),false),
        ("claude-web".into(),"claude","claude-web:session_01:".into(),true),
        ("chatgpt_dot".into(),"chatgpt_dot","dot:".into(),true),
    ];
    let card=|(origin,source,prefix,read_only):&(String,&'static str,String,bool),name:&str|{
        let mut row=json!({"id":format!("{prefix}{name}"),"origin":origin,"source":source,"kind":"user","status":"pending",
            "read_only":read_only,"title":"Release review","question":"Release now?","fields":fields});
        if *read_only && matches!(*source,"claude"|"chatgpt_dot"){row["url"]=json!("https://example.invalid/chat");}
        row
    };
    let sources:Vec<String>=table.iter().map(|t|t.0.clone()).collect();
    let look_at=|rows:&[Value]|{
        let value=json!({"questions":rows,"sources":sources,"failed_sources":[]});
        let notices:Vec<(String,Value)>=rows.iter().filter_map(|row|push_message(row,true)).collect();
        assert_eq!(notices.len(),rows.len(),"every row makes a notice: {value}");
        (read_of(&value,&notices),notices)
    };
    let mut store=Store::new(Connection::open_in_memory().unwrap()).unwrap();
    let sub=fixture("https://fcm.googleapis.com/fcm/send/fixture");
    assert_eq!(store.save("o","key",&sub,100).unwrap(),Save::Saved);
    let old:Vec<Value>=table.iter().map(|t|card(t,"old")).collect();
    let (read,_)=look_at(&old);
    store.record("o",&read,120).unwrap();
    for row in &old{assert!(!store.claim("o",&sub.endpoint,row["id"].as_str().unwrap(),121).unwrap(),"{row}");}
    let mut both=old.clone();
    both.extend(table.iter().map(|t|card(t,"new")));
    let (read,notices)=look_at(&both);
    assert_eq!(read.rows.len(),both.len(),"every row carries its source");
    store.record("o",&read,140).unwrap();
    for (t,row) in table.iter().zip(&both[old.len()..]){
        let id=row["id"].as_str().unwrap();
        assert!(store.claim("o",&sub.endpoint,id,141).unwrap(),"{} rings",t.0);
        store.accepted("o",&sub.endpoint,id).unwrap();
        assert!(!store.claim("o",&sub.endpoint,id,500).unwrap(),"{} rings once",t.0);
        let (_,payload)=notices.iter().find(|(n,_)|n==id).unwrap();
        assert_eq!(payload["notification"].get("actions").is_some(),!t.3,"{}: buttons only when writable",t.0);
    }
    // The owner answers the writable human_request in the inbox: the kept,
    // unconfirmed answer is listed read-only under the same id and never rings.
    let mut kept=both.clone();
    let answered=kept.iter_mut().find(|r|r["id"]=="human_request:i:new").unwrap();
    answered["read_only"]=json!(true);
    answered["delivery"]=json!("unconfirmed");
    answered["question"]=json!("Ответ сохранён, доставка не подтверждена. Вопрос: Release now?");
    answered.as_object_mut().unwrap().remove("fields");
    let (read,notices)=look_at(&kept);
    store.record("o",&read,900).unwrap();
    let (_,payload)=notices.iter().find(|(n,_)|n=="human_request:i:new").unwrap();
    assert!(payload["notification"].get("actions").is_none());
    for row in &kept{assert!(!store.claim("o",&sub.endpoint,row["id"].as_str().unwrap(),2000).unwrap(),"{row}");}
}
fn fake_push()->Push{
    let key=ES256KeyPair::from_bytes(&[1_u8;32]).unwrap();
    let public_key=URL_SAFE_NO_PAD.encode(key.public_key().public_key().to_bytes_uncompressed());
    Push{owner:"owner".into(),key,public_key,subject:"mailto:fixture@example.invalid".into(),
        store:Mutex::new(Store::new(Connection::open_in_memory().unwrap()).unwrap()),http:reqwest::Client::new(),service:None}
}
#[tokio::test]
async fn fake_push_service_decrypts_title_question_and_buttons_for_every_source(){
    let sub=fixture("https://fcm.googleapis.com/fcm/send/fixture");
    let push=fake_push();
    let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address=listener.local_addr().unwrap();
    let app=Router::new().route("/",post(|body:axum::body::Bytes|async move{
        let private=web_push_native::p256::SecretKey::from_slice(&[2_u8;32]).unwrap();
        let bytes=web_push_native::decrypt(body.to_vec(),&private,&[7_u8;16]).unwrap();
        Json(serde_json::from_slice::<Value>(&bytes).unwrap())
    }));
    let server=tokio::spawn(async move{axum::serve(listener,app).await.unwrap()});
    let options=json!([{"label":"Ship","description":"today"},{"label":"Wait"}]);
    // Rows as `GET /api/human-questions` projects them (common shape).
    let rows=[
        json!({"id":"opencode:aa:form","source":"opencode","kind":"user","status":"pending","read_only":false,"title":"Release review",
            "fields":[{"id":"q0","question":"Release now?","description":"v2","options":options,"multi":false,"allow_free_text":false,"required":true,"when":null}]}),
        json!({"id":"goal:bb","source":"goal","kind":"user","status":"pending","read_only":false,"title":"Release review","asked_at":"2026-12-29T07:01:00Z",
            "fields":[{"id":"answer","question":"Release now?","options":options,"multi":false,"allow_free_text":true}]}),
        json!({"id":"workflow:r:q","source":"workflow","kind":"user","status":"pending","read_only":false,"title":"Release review","asked_at":"2026-12-29T07:01:00Z",
            "fields":[{"id":"answer","question":"Release now?","options":options,"multi":false,"allow_free_text":true}]}),
        json!({"id":format!("claude:{}","c".repeat(64)),"source":"claude","kind":"user","status":"pending","read_only":false,"title":"Release review",
            "fields":[{"id":"one","question":"Release now?","options":options,"multi":false,"allow_free_text":false}]}),
        json!({"id":"human_request:i:q","source":"human_request","kind":"secret","status":"pending","read_only":true,"title":"Release review","fields":[]}),
    ];
    for row in rows{
        let (id,payload)=push_message(&row,true).unwrap();
        let mut request=push.build(&sub,&id,&payload).unwrap();
        assert_eq!(request.uri().to_string(),sub.endpoint);
        assert_eq!(request.headers()["content-encoding"],"aes128gcm");
        assert!(request.headers()["authorization"].to_str().unwrap().starts_with("vapid "));
        assert_eq!(request.headers()["ttl"],"86400");
        assert_eq!(request.headers()["urgency"],"high");
        assert_eq!(request.headers()["topic"],topic(&id));
        assert!(!request.body().windows(b"Release now?".len()).any(|x|x==b"Release now?"));
        *request.uri_mut()=format!("http://{address}/").parse().unwrap();
        let response=push.http.execute(reqwest::Request::try_from(request).unwrap()).await.unwrap();
        let decoded:Value=serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        let notice=&decoded["notification"];
        assert_eq!(notice["navigate"],format!("/?page=questions&question={id}"));
        if row["kind"]=="secret"{
            assert_eq!(notice["title"],"Пастух");
            assert_eq!(notice["body"],"Агент ждёт вашего решения.");
            assert!(notice.get("actions").is_none());
            continue;
        }
        assert_eq!(notice["title"],"Release review","{id}");
        assert_eq!(notice["body"],"Release now?","{id}");
        assert_eq!(notice["actions"].as_array().unwrap().len(),2,"{id}");
        assert_eq!(decoded["reply"]["labels"],json!(["Ship","Wait"]));
        assert_eq!(decoded["reply"]["field"],row["fields"][0]["id"]);
    }
    server.abort();
    assert!(push.build(&sub,"https://evil.example/",&json!({})).is_none());
    let ids=pending_ids(&json!({"questions":[{"id":"workflow:r:q","status":"pending","kind":"user","question":"private"},
      {"id":"human_request:i:q","status":"pending","kind":"secret","question":"secret"},
      {"id":"workflow:r:old","status":"resolved","kind":"user"},{"id":"https://evil.example/","status":"pending","kind":"user"}]}));
    assert_eq!(ids,vec!["human_request:i:q","workflow:r:q"]);
}
#[cfg(unix)]
#[test]
fn missing_vapid_key_is_created_once_and_never_replaced(){
    use std::os::unix::fs::MetadataExt;
    let dir=tempfile::tempdir().unwrap();
    let first=load_or_create_key(dir.path()).unwrap().to_bytes();
    let path=dir.path().join("vapid.key");
    let stored=fs::read(&path).unwrap();
    assert_eq!(path.metadata().unwrap().mode()&0o777,0o600);
    assert_eq!(first.len(),32);
    assert_eq!(load_or_create_key(dir.path()).unwrap().to_bytes(),first);
    assert_eq!(fs::read(path).unwrap(),stored);
}
