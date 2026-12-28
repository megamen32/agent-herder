//! Keeps the MiniMax Code sign-in alive. Its access token lives twelve hours
//! and only an open MiniMax Code would renew it, so the reset cards would stay
//! unseen. The renewal is the one MiniMax Code does itself: same request, same
//! lock, same two files, so both can use the sign-in.
use super::{listed, send};
use crate::{adapters::quota_providers::credential_file, application::limit_resets::Failure};
use reqwest::Client;
use serde_json::{Value, json};
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

/// A token that ends sooner is renewed already. Longer than the six hours
/// between two readings, so the sign-in never lapses between them.
const AHEAD: i64 = 7 * 60 * 60 * 1000;
/// MiniMax Code takes over a lock of this age, and so does herder.
const ABANDONED: Duration = Duration::from_secs(30);
const CLIENT: &str = "mcode-public";

/// Pure: the record in use, the one with the highest generation.
fn current(auth: &Value) -> Option<(&String, &Value)> {
    auth["records"].as_object()?.iter().max_by_key(|(_, record)| record["generation"].as_i64())
}

/// Pure: the token to renew with, when the sign-in is about to end.
fn renewable(auth: &Value, now: i64) -> Option<&str> {
    let (_, record) = current(auth)?;
    let ends = record["expiresAtMs"].as_i64()?;
    record["refreshToken"].as_str().filter(|token| !token.is_empty() && ends - now < AHEAD)
}

/// Pure: both files after a renewal. MiniMax Code reads a sign-in whose
/// generations differ as broken, so they rise together.
fn renewed(mut auth: Value, mut state: Value, answer: &Value, now: i64) -> Option<(Value, Value)> {
    let token = answer["access_token"].as_str().filter(|token| !token.is_empty())?;
    let ends = now + answer["expires_in"].as_i64()? * 1000;
    let key = current(&auth)?.0.clone();
    let record = &mut auth["records"][&key];
    let generation = record["generation"].as_i64().max(state["generation"].as_i64()).unwrap_or(0) + 1;
    record["accessToken"] = json!(token);
    if let Some(next) = answer["refresh_token"].as_str().filter(|next| !next.is_empty()) {
        record["refreshToken"] = json!(next);
    }
    record["expiresAtMs"] = json!(ends);
    record["generation"] = json!(generation);
    if state.is_object() {
        state["status"] = json!("authenticated");
        state["generation"] = json!(generation);
        state["expiresAtMs"] = json!(ends);
    }
    Some((auth, state))
}

/// Renews the sign-in when it is about to end. A failure matters only when the
/// old token is dead, which the caller sees by itself.
pub async fn renew(http: &Client, base: &str, path: &Path, now: i64) -> Result<(), Failure> {
    let read = |path: &Path| credential_file(path).and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    if read(path).is_none_or(|auth| renewable(&auth, now).is_none()) {
        return Ok(());
    }
    let Some(_lock) = Lock::take(path) else { return Err(Failure::new("login_busy")) };
    // MiniMax Code may have renewed it before the lock was taken.
    let Some(auth) = read(path) else { return Ok(()) };
    let Some(token) = renewable(&auth, now) else { return Ok(()) };
    let request = http.post(format!("{base}/oauth2/token")).header("accept", "application/json").form(&[
        ("grant_type", "refresh_token"),
        ("refresh_token", token),
        ("client_id", CLIENT),
        ("scope", "agent.default"),
        ("audience", "agent-backend"),
    ]);
    let answer = listed(send(request).await)?;
    let state_path = path.with_file_name("auth-state.json");
    let (auth, state) = renewed(auth, read(&state_path).unwrap_or_default(), &answer, now)
        .ok_or_else(|| Failure::new("invalid_answer"))?;
    // The old refresh token may be dead by now: the new one is kept first.
    let kept = write(path, &auth).and_then(|()| if state.is_object() { write(&state_path, &state) } else { Ok(()) });
    kept.map_err(|_| Failure::new("login_not_saved"))
}

fn write(path: &Path, value: &Value) -> io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().ok_or(io::ErrorKind::NotFound)?)?;
    file.write_all(&serde_json::to_vec_pretty(value)?)?;
    file.as_file().sync_all()?;
    file.persist(path).map(|_| ()).map_err(|error| error.error)
}

