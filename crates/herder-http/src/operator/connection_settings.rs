//! Mounted inside the owner cabinet and its same-origin mutation guard.
mod probe;
use super::document::Document;
use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::StatusCode,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{path::PathBuf, time::SystemTime};

pub(super) const RECORD: &str = ".local/state/agent-herder/settings/connections.json";
const TOKEN: &str = "NOTIFY_CENTER_TOKEN";
type Context = (PathBuf, String);
type Failure = (StatusCode, Json<Value>);
type Result<T> = std::result::Result<T, Failure>;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Connection {
    center_url: String,
    purpose: String,
    permissions: Vec<String>,
    state: String,
    connected_at: String,
    revoked_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    token_fingerprint: Option<String>,
}

fn now() -> String {
    chrono::DateTime::<chrono::Utc>::from(SystemTime::now())
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
fn error(status: StatusCode, message: &str) -> Failure {
    (status, Json(json!({"ok":false,"error":message})))
}
fn storage() -> Failure {
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Хранилище подключения недоступно",
    )
}
async fn with_store<T: Send + 'static>(
    ctx: Context,
    f: impl FnOnce(&mut Document) -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(move || f(&mut Document::open(ctx.0, ctx.1)?))
        .await
        .map_err(|_| storage())?
}
fn read(d: &Document) -> Result<Option<Connection>> {
    serde_json::from_value(d.json(RECORD, Value::Null)?).map_err(|_| storage())
}
async fn get_connection(State(ctx): State<Context>) -> Result<Json<Value>> {
    with_store(ctx, |d| Ok(Json(json!({"ok":true,"connection":read(d)?})))).await
}
fn field<'a>(body: &'a Value, key: &str) -> &'a str {
    body[key].as_str().unwrap_or("").trim()
}
async fn connect(State(ctx): State<Context>, body: Bytes) -> Result<Json<Value>> {
    let body: Value = serde_json::from_slice(&body)
        .map_err(|_| error(StatusCode::BAD_REQUEST, "Некорректное тело запроса"))?;
    let center = field(&body, "centerUrl").trim_end_matches('/');
    let url = reqwest::Url::parse(center).ok().filter(|u| {
        matches!(u.scheme(), "http" | "https")
            && u.has_host()
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none()
    });
    if url.is_none() || center.contains(char::is_whitespace) {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "адрес центра должен быть http(s)-адресом",
        ));
    }
    let purpose = field(&body, "purpose");
    if purpose.is_empty() {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "подключению нужна цель: центр её проверяет",
        ));
    }
    let token = field(&body, "token").to_owned();
    let record = Connection {
        center_url: center.into(),
        purpose: purpose.into(),
        permissions: body["permissions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
        state: "connected".into(),
        connected_at: now(),
        revoked_at: None,
        token_fingerprint: (!token.is_empty()).then(|| {
            let hash =
                herder::application::scoped_stop::migration_quarantine::digest(token.as_bytes());
            format!("sha256:{}", &hash[..16])
        }),
    };
    with_store(ctx, move |d| {
        d.save(RECORD, &json!(record));
        if token.is_empty() {
            d.commit()?
        } else {
            d.update(json!({"environment":{(TOKEN):token}}))?;
        }
        Ok(Json(json!({"ok":true,"connection":record})))
    })
    .await
}
async fn revoke(State(ctx): State<Context>) -> Result<Json<Value>> {
    with_store(ctx, |d| {
        let mut record = read(d)?
            .ok_or_else(|| error(StatusCode::CONFLICT, "there is no connection to revoke"))?;
        record.state = "revoked".into();
        record.revoked_at = Some(now());
        d.save(RECORD, &json!(record));
        d.commit()?;
        Ok(Json(json!({"ok":true,"connection":record})))
    })
    .await
}
async fn check(State(ctx): State<Context>) -> Result<Json<Value>> {
    let (record, token, project) = with_store(ctx, |d| {
        let record =
            read(d)?.ok_or_else(|| error(StatusCode::CONFLICT, "подключение не настроено"))?;
        if record.state != "connected" {
            return Err(error(
                StatusCode::CONFLICT,
                "подключение отозвано владельцем",
            ));
        }
        let env = d.env();
        let token = d
            .effective(TOKEN, &env, &d.vault()?)
            .and_then(|v| v.as_str().map(str::to_owned));
        let project = env
            .get("NOTIFY_CENTER_PROJECT")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| std::env::var("NOTIFY_CENTER_PROJECT").ok())
            .unwrap_or_default();
        Ok((record, token, project))
    })
    .await?;
    let check = probe::check(&record, token.as_deref(), project.trim()).await?;
    Ok(Json(json!({"ok":true,"connection":record,"check":check})))
}
async fn edge() -> (StatusCode, [(&'static str, &'static str); 2], Json<Value>) {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [
            ("cache-control", "no-store, private"),
            ("pragma", "no-cache"),
        ],
        Json(json!({"available":false,"error":"mcp_oauth_managed_at_edge"})),
    )
}
#[derive(Clone)]
pub(crate) struct McpAddresses {
    pub(crate) public: Option<crate::public_ingress::Connection>,
    pub(crate) mesh_service_bound: bool,
}

