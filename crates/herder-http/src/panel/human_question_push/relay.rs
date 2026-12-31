//! Pass every new and removed owner web push subscription on to Notice Place,
//! so its own sender reaches the same browsers while herder is down.
//! An outbox in the subscription database keeps one pending request per
//! device: the latest wins, so an old POST never revives a removed device.
//! Delivery retries with growing pauses and never blocks the owner's tap.
//! Endpoints, keys and the token are never logged.
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{path::{Path, PathBuf}, time::Duration};

pub(super) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS question_push_relay(
  endpoint TEXT PRIMARY KEY, method TEXT NOT NULL CHECK(method IN ('POST','DELETE')),
  body TEXT NOT NULL, seq INTEGER NOT NULL, attempts INTEGER NOT NULL DEFAULT 0, next_at INTEGER NOT NULL DEFAULT 0);";
const MAX_PAUSE: i64 = 600;
const BATCH: i64 = 8;

/// Where subscriptions go: `<address>/v1/push/subscriptions` and a token file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Target { pub url: reqwest::Url, pub token_file: PathBuf }

/// Both settings or nothing. Not configured means nothing is sent.
pub(super) fn target(address: Option<&str>, token_file: Option<&Path>) -> Option<Target> {
    let token_file = token_file.filter(|p| p.is_absolute())?.to_path_buf();
    Some(Target { url: subscriptions_url(address?)?, token_file })
}
fn subscriptions_url(address: &str) -> Option<reqwest::Url> {
    let mut base = reqwest::Url::parse(address.trim()).ok()?;
    if !matches!(base.scheme(), "http" | "https") || base.host_str().is_none() || !base.username().is_empty() ||
        base.password().is_some() || base.query().is_some() || base.fragment().is_some() {return None;}
    if !base.path().ends_with('/') {let path = format!("{}/", base.path()); base.set_path(&path);}
    base.join("v1/push/subscriptions").ok()
}
pub(super) fn configured() -> Option<Target> {
    let address = std::env::var("AGENT_HERDER_NOTICE_PLACE_URL").ok();
    let token = std::env::var_os("AGENT_HERDER_NOTICE_PLACE_TOKEN_FILE").map(PathBuf::from);
    target(address.as_deref(), token.as_deref())
}

/// Pause in seconds after the `failures`-th failed attempt: 1, 2, 4 … 600.
pub(super) fn pause(failures: i64) -> i64 {
    if failures <= 0 {return 0;}
    1_i64.checked_shl((failures - 1).min(30) as u32).unwrap_or(MAX_PAUSE).min(MAX_PAUSE)
}
/// Only an accepted answer settles a request; anything else is retried.
pub(super) fn settled(status: Option<u16>) -> bool { status.is_some_and(|s| (200..300).contains(&s)) }
/// A bearer token read from the file: one line, printable, bounded.
pub(super) fn token(text: &str) -> Option<String> {
    let token = text.trim();
    (!token.is_empty() && token.len() <= 4096 && token.chars().all(|c| c.is_ascii_graphic())).then(|| token.to_owned())
}
/// The same shape herder stores, as `PushSubscription.toJSON()` plus a name.
pub(super) fn post_body(name: &str, endpoint: &str, expiration: Option<f64>, p256dh: &str, auth: &str) -> Value {
    json!({"name": name, "endpoint": endpoint, "expirationTime": expiration, "keys": {"p256dh": p256dh, "auth": auth}})
}
pub(super) fn delete_body(endpoint: &str) -> Value { json!({"endpoint": endpoint}) }

/// Replace whatever waits for this device with the newest request.
pub(super) fn enqueue(db: &Connection, endpoint: &str, method: &str, body: &Value) -> rusqlite::Result<()> {
    db.execute("INSERT INTO question_push_relay(endpoint,method,body,seq,attempts,next_at)
      VALUES(?1,?2,?3,(SELECT coalesce(max(seq),0)+1 FROM question_push_relay),0,0)
      ON CONFLICT(endpoint) DO UPDATE SET method=excluded.method,body=excluded.body,seq=excluded.seq,attempts=0,next_at=0",
      params![endpoint, method, body.to_string()])?;
    Ok(())
}
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Job { pub endpoint: String, pub method: String, pub body: String, pub seq: i64, pub attempts: i64 }
pub(super) fn due(db: &Connection, now: i64) -> rusqlite::Result<Vec<Job>> {
    let mut stmt = db.prepare("SELECT endpoint,method,body,seq,attempts FROM question_push_relay WHERE next_at<=?1 ORDER BY seq LIMIT ?2")?;
    let rows = stmt.query_map(params![now, BATCH], |r| Ok(Job{endpoint:r.get(0)?,method:r.get(1)?,body:r.get(2)?,seq:r.get(3)?,attempts:r.get(4)?}))?;
    rows.collect()
}
/// Record the outcome of exactly this version; a newer request stays intact.
pub(super) fn record(db: &Connection, job: &Job, ok: bool, now: i64) -> rusqlite::Result<()> {
    if ok {
        db.execute("DELETE FROM question_push_relay WHERE endpoint=?1 AND seq=?2", params![job.endpoint, job.seq])?;
    } else {
        let failures = job.attempts.saturating_add(1);
        db.execute("UPDATE question_push_relay SET attempts=?3,next_at=?4 WHERE endpoint=?1 AND seq=?2",
            params![job.endpoint, job.seq, failures, now.saturating_add(pause(failures))])?;
    }
    Ok(())
}

