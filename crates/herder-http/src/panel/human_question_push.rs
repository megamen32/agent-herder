//! Optional standard Web Push for the owner question inbox.
//! Only the owner can manage subscriptions or request a trial.
use super::{Error, Panel, error, human_question_owner, human_questions};
use axum::{Json, Router, extract::State, http::StatusCode, middleware, routing::{get,post}};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{Connection, params};
use serde::Deserialize;
use serde_json::{Value,json};
use std::{fs, path::{Path,PathBuf}, sync::{Arc,Mutex}, time::{Duration,SystemTime,UNIX_EPOCH}};
use web_push_native::{WebPushBuilder,p256::PublicKey,jwt_simple::algorithms::{ES256KeyPair,ECDSAP256KeyPairLike,ECDSAP256PublicKeyLike}};

const MAX_DEVICES: i64 = 16;
const MAX_BATCH: usize = 8;
const RETRY_SECONDS: i64 = 60;
const HISTORY_SECONDS: i64 = 30*24*60*60;

#[derive(Clone,Deserialize)]
#[serde(deny_unknown_fields)]
struct Subscription {
    #[serde(default)]
    name:String,
    endpoint:String,
    #[serde(rename="expirationTime")]
    expiration_time:Option<f64>,
    keys:Keys,
}
#[derive(Clone,Deserialize)]
#[serde(deny_unknown_fields)]
struct Keys { p256dh:String, auth:String }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Remove { endpoint:String }

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs().min(i64::MAX as u64) as i64
}

fn allowed_endpoint(endpoint:&str)->bool {
    if endpoint.len()>2048 || endpoint.chars().any(char::is_control) {return false;}
    let Ok(url)=reqwest::Url::parse(endpoint) else{return false;};
    if url.scheme()!="https" || !url.username().is_empty() || url.password().is_some() ||
       url.port().is_some() || url.fragment().is_some() || url.path()=="/" {return false;}
    // Browser vendor push endpoints only. No generic URL forwarder, redirects,
    // loopback/RFC1918 destinations or user-supplied proxy.
    let Some(host)=url.host_str() else{return false;};
    matches!(host,"fcm.googleapis.com"|"updates.push.services.mozilla.com"|"web.push.apple.com") ||
        host.ends_with(".push.apple.com") || host.ends_with(".notify.windows.com")
}