pub(super) fn routes(home: PathBuf, host: String, mcp: McpAddresses) -> Router {
    Router::new()
        .route(
            "/api/settings/connections",
            get(get_connection).post(connect),
        )
        .route("/api/settings/connections/check", post(check))
        .route("/api/settings/connections/revoke", post(revoke))
        .route(
            "/api/mcp-connection",
            get(move || {
                let mcp = mcp.clone();
                async move {
                    let mesh_url = if mcp.mesh_service_bound {
                        local_mesh_address().await
                    } else {
                        None
                    };
                    let publication = mcp
                        .public
                        .as_ref()
                        .and_then(|p| p.publication.as_ref())
                        .map(|view| *view.borrow());
                    let Some(body) =
                        mcp_connection_body(mcp.public.as_ref(), mesh_url.as_deref(), publication)
                    else {
                        return edge().await;
                    };
                    (
                        StatusCode::OK,
                        [("cache-control", "no-store, private"), ("pragma", "no-cache")],
                        Json(body),
                    )
                }
            })
            .post(edge),
        )
        .with_state((home, host))
}

async fn local_mesh_address() -> Option<String> {
    #[cfg(unix)]
    {
        let client = herder::application::fleet::meshd::MeshdClient::from_env()?;
        // A slow local daemon must not hold up the configured public URL.
        tokio::time::timeout(std::time::Duration::from_secs(1), client.local_herder_address())
            .await
            .ok()
            .flatten()
    }
    #[cfg(not(unix))]
    {
        None
    }
}

fn mcp_connection_body(
    public: Option<&crate::public_ingress::Connection>,
    mesh_url: Option<&str>,
    publication: Option<crate::public_ingress::PublicationStatus>,
) -> Option<Value> {
    match (public, mesh_url) {
        (Some(public), mesh_url) => {
            let mut body = json!({"mode":"public_oauth","url":public.url,"provider":public.provider});
            if let Some(publication) = publication {
                body["publication"] = json!(publication);
            }
            if let Some(mesh_url) = mesh_url {
                body["meshUrl"] = json!(mesh_url);
            }
            Some(body)
        }
        (None, Some(mesh_url)) => Some(json!({"mode":"mesh","meshUrl":mesh_url})),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn addresses_do_not_imply_a_public_url_for_a_mesh_only_herder() {
        use super::{json, mcp_connection_body};
        use crate::public_ingress::{Connection, Provider, PublicationStatus};

        let public = Connection {
            provider: Provider::Frp,
            url: "https://herder.example/mcp".into(),
            publication: None,
        };
        let mesh = format!("mesh://{}/herder", "a".repeat(64));
        assert_eq!(mcp_connection_body(None, None, None), None);
        assert_eq!(
            mcp_connection_body(None, Some(&mesh), None),
            Some(json!({"mode":"mesh","meshUrl":mesh}))
        );
        assert_eq!(
            mcp_connection_body(Some(&public), None, None),
            Some(json!({"mode":"public_oauth","url":public.url,"provider":"frp"}))
        );
        assert_eq!(
            mcp_connection_body(Some(&public), Some(&mesh), Some(PublicationStatus::Retrying)),
            Some(json!({
                "mode":"public_oauth","url":public.url,"provider":"frp","meshUrl":mesh,"publication":"retrying"
            }))
        );
    }

    /// Pins the `/api/mcp-connection` answer that the web UI's settings
    /// section reads (`tests/mcp-connection-section.test.ts`).
    #[tokio::test]
    async fn edge_fixture_matches_the_route() {
        let (status, _, axum::Json(body)) = super::edge().await;
        let text = serde_json::to_string_pretty(
            &serde_json::json!({"status": status.as_u16(), "body": body}),
        )
        .unwrap()
            + "\n";
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/herder-http-mcp-connection/edge.json");
        if std::env::var_os("HERDER_WRITE_FIXTURES").is_some() {
            std::fs::write(&path, &text).unwrap();
        }
        let committed =
            std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert_eq!(committed, text, "rerun with HERDER_WRITE_FIXTURES=1");
    }
}