/// The directory `auth.lock.lock`, as MiniMax Code's lock library makes it.
struct Lock(PathBuf);

impl Lock {
    fn take(auth: &Path) -> Option<Self> {
        let path = auth.with_file_name("auth.lock.lock");
        if std::fs::create_dir(&path).is_ok() {
            return Some(Self(path));
        }
        let touched = std::fs::metadata(&path).and_then(|meta| meta.modified()).ok()?;
        let age = SystemTime::now().duration_since(touched).ok()?;
        (age > ABANDONED && std::fs::remove_dir(&path).is_ok() && std::fs::create_dir(&path).is_ok())
            .then_some(Self(path))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const NOW: i64 = 1_798_482_000_000;

    fn auth(ends: i64) -> Value {
        json!({"version": 1, "records": {"key": {"accessToken": "old", "refreshToken": "r1", "clientId": CLIENT,
            "expiresAtMs": ends, "generation": 407, "loginEpoch": "e"}}})
    }

    #[test]
    fn only_a_sign_in_about_to_end_is_renewed() {
        assert_eq!(renewable(&auth(NOW - 1), NOW), Some("r1"));
        assert_eq!(renewable(&auth(NOW + AHEAD - 1), NOW), Some("r1"));
        assert_eq!(renewable(&auth(NOW + AHEAD), NOW), None);
        assert_eq!(renewable(&json!({"records": {}}), NOW), None);
    }

    #[test]
    fn both_files_get_the_same_generation_and_keep_the_rest() {
        let answer = json!({"access_token": "new", "refresh_token": "r2", "expires_in": 43200});
        let state = json!({"status": "expired", "generation": 409, "region": "en"});
        let (after, state) = renewed(auth(NOW), state, &answer, NOW).unwrap();
        let ends = NOW + 43_200_000;
        assert_eq!(after["records"]["key"], json!({"accessToken": "new", "refreshToken": "r2", "clientId": CLIENT,
            "expiresAtMs": ends, "generation": 410, "loginEpoch": "e"}));
        assert_eq!(state, json!({"status": "authenticated", "generation": 410, "region": "en", "expiresAtMs": ends}));
        let same = json!({"access_token": "new", "expires_in": 1});
        let (after, state) = renewed(auth(NOW), Value::Null, &same, NOW).unwrap();
        assert_eq!((&after["records"]["key"]["refreshToken"], state), (&json!("r1"), Value::Null));
        assert!(renewed(auth(NOW), Value::Null, &json!({"error": "invalid_grant"}), NOW).is_none());
    }

    /// The account server answers once; a second request would hang the test.
    #[tokio::test]
    async fn an_ended_sign_in_is_renewed_once_and_not_while_mcode_holds_the_lock() {
        let listener = crate::test_ports::loopback_listener_async();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            while !String::from_utf8_lossy(&raw).contains("audience=agent-backend") {
                let mut chunk = [0; 4096];
                let read = socket.read(&mut chunk).await.unwrap();
                raw.extend_from_slice(&chunk[..read]);
            }
            let body = r#"{"access_token":"new","refresh_token":"r2","expires_in":43200}"#;
            let head = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close";
            socket.write_all(format!("{head}\r\ncontent-length: {}\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            String::from_utf8(raw).unwrap()
        });
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        write(&path, &auth(NOW - 1)).unwrap();
        write(&path.with_file_name("auth-state.json"), &json!({"generation": 407})).unwrap();
        let http = Client::builder().no_proxy().build().unwrap();
        let held = Lock::take(&path).unwrap();
        assert_eq!(renew(&http, &base, &path, NOW).await, Err(Failure::new("login_busy")));
        drop(held);
        for _ in 0..2 {
            assert_eq!(renew(&http, &base, &path, NOW).await, Ok(()));
        }
        let request = server.await.unwrap();
        assert!(request.starts_with("POST /oauth2/token") && request.contains("refresh_token=r1"), "{request}");
        let saved = |name: &str| serde_json::from_slice::<Value>(&std::fs::read(dir.path().join(name)).unwrap()).unwrap();
        assert_eq!(saved("auth.json")["records"]["key"]["accessToken"], "new");
        assert_eq!(saved("auth-state.json")["generation"], 408);
        assert!(!dir.path().join("auth.lock.lock").exists());
    }
}