fn subscription_keys(sub:&Subscription)->Option<(PublicKey,[u8;16])> {
    if !allowed_endpoint(&sub.endpoint) || sub.keys.p256dh.len()!=87 || sub.keys.auth.len()!=22 ||
        sub.expiration_time.is_some_and(|v| !v.is_finite() || v<=0.0) {return None;}
    let public=URL_SAFE_NO_PAD.decode(&sub.keys.p256dh).ok()?;
    if public.len()!=65 || public[0]!=4{return None;}
    let public=PublicKey::from_sec1_bytes(&public).ok()?;
    let auth=URL_SAFE_NO_PAD.decode(&sub.keys.auth).ok()?.try_into().ok()?;
    Some((public,auth))
}
fn valid_question(id:&str)->bool {
    !id.is_empty() && id.len()<=256 && id.bytes().all(|b|b.is_ascii_alphanumeric()||b"._:-".contains(&b))
}
#[cfg(test)]
fn pending_ids(value:&Value)->Vec<String>{
    let mut ids:Vec<_>=value["questions"].as_array().into_iter().flatten()
        .filter(|row|row["status"]=="pending" && matches!(row["kind"].as_str(),Some("user"|"secret")))
        .filter_map(|row|row["id"].as_str().filter(|id|valid_question(id)).map(str::to_owned)).collect();
    ids.sort();ids.dedup();ids
}
fn push_message(row:&Value,details:bool)->Option<(String,Value)> {
    let id=row["id"].as_str().filter(|id|valid_question(id))?.to_owned();
    let secret=row["kind"]=="secret";
    let session=row["session"]["title"].as_str().filter(|s|!s.trim().is_empty())
        .or_else(||row["session"]["harness"].as_str()).unwrap_or("Агент");
    let project=row["project"].as_str().filter(|s|!s.trim().is_empty()).unwrap_or("Пастух");
    let question=if secret||!details {"Агент ждёт вашего решения."} else {
        row["question"].as_str().or_else(||row["fields"][0]["question"].as_str()).filter(|s|!s.trim().is_empty()).unwrap_or("Агент ждёт вашего решения.")
    };
    let body=if secret||!details {"Агент ждёт вашего решения.".to_owned()} else {
        format!("{} · {} · {}",project,question.chars().take(180).collect::<String>(),row["created_at"].as_str().unwrap_or("сейчас"))
    };
    let codex=row["source"]=="codex" && row["fields"].as_array().is_some_and(|f|f.len()==1);
    let field=if codex{&row["fields"][0]}else{row};
    let choices:Vec<_>=if details && (codex || row["source"]=="workflow") && row["kind"]=="user" && row["read_only"]!=true {
        field["options"].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|s|!s.trim().is_empty()).collect()
    } else {Vec::new()};
    let answers:Vec<_>=if choices.len()>8 || choices.iter().map(|s|s.len()).sum::<usize>()>600 {Vec::new()}
    else if codex && field["id"].is_string(){
        let session=&row["session"];
        choices.iter().enumerate().map(|(index,text)|(index.to_string(),json!({"id":id,
            "session":{"hostId":session["hostId"],"nativeSessionId":session["nativeSessionId"],"harness":"codex"},
            "answers":{(field["id"].as_str().unwrap()):text}
        }))).collect()
    }else if row["run_id"].is_string()&&row["question_id"].is_string() {
        choices.iter().enumerate().map(|(index,text)|(index.to_string(),json!({
            "run_id":row["run_id"],"question_id":row["question_id"],"text":text
        }))).collect()
    } else {Vec::new()};
    let actions:Vec<_>=if answers.is_empty(){Vec::new()}else{choices.iter().enumerate()
        .map(|(index,title)|json!({"action":index.to_string(),"title":title})).collect()};
    let url=format!("/?page=questions&question={id}");
    let title=match row["session"]["harness"].as_str(){
        Some(h) if h!=session=>format!("{session} · {h}"),_=>session.to_owned()
    };
    Some((id.clone(),json!({"kind":"question","web_push":8030,"id":id,
        "notification":{"title":if secret||!details{"Пастух"}else{title.as_str()},"body":body,"navigate":url,"actions":actions},
        "answers":answers.into_iter().collect::<serde_json::Map<_,_>>()})))
}
fn topic(id:&str)->String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(id.as_bytes());
    URL_SAFE_NO_PAD.encode(&digest[..16])
}

