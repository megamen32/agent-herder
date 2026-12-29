//! Optional standard Web Push for the owner question inbox.
//! No public send API, no question text in push payloads, and no credentials
//! created by a request. The only sender polls the exact owner pending list.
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
        host.ends_with(".push.apple.com")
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
fn pending_ids(value:&Value)->Vec<String>{
    let mut ids:Vec<_>=value["questions"].as_array().into_iter().flatten()
        .filter(|row|row["status"]=="pending" && matches!(row["kind"].as_str(),Some("user"|"secret")))
        .filter_map(|row|row["id"].as_str().filter(|id|valid_question(id)).map(str::to_owned)).collect();
    ids.sort();ids.dedup();ids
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
        tx.commit()?;Ok(Save::Saved)
    }
    fn remove(&self,owner:&str,endpoint:&str)->rusqlite::Result<()>{
        self.0.execute("DELETE FROM question_push_subscriptions WHERE owner=?1 AND endpoint=?2",params![owner,endpoint])?;Ok(())
    }
    fn subscriptions(&self,owner:&str,key_id:&str)->rusqlite::Result<Vec<Subscription>>{
        let mut stmt=self.0.prepare("SELECT endpoint,p256dh,auth FROM question_push_subscriptions WHERE owner=?1 AND key_id=?2 ORDER BY endpoint LIMIT ?3")?;
        let rows=stmt.query_map(params![owner,key_id,MAX_DEVICES],|r|Ok(Subscription{
            endpoint:r.get(0)?,keys:Keys{p256dh:r.get(1)?,auth:r.get(2)?},expiration_time:None}))?;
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
    let subject=std::env::var("AGENT_HERDER_WEB_PUSH_SUBJECT").ok()?;
    if subject.len()>256 || !subject.starts_with("mailto:") || subject.chars().any(char::is_control) || subject.len()<=7{return None;}
    Some((dir,subject))
}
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
        let keyfile=dir.join("vapid.key");
        if !private_file(&keyfile)||keyfile.metadata().ok()?.len()>128{return None;}
        let raw=URL_SAFE_NO_PAD.decode(fs::read_to_string(keyfile).ok()?.trim()).ok()?;
        if raw.len()!=32{return None;}
        let key=ES256KeyPair::from_bytes(&raw).ok()?;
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
    fn build(&self,sub:&Subscription,id:&str)->Option<axum::http::Request<Vec<u8>>>{
        if !valid_question(id){return None;}
        let(public,auth)=subscription_keys(sub)?;
        // The maintained library handles RFC8291/8188 encryption and VAPID.
        // Payload is strictly the opaque question locator, never private text.
        WebPushBuilder::new(sub.endpoint.parse().ok()?,public,auth)
            .with_valid_duration(Duration::from_secs(300))
            .with_vapid(&self.key,&self.subject).build(json!({"id":id}).to_string().into_bytes()).ok()
    }
    async fn deliver(&self,sub:&Subscription,id:&str) {
        let Some(request)=self.build(sub,id)else{return;};
        let Ok(request)=reqwest::Request::try_from(request)else{return;};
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
        }
    }
    async fn tick(&self,panel:&Panel){
        let Some(subs)=self.store.lock().ok().and_then(|store|store.subscriptions(&self.owner,&self.public_key).ok())else{return;};
        if subs.is_empty(){return;}
        let Ok(Ok(value))=tokio::time::timeout(Duration::from_secs(10),human_questions::pending(panel)).await else{return;};
        let ids=pending_ids(&value);
        let time=now();
        if value["partial"]!=true {if let Ok(store)=self.store.lock(){let _=store.prune(&self.owner,time,&ids);}}
        let mut sent=0;
        for id in &ids{
            for sub in &subs{
                if sent>=MAX_BATCH{return;}
                let claimed=self.store.lock().ok().and_then(|store|store.claim(&self.owner,&sub.endpoint,id,now()).ok()).unwrap_or(false);
                if claimed{sent+=1;self.deliver(sub,id).await;}
            }
        }
    }
}

