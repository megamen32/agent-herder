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

mod message;
mod decide;
mod relay;
use message::{push_message,valid_question};
use decide::{Decision,Memory,Read,decide,silent};
/// Safety net above the per-source limit inside the snapshot.
const LOOK_SECONDS: u64 = 30;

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
#[cfg(test)]
fn pending_ids(value:&Value)->Vec<String>{
    let mut ids:Vec<_>=value["questions"].as_array().into_iter().flatten()
        .filter(|row|row["status"]=="pending" && matches!(row["kind"].as_str(),Some("user"|"secret")))
        .filter_map(|row|row["id"].as_str().filter(|id|valid_question(id)).map(str::to_owned)).collect();
    ids.sort();ids.dedup();ids
}
fn topic(id:&str)->String {
    use std::hash::{Hash,Hasher};
    let mut hasher=std::collections::hash_map::DefaultHasher::new();id.hash(&mut hasher);
    URL_SAFE_NO_PAD.encode(hasher.finish().to_be_bytes())
}

#[derive(Debug,PartialEq,Eq)]
enum Save { Saved, Limit, ForeignEndpoint }
/// The bool is on when subscriptions are passed on to Notice Place.
struct Store(Connection,bool);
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
            FOREIGN KEY(owner,endpoint) REFERENCES question_push_subscriptions(owner,endpoint) ON DELETE CASCADE);
          CREATE TABLE IF NOT EXISTS question_push_since(endpoint TEXT PRIMARY KEY REFERENCES question_push_subscriptions(endpoint) ON DELETE CASCADE,since INTEGER NOT NULL);
          CREATE TABLE IF NOT EXISTS question_push_seen(owner TEXT NOT NULL,question_id TEXT NOT NULL,first_seen INTEGER NOT NULL,PRIMARY KEY(owner,question_id));
          CREATE TABLE IF NOT EXISTS question_push_baseline(owner TEXT NOT NULL,source TEXT NOT NULL,taken INTEGER NOT NULL,PRIMARY KEY(owner,source));
          CREATE TABLE IF NOT EXISTS question_push_failing(owner TEXT NOT NULL,source TEXT NOT NULL,since INTEGER NOT NULL,PRIMARY KEY(owner,source));")?;
        db.execute_batch(relay::SCHEMA)?;
        Ok(Self(db,false))
    }
    fn relaying(self,on:bool)->Self{Self(self.0,on)}
    /// Pass on every current device, as at start or when the setting appears.
    fn relay_all(&self,owner:&str,key_id:&str)->rusqlite::Result<()>{
        if !self.1{return Ok(());}
        let tx=self.0.unchecked_transaction()?;
        for sub in self.subscriptions(owner,key_id)?{
            relay::enqueue(&tx,&sub.endpoint,"POST",&relay::post_body(&sub.name,&sub.endpoint,None,&sub.keys.p256dh,&sub.keys.auth))?;
        }
        tx.commit()
    }
    fn save(&mut self,owner:&str,key_id:&str,sub:&Subscription,time:i64)->rusqlite::Result<Save>{
        let relaying=self.1;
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
        // A device only hears questions first seen after it subscribed.
        tx.execute("INSERT OR IGNORE INTO question_push_since VALUES(?1,?2)",params![sub.endpoint,time])?;
        if relaying{
            relay::enqueue(&tx,&sub.endpoint,"POST",&relay::post_body(&sub.name,&sub.endpoint,sub.expiration_time,&sub.keys.p256dh,&sub.keys.auth))?;
        }
        tx.commit()?;Ok(Save::Saved)
    }
    fn remove(&self,owner:&str,endpoint:&str)->rusqlite::Result<()>{
        let tx=self.0.unchecked_transaction()?;
        let removed=tx.execute("DELETE FROM question_push_subscriptions WHERE owner=?1 AND endpoint=?2",params![owner,endpoint])?;
        if removed>0 && self.1{relay::enqueue(&tx,endpoint,"DELETE",&relay::delete_body(endpoint))?;}
        tx.commit()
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
        // Only a question first seen after the device subscribed is due.
        let n=self.0.execute("INSERT INTO question_push_delivery(owner,endpoint,question_id,last_attempt)
          SELECT ?1,?2,?3,?4 FROM question_push_seen s
          JOIN question_push_subscriptions u ON u.owner=s.owner AND u.endpoint=?2
          LEFT JOIN question_push_since t ON t.endpoint=u.endpoint
          WHERE s.owner=?1 AND s.question_id=?3 AND s.first_seen>coalesce(t.since,0)
          ON CONFLICT(owner,endpoint,question_id) DO UPDATE SET last_attempt=excluded.last_attempt
          WHERE accepted=0 AND last_attempt<=?5",params![owner,endpoint,id,time,time.saturating_sub(RETRY_SECONDS)])?;
        Ok(n==1)
    }
    /// Record the first sighting of each pending question. `time` 0 marks a
    /// question already waiting when its source took the baseline: never rings.
    #[cfg(test)]
    fn observe(&self,owner:&str,ids:&[String],time:i64)->rusqlite::Result<()>{
        for id in ids{
            self.0.execute("INSERT OR IGNORE INTO question_push_seen VALUES(?1,?2,?3)",params![owner,id,time])?;
        }
        Ok(())
    }
    fn failing(&self,owner:&str)->rusqlite::Result<std::collections::BTreeMap<String,i64>>{
        let mut stmt=self.0.prepare("SELECT source,since FROM question_push_failing WHERE owner=?1")?;
        let rows=stmt.query_map(params![owner],|r|Ok((r.get(0)?,r.get(1)?)))?;
        rows.collect()
    }
    fn memory(&self,owner:&str)->rusqlite::Result<Memory>{
        let mut stmt=self.0.prepare("SELECT source FROM question_push_baseline WHERE owner=?1")?;
        let baselines=stmt.query_map(params![owner],|r|r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(Memory{baselines,failing:self.failing(owner)?})
    }
    /// Baselines are kept across restarts: taken once per source, never again
    /// while a device stays subscribed.
    fn apply(&self,owner:&str,decision:&Decision,time:i64)->rusqlite::Result<()>{
        let tx=self.0.unchecked_transaction()?;
        for source in &decision.baselines{
            tx.execute("INSERT OR IGNORE INTO question_push_baseline VALUES(?1,?2,?3)",params![owner,source,time])?;
        }
        for (id,first_seen) in &decision.sightings{
            tx.execute("INSERT OR IGNORE INTO question_push_seen VALUES(?1,?2,?3)",params![owner,id,first_seen])?;
        }
        tx.execute("DELETE FROM question_push_failing WHERE owner=?1",params![owner])?;
        for (source,since) in &decision.failing{
            tx.execute("INSERT INTO question_push_failing VALUES(?1,?2,?3)",params![owner,source,since])?;
        }
        tx.commit()
    }
    /// The last device left: the next first device takes fresh baselines, so
    /// questions asked while nobody listened never ring on it.
    fn reset(&self,owner:&str)->rusqlite::Result<()>{
        self.0.execute("DELETE FROM question_push_baseline WHERE owner=?1",params![owner])?;
        self.0.execute("DELETE FROM question_push_failing WHERE owner=?1",params![owner])?;Ok(())
    }
    /// One look: decide from the read and the stored memory, then store it.
    fn record(&self,owner:&str,read:&Read,time:i64)->rusqlite::Result<()>{
        let decision=decide(read,&self.memory(owner)?,time);
        self.apply(owner,&decision,time)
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
        let mut stmt=self.0.prepare("SELECT question_id FROM question_push_seen WHERE owner=?1 AND first_seen<?2 LIMIT 100")?;
        let seen:Vec<String>=stmt.query_map(params![owner,time.saturating_sub(HISTORY_SECONDS)],|r|r.get(0))?.collect::<rusqlite::Result<_>>()?;
        for id in seen {if !active.contains(&id){
            self.0.execute("DELETE FROM question_push_seen WHERE owner=?1 AND question_id=?2",params![owner,id])?;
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
/// The sources of one look: every row's origin, all sources asked, the failed.
fn read_of(value:&Value,notices:&[(String,Value)])->Read{
    let names=|key:&str|->std::collections::BTreeSet<String>{value[key].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()};
    let rows=value["questions"].as_array().into_iter().flatten()
        .filter_map(|row|Some((row["id"].as_str()?.to_owned(),row["origin"].as_str()?.to_owned())))
        .filter(|(id,_)|notices.iter().any(|(n,_)|n==id)).collect();
    Read{rows,sources:names("sources"),failed:names("failed_sources")}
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
    fn open(owner:String,dir:PathBuf,subject:String,relaying:bool)->Option<Self>{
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
        let store=Store::new(db).ok()?.relaying(relaying);
        // Nothing is lost if this fails: the next start passes them on again.
        let _=store.relay_all(&owner,&public_key);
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
    /// Pass due subscription changes on to Notice Place, one at a time.
    async fn relay(&self,http:&reqwest::Client,target:&relay::Target){
        let Some(jobs)=self.store.lock().ok().and_then(|store|relay::due(&store.0,now()).ok())else{return;};
        for job in jobs{
            let ok=relay::send(http,target,&job).await;
            if let Ok(store)=self.store.lock(){let _=relay::record(&store.0,&job,ok,now());}
        }
    }
    async fn tick(&self,panel:&Panel){
        let Some(subs)=self.store.lock().ok().and_then(|store|store.subscriptions(&self.owner,&self.public_key).ok())else{return;};
        if subs.is_empty(){if let Ok(store)=self.store.lock(){let _=store.reset(&self.owner);}return;}
        // Each source has its own limit inside the snapshot; a slow one is
        // reported failed and the others' rows still arrive.
        let Ok(Ok(value))=tokio::time::timeout(Duration::from_secs(LOOK_SECONDS),human_questions::pending(panel)).await else{return;};
        let rows=value["questions"].as_array().cloned().unwrap_or_default();
        let notices:Vec<_>=rows.iter().filter(|row|row["status"]=="pending")
            .filter_map(|row|push_message(row,details_enabled())).collect();
        let ids:Vec<_>=notices.iter().map(|(id,_)|id.clone()).collect();
        let time=now();
        let read=read_of(&value,&notices);
        if let Ok(store)=self.store.lock(){
            let _=store.record(&self.owner,&read,time);
            // Forget only from a complete look: a failing source's questions
            // are absent, not gone.
            if read.failed.is_empty(){let _=store.prune(&self.owner,time,&ids);}
        }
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
        let failing=p.store.lock().ok()?.failing(&p.owner).ok()?;
        let failed:Vec<_>=silent(&failing,now()).into_iter().map(|(source,since)|json!({"source":source,"since":since})).collect();
        Some(json!({"available":true,"applicationServerKey":p.public_key,"devices":devices,"failed_sources":failed}))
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
    match store.save(&push.owner,&push.public_key,&sub,now()).map_err(|_|unavailable())?{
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
    let notice_place=relay::configured();
    let push=configured().and_then(|(dir,subject)|Push::open(owner,dir,subject,notice_place.is_some())).map(Arc::new);
    if let Some(worker)=push.clone(){
        tokio::spawn(async move{
            let mut tick=tokio::time::interval(Duration::from_secs(20));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop{tick.tick().await;worker.tick(&panel).await;}
        });
    }
    if let (Some(worker),Some(target),Some(http))=(push.clone(),notice_place,relay::client()){
        tokio::spawn(async move{
            let mut tick=tokio::time::interval(Duration::from_secs(1));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop{tick.tick().await;worker.relay(&http,&target).await;}
        });
    }
    let routes=Router::new().route("/api/human-questions/push",get(config))
        .route("/api/human-questions/push/trial",post(trial))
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
            store:Mutex::new(Store::new(Connection::open_in_memory().unwrap()).unwrap()),http:reqwest::Client::new()}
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
}
