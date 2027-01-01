//! Optional owner diagnostics; provider failure carries no admission authority.
mod activity;
mod health;
mod logs;
mod quota_guard;
mod quota_store;
mod state_separation;
use axum::{
    Json, Router,
    extract::{MatchedPath, Path, State},
    http::{StatusCode, header},
    routing::{get, post},
};
use herder::application::model_quotas;
use herder_http::primary::Primary;
use serde_json::{Value, json};
use std::{env, path::PathBuf};

async fn unavailable(route: MatchedPath) -> (StatusCode, Json<Value>) {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(
            json!({"available":false,"ok":false,"error":"owner_capability_unavailable","route":route.as_str()}),
        ),
    )
}
fn failed(code: &str) -> (StatusCode, Json<Value>) {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"available":false,"error":code})),
    )
}
fn configured_path(home: &std::path::Path, key: &str, default: &str) -> PathBuf {
    env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(default))
}
async fn quota(
    State(home): State<PathBuf>,
    Path(view): Path<String>,
    axum::extract::Query(query): axum::extract::Query<quota_store::Filter>,
) -> (StatusCode, Json<Value>) {
    let enabled = env::var("ENABLE_QUOTA_LENS").is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    });
    if !enabled {
        return (
            StatusCode::OK,
            Json(json!({"enabled":false,"hint":"set ENABLE_QUOTA_LENS=1 to opt in"})),
        );
    }
    if view == "status" {
        return (
            StatusCode::OK,
            Json(
                json!({"enabled":true,"omniroute_db":configured_path(&home,"QUOTA_LENS_DB",".omniroute/storage.sqlite").is_file(),"codex_auth":configured_path(&home,"QUOTA_LENS_CODEX_AUTH",".codex/auth.json").is_file(),"fast_agent_home":configured_path(&home,"QUOTA_LENS_FAST_AGENT_HOME",".fast-agent/sessions").is_dir()}),
            ),
        );
    }
    if view != "codex" {
        return match tokio::task::spawn_blocking(move || quota_store::read(&home, &view, &query))
            .await
        {
            Ok(Ok(data)) => (StatusCode::OK, Json(data)),
            Ok(Err("unknown_view")) => {
                (StatusCode::NOT_FOUND, Json(json!({"error":"unknown_view"})))
            }
            _ => (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"enabled":true,"available":false,"error":"quota_source_unavailable"})),
            ),
        };
    }
    let reading = codex_reading(&home).await;
    if reading["state"] != "reported" {
        return (
            StatusCode::OK,
            Json(json!({"available":false,"error":"quota_unavailable","advisory":true})),
        );
    }
    let mut result = json!({"available":true,"advisory":true,"allowed":reading["allowed"],"limit_reached":reading["limit_reached"]});
    for name in ["primary", "secondary"] {
        let key = format!("{name}_window");
        let window = reading["windows"]
            .as_array()
            .and_then(|rows| rows.iter().find(|r| r["window"] == key.as_str()));
        result[&key] = Value::Null;
        if let Some(w) = window {
            let mut selected = json!({});
            for (field, suffix) in [
                ("used_percent", "used"),
                ("reset_at", "reset_at"),
                ("reset_after_seconds", "reset_s"),
                ("limit_window_seconds", "window_seconds"),
            ] {
                if w[field].is_number() {
                    selected[field] = w[field].clone();
                    result[format!("{name}_{suffix}")] = w[field].clone();
                }
            }
            result[key] = selected;
        }
    }
    (StatusCode::OK, Json(result))
}
/// The Codex quota reading that the lens and the quota guard share.
pub(super) async fn codex_reading(home: &std::path::Path) -> Value {
    let auth = home.join(".codex");
    let profile = env::var_os("QUOTA_LENS_CODEX_AUTH")
        .filter(|v| !v.is_empty())
        .is_none()
        .then_some(auth.as_path());
    model_quotas::read_provider("codex", profile).await
}
const DEFAULT_LEASE_HOST: &str = "roomhacker-server-100";
fn system_hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default().trim().to_owned()
}
fn lease_host_from(configured: Option<&str>, _local_hostname: &str) -> String {
    configured
        .filter(|value| !value.trim().is_empty())
        .map(str::trim)
        .unwrap_or(DEFAULT_LEASE_HOST)
        .to_owned()
}
fn lease_host() -> String {
    lease_host_from(env::var("AGENT_HERDER_LEASE_HOST").ok().as_deref(), &system_hostname())
}
fn ssh_lease_argv(host: &str) -> Option<Vec<String>> {
    let target = env::var("AGENT_HERDER_LEASE_SSH_TARGET").ok().filter(|s| !s.trim().is_empty())?;
    Some(vec![
        "/usr/bin/ssh".into(),
        "-oBatchMode=yes".into(),
        "-oConnectTimeout=3".into(),
        target,
        format!(r#"test "$(hostname)" = {host} && exec /usr/local/bin/s21-lease status"#),
    ])
}
async fn lease() -> Json<Value> {
    let at: chrono::DateTime<chrono::Utc> = std::time::SystemTime::now().into();
    let host = lease_host();
    let mut result = json!({"resource":"s21","resourceHost":host.clone(),"status":"unavailable","actor":null,"expiresAt":null,"remainingSeconds":null,"observedAt":at.to_rfc3339(),"message":"Не удалось проверить аренду телефона на сервере управления."});
    if let Some(v) = lease_status(&host).await {
        if v["status"] == "free" {
            result["status"] = json!("free");
            result["message"] = Value::Null;
        } else if let Some(actor) = lease_actor(&v) {
            result["status"] = json!("held");
            result["actor"] = actor;
            result["expiresAt"] = v["expires_at"].clone();
            result["remainingSeconds"] = v["remaining_seconds"].clone();
            result["message"] = Value::Null;
        }
    }
    Json(result)
}
/// S21 lives on one host, read locally there, else over meshd, with SSH as fallback.
async fn lease_status(host: &str) -> Option<Value> {
    if is_lease_host(host, &system_hostname()) {
        return tokio::task::spawn_blocking(local_lease_status).await.ok()?;
    }
    let client = herder::application::fleet::meshd::MeshdClient::from_env();
    herder::application::fleet::meshd::route(
        client.as_ref(),
        host,
        LEASE_TOOL,
        &json!({}),
        Some("SSH"),
        || async {
            let Some(argv) = ssh_lease_argv(host) else {
                return Err("lease_unavailable");
            };
            tokio::task::spawn_blocking(move || run_lease(&argv))
                .await
                .ok()
                .flatten()
                .ok_or("lease_unavailable")
        },
    )
    .await
    .ok()
}
/// Tool name the herder meshd service answers on the lease host.
pub(crate) const LEASE_TOOL: &str = "s21_lease_status";
fn is_lease_host(host: &str, hostname: &str) -> bool {
    !host.trim().is_empty() && host.trim() == hostname.trim()
}
/// Runs `s21-lease status` on this host; None where it is not installed.
pub(crate) fn local_lease_status() -> Option<Value> {
    let argv = vec!["/usr/local/bin/s21-lease".to_owned(), "status".to_owned()];
    run_lease(&argv)
}
fn run_lease(argv: &[String]) -> Option<Value> {
    use std::{
        io::Read,
        process::{Command, Stdio},
    };
    let mut cmd = Command::new("/usr/bin/timeout");
    cmd.args(["-k", "1", "5"]).args(argv);
    let mut child = cmd
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let mut bytes = Vec::new();
    let read = child.stdout.take()?.take(16385).read_to_end(&mut bytes);
    if !child.wait().ok()?.success() || read.is_err() || bytes.len() > 16384 {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}
#[cfg(test)]
mod lease_host_tests {
    #[test]
    fn only_the_lease_host_reads_the_lease_locally() {
        assert!(super::is_lease_host("lease-host\n", "lease-host"));
        assert!(!super::is_lease_host("lease-host", "other-host"));
        assert!(!super::is_lease_host("", "lease-host"));
    }

    #[test]
    fn missing_lease_host_keeps_the_central_default() {
        assert_eq!(super::lease_host_from(None, "server-44"), "roomhacker-server-100");
        assert_eq!(super::lease_host_from(Some(""), "server-44"), "roomhacker-server-100");
        assert_eq!(super::lease_host_from(Some("lease-host"), "server-44"), "lease-host");
    }
}
fn lease_actor(v: &Value) -> Option<Value> {
    if v["status"] != "held" || v["remaining_seconds"].as_u64()? > 14400 {
        return None;
    }
    chrono::DateTime::parse_from_rfc3339(v["expires_at"].as_str()?).ok()?;
    let text = |v: &Value, n: usize| {
        v.as_str()
            .filter(|s| !s.trim().is_empty() && s.len() <= n)
            .map(str::to_owned)
    };
    let a = &v["actor"];
    let kind = if a.is_null() {
        "legacy"
    } else {
        a["type"].as_str()?
    };
    let mut actor = json!({"type":kind,"task":text(&v["owner"],100)?,"purpose":text(&v["purpose"],200)?,"sessionUrl":null,"sessionId":null,"harness":null,"systemUnit":null,"invocationId":null});
    match kind {
        "legacy" => (),
        "agent" => {
            let h = a["harness"].as_str()?;
            let id = text(&a["session_id"], 160)?;
            if !matches!(
                h,
                "codex"
                    | "claude"
                    | "opencode"
                    | "hermes"
                    | "zcode"
                    | "fast-agent"
                    | "qoder"
                    | "chatgpt"
                    | "zai"
            ) || !id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_.:-".contains(&c))
            {
                return None;
            }
            actor["sessionUrl"] = json!(format!(
                "https://agent.bezrabotnyi.com/#/session/{h}%3A{}",
                id.replace(':', "%3A")
            ));
            actor["harness"] = json!(h);
            actor["sessionId"] = json!(id);
        }
        "system" => {
            let unit = text(&a["system_unit"], 200)?;
            let id = text(&a["invocation_id"], 32)?;
            if !unit.ends_with(".service")
                || !unit
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_.:@-".contains(&c))
                || id.len() != 32
                || !id
                    .bytes()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            {
                return None;
            }
            actor["systemUnit"] = json!(unit);
            actor["invocationId"] = json!(id);
        }
        _ => return None,
    }
    Some(actor)
}
async fn claude_reconcile(State(home): State<PathBuf>) -> Json<Value> {
    let report = tokio::task::spawn_blocking(move || {
        herder::adapters::unfinished::claude_diagnostics(&home)
    })
    .await
    .unwrap_or_else(|_| json!({"status":"unavailable"}));
    Json(report)
}

pub fn routes(home: PathBuf, _host: String, _server: Primary) -> Router {
    let activity = activity::router(home.clone());
    Router::new()
        .route("/api/quota-lens/{view}", get(quota))
        .route("/api/resources/s21-lease", get(lease))
        .route(
            "/api/codex-quota-guard",
            get(quota_guard::read).put(quota_guard::write),
        )
        .route(
            "/api/quota-recovery/operator-cohort/enroll",
            post(unavailable),
        )
        .route("/api/health/remediation", post(health::remediate))
        .route("/api/state-separation", get(state_separation::read))
        .route("/api/logs", get(logs::logs))
        .route("/api/diagnostics/claude-reconcile", get(claude_reconcile))
        .with_state(home)
        .merge(activity)
        .layer(axum::middleware::map_response(
            |mut r: axum::response::Response| async move {
                r.headers_mut().insert(
                    header::CACHE_CONTROL,
                    header::HeaderValue::from_static("private, no-store"),
                );
                r
            },
        ))
}