type PushState=Option<Arc<Push>>;
fn unavailable()->Error{error(StatusCode::SERVICE_UNAVAILABLE,"web_push_unavailable")}
async fn config(State(push):State<PushState>)->Json<Value>{
    Json(push.map(|p|json!({"available":true,"applicationServerKey":p.public_key})).unwrap_or_else(||json!({"available":false})))
}
async fn subscribe(State(push):State<PushState>,Json(sub):Json<Subscription>)->Result<Json<Value>,Error>{
    let push=push.ok_or_else(unavailable)?;
    if subscription_keys(&sub).is_none(){return Err(error(StatusCode::BAD_REQUEST,"invalid_web_push_subscription"));}
    let mut store=push.store.lock().map_err(|_|unavailable())?;
    match store.save(&push.owner,&push.public_key,&sub).map_err(|_|unavailable())?{
        Save::Saved=>(),
        Save::Limit=>return Err(error(StatusCode::CONFLICT,"web_push_device_limit")),
        Save::ForeignEndpoint=>return Err(error(StatusCode::CONFLICT,"web_push_endpoint_owned_elsewhere")),
    }
    Ok(Json(json!({"ok":true})))
}
async fn unsubscribe(State(push):State<PushState>,Json(value):Json<Remove>)->Result<Json<Value>,Error>{
    let push=push.ok_or_else(unavailable)?;
    if !allowed_endpoint(&value.endpoint){return Err(error(StatusCode::BAD_REQUEST,"invalid_web_push_subscription"));}
    push.store.lock().map_err(|_|unavailable())?.remove(&push.owner,&value.endpoint).map_err(|_|unavailable())?;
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
        .route("/api/human-questions/push/subscriptions",post(subscribe).delete(unsubscribe)).with_state(push);
    match sso{Some(oauth)=>routes.route_layer(middleware::from_fn_with_state(oauth,human_question_owner)),None=>routes}
}

#[cfg(test)]
mod tests{
    use super::*;
    fn fixture(endpoint:&str)->Subscription{
        // Public RFC-format test keys; no real browser subscription or network.
        let private=web_push_native::p256::SecretKey::from_slice(&[2_u8;32]).unwrap();
        use web_push_native::p256::elliptic_curve::sec1::ToSec1Point;
        Subscription{endpoint:endpoint.into(),expiration_time:None,keys:Keys{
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
    #[test]
    fn encrypted_request_contains_no_plain_question_and_no_network(){
        let sub=fixture("https://fcm.googleapis.com/fcm/send/fixture");
        let key=ES256KeyPair::from_bytes(&[1_u8;32]).unwrap();
        let public_key=URL_SAFE_NO_PAD.encode(key.public_key().public_key().to_bytes_uncompressed());
        let push=Push{owner:"owner".into(),key,public_key,subject:"mailto:fixture@example.invalid".into(),
            store:Mutex::new(Store::new(Connection::open_in_memory().unwrap()).unwrap()),http:reqwest::Client::new()};
        let request=push.build(&sub,"workflow:r:q").unwrap();
        assert_eq!(request.uri().to_string(),sub.endpoint);
        assert_eq!(request.headers()["content-encoding"],"aes128gcm");
        assert!(request.headers()["authorization"].to_str().unwrap().starts_with("vapid "));
        assert!(!request.body().windows(b"workflow:r:q".len()).any(|x|x==b"workflow:r:q"));
        assert!(push.build(&sub,"https://evil.example/").is_none());
        let ids=pending_ids(&json!({"questions":[{"id":"workflow:r:q","status":"pending","kind":"user","question":"private"},
          {"id":"human_request:i:q","status":"pending","kind":"secret","question":"secret"},
          {"id":"workflow:r:old","status":"resolved","kind":"user"},{"id":"https://evil.example/","status":"pending","kind":"user"}]}));
        assert_eq!(ids,vec!["human_request:i:q","workflow:r:q"]);
    }
}