pub(super) fn client() -> Option<reqwest::Client> {
    reqwest::Client::builder().redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3)).timeout(Duration::from_secs(10)).build().ok()
}
/// One attempt. Returns whether Notice Place accepted it. Never logs.
pub(super) async fn send(http: &reqwest::Client, target: &Target, job: &Job) -> bool {
    let Some(token) = std::fs::read_to_string(&target.token_file).ok().as_deref().and_then(token) else {return false;};
    let method = if job.method == "DELETE" {reqwest::Method::DELETE} else {reqwest::Method::POST};
    let request = http.request(method, target.url.clone()).bearer_auth(token)
        .header("content-type", "application/json").body(job.body.clone());
    settled(request.send().await.ok().map(|r| r.status().as_u16()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn target_needs_both_settings_and_a_plain_web_address() {
        let file = Some(Path::new("/run/np/token"));
        for (address, token, want) in [
            (Some("https://notify.example"), file, Some("https://notify.example/v1/push/subscriptions")),
            (Some("https://notify.example/"), file, Some("https://notify.example/v1/push/subscriptions")),
            (Some("http://127.0.0.1:8091"), file, Some("http://127.0.0.1:8091/v1/push/subscriptions")),
            (Some("https://example.net/np"), file, Some("https://example.net/np/v1/push/subscriptions")),
            (None, file, None),
            (Some("https://notify.example"), None, None),
            (Some("https://notify.example"), Some(Path::new("token")), None),
            (Some("ftp://notify.example"), file, None),
            (Some("https://u:p@notify.example"), file, None),
            (Some("https://notify.example/?x=1"), file, None),
            (Some("not a url"), file, None),
        ] {
            assert_eq!(target(address, token).map(|t| t.url.to_string()).as_deref(), want, "{address:?} {token:?}");
        }
    }
    #[test]
    fn pauses_grow_and_stop_at_ten_minutes() {
        for (failures, want) in [(0, 0), (1, 1), (2, 2), (3, 4), (10, 512), (11, 600), (40, 600), (i64::MAX, 600)] {
            assert_eq!(pause(failures), want, "{failures}");
        }
    }
    #[test]
    fn only_an_accepted_answer_settles() {
        for (status, want) in [(Some(200), true), (Some(204), true), (Some(301), false), (Some(400), false),
            (Some(403), false), (Some(503), false), (None, false)] {
            assert_eq!(settled(status), want, "{status:?}");
        }
    }
    #[test]
    fn token_file_text_is_one_printable_line() {
        for (text, want) in [("abc\n", Some("abc")), ("  abc  ", Some("abc")), ("", None), ("\n", None),
            ("a b", None), ("a\nb", None)] {
            assert_eq!(token(text).as_deref(), want, "{text:?}");
        }
    }
    #[test]
    fn bodies_keep_the_stored_shape() {
        assert_eq!(post_body("Телефон", "https://e/x", None, "P", "A"),
            json!({"name":"Телефон","endpoint":"https://e/x","expirationTime":null,"keys":{"p256dh":"P","auth":"A"}}));
        assert_eq!(delete_body("https://e/x"), json!({"endpoint":"https://e/x"}));
    }
    #[test]
    fn newest_request_per_device_wins_and_an_in_flight_answer_never_revives_it() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA).unwrap();
        enqueue(&db, "a", "POST", &json!({"n":1})).unwrap();
        enqueue(&db, "b", "POST", &json!({"n":2})).unwrap();
        let first = due(&db, 0).unwrap();
        assert_eq!(first.iter().map(|j| j.endpoint.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        // While the POST for "a" is on the wire, the owner removes the device.
        enqueue(&db, "a", "DELETE", &delete_body("a")).unwrap();
        record(&db, &first[0], true, 10).unwrap();
        record(&db, &first[1], false, 10).unwrap();
        let next = due(&db, 10).unwrap();
        assert_eq!(next.len(), 1);
        assert_eq!((next[0].endpoint.as_str(), next[0].method.as_str()), ("a", "DELETE"));
        assert!(next[0].seq > first[0].seq);
        // "b" waits its pause, then comes back with one failure counted.
        assert!(due(&db, 11).unwrap().iter().any(|j| j.endpoint == "b" && j.attempts == 1));
        record(&db, &next[0], false, 20).unwrap();
        assert!(due(&db, 20).unwrap().iter().all(|j| j.endpoint != "a"));
        assert!(due(&db, 21).unwrap().iter().any(|j| j.endpoint == "a" && j.attempts == 1));
    }
}