#[derive(Debug,PartialEq,Eq)]
enum Save { Saved, Limit, ForeignEndpoint }
struct Store(Connection);
impl Store {
    fn new(db:Connection)->rusqlite::Result<Self>{
        db.execute_batch("PRAGMA foreign_keys=ON;
          CREATE TABLE IF NOT EXISTS question_push_subscriptions(
            owner TEXT NOT NULL, endpoint TEXT NOT NULL, key_id TEXT NOT NULL,
            p256dh TEXT NOT NULL, auth TEXT NOT NULL, PRIMARY KEY(owner,endpoint), UNIQUE(endpoint));
          CREATE TABLE IF NOT EXISTS question_push_names(endpoint TEXT PRIMARY KEY REFERENCES question_push_subscriptions(endpoint) ON DELETE CASCADE,name TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS question_push_trials(owner TEXT PRIMARY KEY,attempt INTEGER NOT NULL);
          CREATE TABLE IF NOT EXISTS question_push_delivery(
            owner TEXT NOT NULL, endpoint TEXT NOT NULL, question_id TEXT NOT NULL,
            accepted INTEGER NOT NULL DEFAULT 0, last_attempt INTEGER NOT NULL,
            PRIMARY KEY(owner,endpoint,question_id),
            FOREIGN KEY(owner,endpoint) REFERENCES question_push_subscriptions(owner,endpoint) ON DELETE CASCADE);")?;
        Ok(Self(db))
    }
    fn save(&mut self,owner:&str,key_id:&str,sub:&Subscription)->rusqlite::Result<Save>{
        let tx=self.0.transaction()?;
        let foreign:i64=tx.query_row("SELECT COUNT(*) FROM question_push_subscriptions WHERE endpoint=?1 AND owner!=?2",params![sub.endpoint,owner],|r|r.get(0))?;
        if foreign!=0{return Ok(Save::ForeignEndpoint);}
        let count:i64=tx.query_row("SELECT COUNT(*) FROM question_push_subscriptions WHERE owner=?1 AND endpoint!=?2",params![owner,sub.endpoint],|r|r.get(0))?;
        if count>=MAX_DEVICES{return Ok(Save::Limit);}
        // Exact endpoint identity (including its opaque capability) is never
        // assigned to another cabinet principal by an HTTP argument.
        tx.execute("DELETE FROM question_push_subscriptions WHERE owner=?1 AND endpoint=?2 AND (key_id!=?3 OR p256dh!=?4 OR auth!=?5)",
            params![owner,sub.endpoint,key_id,sub.keys.p256dh,sub.keys.auth])?;
        tx.execute("INSERT OR IGNORE INTO question_push_subscriptions(owner,endpoint,key_id,p256dh,auth) VALUES(?1,?2,?3,?4,?5)",
            params![owner,sub.endpoint,key_id,sub.keys.p256dh,sub.keys.auth])?;
        tx.execute("INSERT OR REPLACE INTO question_push_names VALUES(?1,?2)",params![sub.endpoint,sub.name])?;
        tx.commit()?;Ok(Save::Saved)
    }
    fn remove(&self,owner:&str,endpoint:&str)->rusqlite::Result<()>{
        self.0.execute("DELETE FROM question_push_subscriptions WHERE owner=?1 AND endpoint=?2",params![owner,endpoint])?;Ok(())
    }
    fn subscriptions(&self,owner:&str,key_id:&str)->rusqlite::Result<Vec<Subscription>>{
        let mut stmt=self.0.prepare("SELECT endpoint,p256dh,auth,coalesce(nullif(name,''),'Браузер') FROM question_push_subscriptions LEFT JOIN question_push_names USING(endpoint) WHERE owner=?1 AND key_id=?2 ORDER BY endpoint LIMIT ?3")?;
        let rows=stmt.query_map(params![owner,key_id,MAX_DEVICES],|r|Ok(Subscription{
            name:r.get(3)?,endpoint:r.get(0)?,keys:Keys{p256dh:r.get(1)?,auth:r.get(2)?},expiration_time:None}))?;
        rows.collect()
    }
    fn claim(&self,owner:&str,endpoint:&str,id:&str,time:i64)->rusqlite::Result<bool>{
        // Atomic per-device per-question claim. Ambiguous network results may
        // retry after a minute; the service worker tag collapses duplicates.
        let n=self.0.execute("INSERT INTO question_push_delivery(owner,endpoint,question_id,last_attempt) VALUES(?1,?2,?3,?4)
          ON CONFLICT(owner,endpoint,question_id) DO UPDATE SET last_attempt=excluded.last_attempt
          WHERE accepted=0 AND last_attempt<=?5",params![owner,endpoint,id,time,time.saturating_sub(RETRY_SECONDS)])?;
        Ok(n==1)
    }
    fn accepted(&self,owner:&str,endpoint:&str,id:&str)->rusqlite::Result<()>{
        self.0.execute("UPDATE question_push_delivery SET accepted=1 WHERE owner=?1 AND endpoint=?2 AND question_id=?3",
            params![owner,endpoint,id])?;Ok(())
    }
    fn defer(&self,owner:&str,endpoint:&str,id:&str,seconds:i64)->rusqlite::Result<()>{
        // Respect numeric provider Retry-After (bounded to one day). No
        // immediate retry or logging capability URLs.
        let retry=now().saturating_add(seconds.clamp(RETRY_SECONDS,86_400)).saturating_sub(RETRY_SECONDS);
        self.0.execute("UPDATE question_push_delivery SET last_attempt=max(last_attempt,?4) WHERE owner=?1 AND endpoint=?2 AND question_id=?3",
            params![owner,endpoint,id,retry])?;Ok(())
    }
    fn prune(&self,owner:&str,time:i64,active:&[String])->rusqlite::Result<()>{
        // Never forget acceptance for a still-pending question, even when it
        // has been waiting over a month. Prune only from a complete snapshot.
        let mut stmt=self.0.prepare("SELECT endpoint,question_id FROM question_push_delivery WHERE owner=?1 AND last_attempt<?2 LIMIT 100")?;
        let rows:Vec<(String,String)>=stmt.query_map(params![owner,time.saturating_sub(HISTORY_SECONDS)],|r|Ok((r.get(0)?,r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        for (endpoint,id) in rows {if !active.contains(&id){
            self.0.execute("DELETE FROM question_push_delivery WHERE owner=?1 AND endpoint=?2 AND question_id=?3",params![owner,endpoint,id])?;
        }}
        Ok(())
    }
}

// Explicit, protected configuration only. No auto-generated production VAPID
// keys, no remote owner-scope or storage path supplied by a browser.
struct Push {
    owner:String,
    key:ES256KeyPair,
    public_key:String,
    subject:String,
    store:Mutex<Store>,
    http:reqwest::Client,
}
fn configured() -> Option<(PathBuf,String)> {
    let dir=PathBuf::from(std::env::var_os("AGENT_HERDER_WEB_PUSH_DIR")?);
    let subject=std::env::var("AGENT_HERDER_WEB_PUSH_SUBJECT").unwrap_or_else(|_|"mailto:postmaster@bezrabotnyi.com".into());
    if subject.len()>256 || !subject.starts_with("mailto:") || subject.chars().any(char::is_control) || subject.len()<=7{return None;}
    Some((dir,subject))
}
fn details_enabled()->bool {
    !matches!(std::env::var("AGENT_HERDER_WEB_PUSH_DETAILS").as_deref(),Ok("0"|"false"|"off"))
}
#[cfg(unix)]
fn load_or_create_key(dir:&Path)->Option<ES256KeyPair>{
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let path=dir.join("vapid.key");
    if !path.exists(){
        let encoded=URL_SAFE_NO_PAD.encode(ES256KeyPair::generate().to_bytes());
        match fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path){
            Ok(mut file)=>{file.write_all(encoded.as_bytes()).ok()?;file.sync_all().ok()?;}
            Err(error) if error.kind()==std::io::ErrorKind::AlreadyExists=>(),
            Err(_)=>return None,
        }
    }
    if !private_file(&path)||path.metadata().ok()?.len()>128{return None;}
    let raw=URL_SAFE_NO_PAD.decode(fs::read_to_string(path).ok()?.trim()).ok()?;
    if raw.len()!=32{return None;}
    ES256KeyPair::from_bytes(&raw).ok()
}
#[cfg(not(unix))]
fn load_or_create_key(_: &Path)->Option<ES256KeyPair>{None}
#[cfg(unix)]
fn protected(dir:&Path)->bool{
    use std::os::unix::fs::MetadataExt;
    let uid=rustix::process::geteuid().as_raw();
    if !dir.is_absolute() || dir.canonicalize().ok().as_deref()!=Some(dir){return false;}
    for ancestor in dir.ancestors(){
        let Ok(m)=ancestor.symlink_metadata()else{return false;};
        if !m.is_dir() || (m.uid()!=uid && m.uid()!=0) || m.mode()&0o022!=0{return false;}
    }
    dir.metadata().is_ok_and(|m|m.uid()==uid && m.mode()&0o777==0o700)
}
#[cfg(not(unix))]
fn protected(_: &Path)->bool{false}
#[cfg(unix)]
fn private_file(path:&Path)->bool{
    use std::os::unix::fs::MetadataExt;
    let uid=rustix::process::geteuid().as_raw();
    path.symlink_metadata().is_ok_and(|m|m.is_file()&&m.uid()==uid&&m.mode()&0o077==0)
}
#[cfg(not(unix))]
fn private_file(_: &Path)->bool{false}

impl Push {
    fn open(owner:String,dir:PathBuf,subject:String)->Option<Self>{
        if owner.is_empty() || !protected(&dir){return None;}
        let key=load_or_create_key(&dir)?;
        let public_key=URL_SAFE_NO_PAD.encode(key.public_key().public_key().to_bytes_uncompressed());
        let database=dir.join("subscriptions.sqlite");
        if !database.exists(){
            #[cfg(unix)] {
                use std::os::unix::fs::OpenOptionsExt;
                fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&database).ok()?;
            }
            #[cfg(not(unix))] return None;
        }
        if !private_file(&database){return None;}
        let db=Connection::open(database).ok()?;
        let store=Store::new(db).ok()?;
        let http=reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).no_proxy()
            .connect_timeout(Duration::from_secs(3)).timeout(Duration::from_secs(8)).build().ok()?;
        Some(Self{owner,key,public_key,subject,store:Mutex::new(store),http})
    }
    fn build(&self,sub:&Subscription,id:&str,payload:&Value)->Option<axum::http::Request<Vec<u8>>>{
        if !valid_question(id){return None;}
        let(public,auth)=subscription_keys(sub)?;
        // The maintained library handles RFC8291/8188 encryption and VAPID.
        // The payload is encrypted by RFC8291 before leaving this process.
        let mut request=WebPushBuilder::new(sub.endpoint.parse().ok()?,public,auth)
            .with_valid_duration(Duration::from_secs(86_400))
            .with_vapid(&self.key,&self.subject).build(payload.to_string().into_bytes()).ok()?;
        request.headers_mut().insert("urgency",axum::http::HeaderValue::from_static("high"));
        request.headers_mut().insert("topic",topic(id).parse().ok()?);
        Some(request)
    }
    async fn deliver(&self,sub:&Subscription,id:&str,payload:&Value)->bool {
        let Some(request)=self.build(sub,id,payload)else{return false;};
        let Ok(request)=reqwest::Request::try_from(request)else{return false;};
        let response=self.http.execute(request).await;
        // Never log a capability URL or response body. Permanent expiration
        // removes only the exact owner endpoint; transient results stay due.
        if let Ok(response)=response{
            if let Ok(store)=self.store.lock(){
                if response.status().is_success(){let _=store.accepted(&self.owner,&sub.endpoint,id);}
                else if matches!(response.status().as_u16(),404|410){let _=store.remove(&self.owner,&sub.endpoint);}
                else if matches!(response.status().as_u16(),429|503){
                    if let Some(seconds)=response.headers().get("retry-after").and_then(|v|v.to_str().ok()).and_then(|v|v.parse::<i64>().ok()){
                        let _=store.defer(&self.owner,&sub.endpoint,id,seconds);
                    }
                }

            }
            return response.status().is_success();
        }
        false
    }
    async fn tick(&self,panel:&Panel){
        let Some(subs)=self.store.lock().ok().and_then(|store|store.subscriptions(&self.owner,&self.public_key).ok())else{return;};
        if subs.is_empty(){return;}
        let Ok(Ok(value))=tokio::time::timeout(Duration::from_secs(10),human_questions::pending(panel)).await else{return;};
        let rows=value["questions"].as_array().cloned().unwrap_or_default();
        let notices:Vec<_>=rows.iter().filter(|row|row["status"]=="pending")
            .filter_map(|row|push_message(row,details_enabled())).collect();
        let ids:Vec<_>=notices.iter().map(|(id,_)|id.clone()).collect();
        let time=now();
        if value["partial"]!=true {if let Ok(store)=self.store.lock(){let _=store.prune(&self.owner,time,&ids);}}
        let mut sent=0;
        for id in &ids{
            let Some((_,payload))=notices.iter().find(|(candidate,_)|candidate==id) else {continue;};
            for sub in &subs{
                if sent>=MAX_BATCH{return;}
                let claimed=self.store.lock().ok().and_then(|store|store.claim(&self.owner,&sub.endpoint,id,now()).ok()).unwrap_or(false);
                if claimed{sent+=1;self.deliver(sub,id,payload).await;}
            }
        }
    }
}

type PushState=Option<Arc<Push>>;
fn unavailable()->Error{error(StatusCode::SERVICE_UNAVAILABLE,"web_push_unavailable")}
async fn config(State(push):State<PushState>)->Json<Value>{
    Json(push.and_then(|p|{
        let subs=p.store.lock().ok()?.subscriptions(&p.owner,&p.public_key).ok()?;
        let devices:Vec<_>=subs.iter().map(|s|json!({"name":s.name,"id":topic(&s.endpoint)})).collect();
        Some(json!({"available":true,"applicationServerKey":p.public_key,"devices":devices}))
    }).unwrap_or_else(||json!({"available":false})))
}
async fn trial(State(push):State<PushState>,Json(value):Json<Remove>)->Result<Json<Value>,Error>{
    let push=push.ok_or_else(unavailable)?;
    let sub={
        let store=push.store.lock().map_err(|_|unavailable())?;
        let sub=store.subscriptions(&push.owner,&push.public_key).map_err(|_|unavailable())?.into_iter()
            .find(|s|s.endpoint==value.endpoint).ok_or_else(||error(StatusCode::NOT_FOUND,"unknown_device"))?;
        if store.0.execute("INSERT INTO question_push_trials VALUES(?1,?2) ON CONFLICT(owner) DO UPDATE SET attempt=?2 WHERE attempt<=?2-10",params![push.owner,now()]).map_err(|_|unavailable())?==0{
            return Err(error(StatusCode::TOO_MANY_REQUESTS,"trial_rate_limit"));
        }
        sub
    };
    let payload=json!({"web_push":8030,"kind":"trial","notification":{"title":"Пастух","body":"Пробное уведомление","navigate":"/?page=questions"}});
    if !push.deliver(&sub,"trial",&payload).await{return Err(unavailable());}
    Ok(Json(json!({"ok":true})))
}
async fn subscribe(State(push):State<PushState>,Json(sub):Json<Subscription>)->Result<Json<Value>,Error>{
    let push=push.ok_or_else(unavailable)?;
    if sub.name.len()>256 || subscription_keys(&sub).is_none(){return Err(error(StatusCode::BAD_REQUEST,"invalid_web_push_subscription"));}
    let mut store=push.store.lock().map_err(|_|unavailable())?;
    match store.save(&push.owner,&push.public_key,&sub).map_err(|_|unavailable())?{
        Save::Saved=>(),
        Save::Limit=>return Err(error(StatusCode::CONFLICT,"web_push_device_limit")),
        Save::ForeignEndpoint=>return Err(error(StatusCode::CONFLICT,"web_push_endpoint_owned_elsewhere")),
    }
    Ok(Json(json!({"ok":true,"id":topic(&sub.endpoint)})))
}
async fn unsubscribe(State(push):State<PushState>,Json(value):Json<Remove>)->Result<Json<Value>,Error>{
    let push=push.ok_or_else(unavailable)?;
    let store=push.store.lock().map_err(|_|unavailable())?;
    for sub in store.subscriptions(&push.owner,&push.public_key).map_err(|_|unavailable())?{
        if sub.endpoint==value.endpoint || topic(&sub.endpoint)==value.endpoint{store.remove(&push.owner,&sub.endpoint).map_err(|_|unavailable())?;}
    }
    Ok(Json(json!({"ok":true})))
}

/// Attach inside the existing protected cabinet router. OAuth also uses the
/// exact owner SSO gate, never the delegated read-only observer exception.
pub fn routes(panel:Panel,sso:Option<Arc<crate::oauth::OAuthService>>,owner:String)->Router{
    let push=configured().and_then(|(dir,subject)|Push::open(owner,dir,subject)).map(Arc::new);
    if let Some(worker)=push.clone(){
        tokio::spawn(async move{
            let mut tick=tokio::time::interval(Duration::from_secs(20));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop{tick.tick().await;worker.tick(&panel).await;}
        });
    }
    let routes=Router::new().route("/api/human-questions/push",get(config))
        .route("/api/human-questions/push/trial",post(trial))
        .route("/api/human-questions/push/subscriptions",post(subscribe).delete(unsubscribe)).with_state(push);
    match sso{Some(oauth)=>routes.route_layer(middleware::from_fn_with_state(oauth,human_question_owner)),None=>routes}
}

#[cfg(test)]
mod stable_topic_tests {
    use super::topic;
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use sha2::{Digest, Sha256};

    #[test]
    fn topic_is_stable_for_the_same_id_across_restarts() {
        let id = "codex:question-42";
        let expected = URL_SAFE_NO_PAD.encode(&Sha256::digest(id.as_bytes())[..16]);
        assert_eq!(topic(id), expected);
        assert_eq!(topic(id), topic(id));
    }
}

#[cfg(test)]
mod stable_topic_tests {
    use super::topic;
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use sha2::{Digest, Sha256};

    #[test]
    fn topic_is_stable_for_the_same_id_across_restarts() {
        let id = "codex:question-42";
        let expected = URL_SAFE_NO_PAD.encode(&Sha256::digest(id.as_bytes())[..16]);
        assert_eq!(topic(id), expected);
        assert_eq!(topic(id), topic(id));
    }
}


#[cfg(test)]
mod tests{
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
        assert_eq!(store.save("alice","key",&sub).unwrap(),Save::Saved);
        assert_eq!(store.save("bob","key",&sub).unwrap(),Save::ForeignEndpoint);
        assert!(store.subscriptions("bob","key").unwrap().is_empty());
        store.remove("bob",&sub.endpoint).unwrap();
        assert_eq!(store.subscriptions("alice","key").unwrap().len(),1);
        assert!(store.claim("alice",&sub.endpoint,"workflow:r:q",1000).unwrap());
        assert!(!store.claim("alice",&sub.endpoint,"workflow:r:q",1010).unwrap());
        assert!(store.claim("alice",&sub.endpoint,"workflow:r:q",1060).unwrap());
        store.accepted("alice",&sub.endpoint,"workflow:r:q").unwrap();
        assert!(!store.claim("alice",&sub.endpoint,"workflow:r:q",5000).unwrap());
        assert_eq!(store.save("alice","key",&sub).unwrap(),Save::Saved);
        assert!(!store.claim("alice",&sub.endpoint,"workflow:r:q",6000).unwrap());
        store.remove("alice",&sub.endpoint).unwrap();
        assert_eq!(store.save("bob","key",&sub).unwrap(),Save::Saved);
    }
    #[tokio::test]
    async fn fake_push_service_decrypts_only_device_visible_details(){
        let sub=fixture("https://fcm.googleapis.com/fcm/send/fixture");
        let key=ES256KeyPair::from_bytes(&[1_u8;32]).unwrap();
        let public_key=URL_SAFE_NO_PAD.encode(key.public_key().public_key().to_bytes_uncompressed());
        let push=Push{owner:"owner".into(),key,public_key,subject:"mailto:fixture@example.invalid".into(),
            store:Mutex::new(Store::new(Connection::open_in_memory().unwrap()).unwrap()),http:reqwest::Client::new()};
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address=listener.local_addr().unwrap();
        let app=Router::new().route("/",post(|body:axum::body::Bytes|async move{
            let private=web_push_native::p256::SecretKey::from_slice(&[2_u8;32]).unwrap();
            let bytes=web_push_native::decrypt(body.to_vec(),&private,&[7_u8;16]).unwrap();
            Json(serde_json::from_slice::<Value>(&bytes).unwrap())
        }));
        let server=tokio::spawn(async move{axum::serve(listener,app).await.unwrap()});
        for kind in ["user","secret"]{
        let row=json!({"id":"workflow:r:q","kind":kind,"question":"Release now?","session":{"title":"Release","harness":"Codex"},"project":"Shipping","created_at":"07:01"});
        let (id,payload)=push_message(&row,true).unwrap();
        let mut request=push.build(&sub,&id,&payload).unwrap();
        assert_eq!(request.uri().to_string(),sub.endpoint);
        assert_eq!(request.headers()["content-encoding"],"aes128gcm");
        assert!(request.headers()["authorization"].to_str().unwrap().starts_with("vapid "));
        assert_eq!(request.headers()["ttl"],"86400");
        assert_eq!(request.headers()["urgency"],"high");
        assert_eq!(request.headers()["topic"],topic("workflow:r:q"));
        assert!(!request.body().windows(b"workflow:r:q".len()).any(|x|x==b"workflow:r:q"));
        *request.uri_mut()=format!("http://{address}/").parse().unwrap();
        let response=push.http.execute(reqwest::Request::try_from(request).unwrap()).await.unwrap();
        let decoded:Value=serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        let notice=&decoded["notification"];
        assert_eq!(notice["navigate"],"/?page=questions&question=workflow:r:q");
        if kind=="user"{
            assert_eq!(notice["title"],"Release · Codex");
            assert_eq!(notice["body"],"Shipping · Release now? · 07:01");
        }else{
            assert_eq!(notice["title"],"Пастух");
            assert_eq!(notice["body"],"Агент ждёт вашего решения.");
        }
        }
        server.abort();
        assert!(push.build(&sub,"https://evil.example/",&json!({})).is_none());
        let ids=pending_ids(&json!({"questions":[{"id":"workflow:r:q","status":"pending","kind":"user","question":"private"},
          {"id":"human_request:i:q","status":"pending","kind":"secret","question":"secret"},
          {"id":"workflow:r:old","status":"resolved","kind":"user"},{"id":"https://evil.example/","status":"pending","kind":"user"}]}));
        assert_eq!(ids,vec!["human_request:i:q","workflow:r:q"]);
    }
    #[test]
    fn declarative_payload_details_are_owner_visible_but_secrets_stay_neutral(){
        let row=json!({"id":"workflow:run:q","kind":"user","source":"workflow","status":"pending",
            "question":"Choose release","project":"shipping","created_at":"2026-12-29T07:01Z",
            "run_id":"run","question_id":"q","options":["Ship","Wait"],"session":{"title":"Release review"}});
        let (_,message)=push_message(&row,true).unwrap();
        assert_eq!(message["web_push"],8030);
        assert_eq!(message["notification"]["title"],"Release review");
        assert!(message["notification"]["body"].as_str().unwrap().contains("Choose release"));
        assert_eq!(message["notification"]["actions"].as_array().unwrap().len(),2);
        assert_eq!(message["answers"]["0"]["run_id"],"run");
        let mut secret=row.clone();secret["kind"]=json!("secret");
        let (_,message)=push_message(&secret,true).unwrap();
        assert_eq!(message["notification"]["body"],"Агент ждёт вашего решения.");
        assert_eq!(message["notification"]["actions"],json!([]));
        assert_eq!(push_message(&row,false).unwrap().1["notification"]["body"],"Агент ждёт вашего решения.");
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
}
