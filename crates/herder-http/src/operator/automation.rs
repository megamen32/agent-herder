//! Mounted inside the owner cabinet, behind its authentication and origin middleware.
mod disarm;
mod fleet;
mod policy;
#[cfg(test)]
mod scoped_tests;
mod stop_current;
mod validation;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{OriginalUri, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use herder::application::scoped_stop::migration_quarantine::digest;
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Clone)]
struct Context {
    server:
        Option<std::sync::Arc<herder::application::scoped_stop::mcp_task_server::ScopedTaskServer>>,
    harness: String,
    dir: PathBuf,
    host: String,
}
fn state_dir(home: &Path) -> PathBuf {
    env::var("AGENT_HERDER_AUTOPILOT_STATE_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| PathBuf::from(s.trim()))
        .unwrap_or_else(|| home.join(".local/state/agent-herder/autopilot-live"))
}
pub(super) fn launch_policy_view(home: &Path) -> Value {
    policy::projection(&state_dir(home).join("automation-launch-policy.json"))
}
pub(super) fn routes(
    home: PathBuf,
    host: String,
    server: std::sync::Arc<herder::application::scoped_stop::mcp_task_server::ScopedTaskServer>,
    harness: String,
) -> Router {
    let dir = state_dir(&home);
    Router::new()
        .route(
            "/api/settings/automation/stop-current",
            axum::routing::post(disarm::handle),
        )
        .route(
            "/api/automation/launch-policy",
            get(policy::handle).put(policy::handle),
        )
        .route(
            "/api/settings/automation/disarm",
            get(disarm::handle).post(disarm::handle),
        )
        .route(
            "/api/automation/disarm",
            get(disarm::handle).post(disarm::handle),
        )
        .with_state(Context {
            dir,
            host,
            server: Some(server),
            harness,
        })
}
fn now() -> String {
    chrono::DateTime::<chrono::Utc>::from(SystemTime::now())
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
fn reply(status: u16, body: Value, etag: Option<&str>) -> Response {
    let mut r = (StatusCode::from_u16(status).unwrap(), Json(body)).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    if let Some(tag) = etag {
        r.headers_mut().insert(header::ETAG, tag.parse().unwrap());
    }
    r
}
fn failure(status: u16, error: &str) -> Response {
    reply(
        status,
        json!({"ok":false,"applied":false,"records":[],"nodes":[],"error":error,"reason":error,"summary":error}),
        None,
    )
}
fn matches_token(headers: &HeaderMap, token: &str) -> bool {
    let Some(auth) = headers.get(header::AUTHORIZATION) else {
        return false;
    };
    let expected = digest(format!("Bearer {token}").as_bytes());
    digest(auth.as_bytes())
        .bytes()
        .zip(expected.bytes())
        .fold(0, |a, (x, y)| a | (x ^ y))
        == 0
}
fn revision(raw: &[u8]) -> String {
    format!("\"{}\"", &digest(raw)[..32])
}
fn expected(h: &HeaderMap) -> Option<&str> {
    h.get(header::IF_MATCH)?
        .to_str()
        .ok()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}
struct Lock(PathBuf);
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.0);
    }
}
async fn lock(path: &Path) -> io::Result<Lock> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path.parent().unwrap())?;
    // proper-lockfile locks the sibling .lock file by creating .lock.lock.
    let p = path.with_extension("json.lock.lock");
    for _ in 0..41 {
        match fs::create_dir(&p) {
            Ok(()) => return Ok(Lock(p)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                tokio::time::sleep(std::time::Duration::from_millis(65)).await
            }
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("owner file busy"))
}
fn save(path: &Path, v: &Value) -> io::Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(v)?;
    bytes.push(b'\n');
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = (|| {
        f.write_all(&bytes)?;
        f.sync_all()?;
        fs::rename(&tmp, path)?;
        fs::File::open(path.parent().unwrap())?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result.map(|_| bytes)
}
