//! Owner-only filesystem overview. GrepMesh owns inventory; this route has no write commands.
use super::{Error, Panel, error, human_question_owner};
use axum::{
    Json, Router,
    extract::{Query, State},
    http::{StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

mod copies;
mod decisions;
mod review;
mod snapshot;
#[cfg(test)]
mod tests;

use snapshot::{Problem, decode, local_path, project};

const SOURCE_URL: &str = "http://127.0.0.1:9419/mcp";
const PATH: &str = "/api/disks";
const SERVER: &str = "server-100";
const MAC: &str = "mac-mini";

fn upstream_host(host: &str) -> &str {
    // The panel id is already used in durable review rows. Only the GrepMesh
    // boundary uses the machine's registered federation id.
    if host == MAC { "mac-intel-node" } else { host }
}

#[derive(Clone)]
struct Source {
    http: reqwest::Client,
    endpoint: String,
}

impl Source {
    fn new(endpoint: String) -> Result<Self, reqwest::Error> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()?;
        Ok(Self { http, endpoint })
    }

    async fn call(&self, name: &str, arguments: Value) -> Result<Value, Problem> {
        let response = self
            .http
            .post(&self.endpoint)
            .json(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": name, "arguments": arguments}
            }))
            .send()
            .await
            .map_err(|_| Problem::Unavailable)?
            .error_for_status()
            .map_err(|_| Problem::Unavailable)?;
        let reply: Value = response.json().await.map_err(|_| Problem::Malformed)?;
        decode(&reply)
    }

    async fn read(&self, query: &DiskQuery) -> Result<Value, Error> {
        let data = match self.call("disk_usage", query.arguments()).await {
            Err(Problem::UnknownHost) if query.path.is_none() => {
                return Ok(json!({"host": query.host, "disks": []}));
            }
            result => result?,
        };
        let free_bytes = if query.host == SERVER {
            // One stat on the local root for current capacity, not a file walk.
            rustix::fs::statvfs("/")
                .ok()
                .and_then(|fs| fs.f_bavail.checked_mul(fs.f_frsize))
        } else {
            None
        };
        Ok(project(
            data,
            &query.host,
            query.path.as_deref(),
            free_bytes,
        )?)
    }
}

#[derive(Deserialize)]
struct DiskQuery {
    host: String,
    path: Option<String>,
    cursor: Option<String>,
}

impl DiskQuery {
    fn valid(&self) -> bool {
        matches!(self.host.as_str(), SERVER | MAC)
            && self.path.as_deref().is_none_or(local_path)
            && self
                .cursor
                .as_deref()
                .is_none_or(|cursor| self.path.is_some() && parse_cursor(cursor).is_some())
    }

    fn arguments(&self) -> Value {
        let mut arguments = json!({"host": upstream_host(&self.host), "limit": 4});
        if let Some(path) = &self.path {
            arguments["path"] = json!(path);
            arguments["limit"] = json!(80);
            if let Some(cursor) = self.cursor.as_deref().and_then(parse_cursor) {
                arguments["cursor"] = cursor;
            }
        }
        arguments
    }
}

// Preserve the two upstream cursor types. The browser sends JSON in a query
// parameter, not a coerced string token. Cap before parsing untrusted input.
fn parse_cursor(cursor: &str) -> Option<Value> {
    if cursor.len() > 65_536 {
        return None;
    }
    let value: Value = serde_json::from_str(cursor).ok()?;
    (value.is_object() || value.as_str().is_some_and(|s| s.len() <= 16_384)).then_some(value)
}

pub(super) fn routes(panel: Panel, oauth: Option<Arc<crate::oauth::OAuthService>>) -> Router {
    let Some(oauth) = oauth else {
        return Router::new()
            .route(PATH, get(|| async { Problem::SignIn.into_response() }))
            .route(
                copies::PATH,
                post(|| async { Problem::SignIn.into_response() }),
            )
            .route(
                review::PATH,
                get(|| async { Problem::SignIn.into_response() })
                    .put(|| async { Problem::SignIn.into_response() }),
            );
    };
    let routes = match Source::new(SOURCE_URL.into()) {
        Ok(source) => read_routes(source),
        Err(_) => Router::new()
            .route(PATH, get(|| async { Problem::Unavailable.into_response() }))
            .route(
                copies::PATH,
                post(|| async { Problem::Unavailable.into_response() }),
            ),
    };
    routes
        .merge(review::routes(panel))
        .route_layer(middleware::from_fn_with_state(oauth, human_question_owner))
}

fn read_routes(source: Source) -> Router {
    Router::new()
        .route(PATH, get(read))
        .route(copies::PATH, post(copies::read))
        .with_state(source)
}

async fn read(
    State(source): State<Source>,
    Query(query): Query<DiskQuery>,
) -> Result<impl IntoResponse, Error> {
    if !query.valid() {
        return Err(error(StatusCode::BAD_REQUEST, "disk_address_invalid"));
    }
    let data = source.read(&query).await?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(data)))
}

impl From<Problem> for Error {
    fn from(problem: Problem) -> Self {
        match problem {
            Problem::SignIn => error(StatusCode::UNAUTHORIZED, "owner_sso_required"),
            Problem::Unavailable | Problem::UnknownHost => {
                error(StatusCode::SERVICE_UNAVAILABLE, "disk_snapshot_unavailable")
            }
            Problem::Changed => error(StatusCode::CONFLICT, "disk_snapshot_changed"),
            Problem::MissingFolder => error(StatusCode::NOT_FOUND, "disk_folder_unavailable"),
            Problem::Malformed => error(StatusCode::BAD_GATEWAY, "disk_snapshot_invalid"),
        }
    }
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        Error::from(self).into_response()
    }
}

#[cfg(test)]
mod paging_tests;
