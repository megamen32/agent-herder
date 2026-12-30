use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
struct NativeActivity {
    status: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
}

/// The live server answers `{"data":{id:{type}}}`; older builds answered the
/// bare map. Both shapes are accepted, anything else is unavailable.
fn parse_active(body: serde_json::Value) -> Result<BTreeSet<String>, ReadError> {
    let rows = match body {
        serde_json::Value::Object(mut map) if map.len() == 1 && map.contains_key("data") => {
            map.remove("data").unwrap_or_default()
        }
        other => other,
    };
    let value: BTreeMap<String, NativeActivity> = serde_json::from_value(rows)
        .map_err(|_| ReadError("invalid OpenCode active inventory".into()))?;
    let mut active = BTreeSet::new();
    for (id, value) in value {
        if !valid_native_session_id(&id) {
            return Err(ReadError("invalid native active identity".into()));
        }
        match value.status.or(value.kind).as_deref() {
            Some("busy" | "running" | "active" | "retry") => {
                active.insert(id);
            }
            Some("idle" | "stopped" | "completed" | "error" | "failed" | "aborted") => (),
            _ => return Err(ReadError("unknown native active state".into())),
        }
    }
    Ok(active)
}

impl OpenCodeSessionReader {
    pub async fn active_ids(&self) -> Result<BTreeSet<String>, ReadError> {
        let response = self
            .connection
            .request(
                "herder-owner-active-inventory",
                Method::GET,
                "/api/session/active",
            )
            .map_err(map_connection_error)?
            .send()
            .await
            .map_err(|_| ReadError("session_list_transport".into()))?;
        if !response.status().is_success() {
            return Err(ReadError(format!(
                "OpenCode active inventory returned HTTP {}",
                response.status()
            )));
        }
        parse_active(
            response
                .json()
                .await
                .map_err(|_| ReadError("invalid OpenCode active inventory".into()))?,
        )
    }

    /// Read the native first page (OpenCode defaults to newest 50 sessions).
    /// Any returned cursor remains opaque and is passed through unchanged.
    pub async fn list_sessions(
        &self,
        request_id: impl Into<String>,
    ) -> Result<OpenCodeSessionPage, ReadError> {
        self.session_page(request_id, "/api/session").await
    }

    pub async fn list_recent_sessions(
        &self,
        request_id: impl Into<String>,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<OpenCodeSessionPage, ReadError> {
        let mut url = self.connection.endpoint().clone();
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("limit", &limit.to_string());
            if let Some(cursor) = cursor {
                query.append_pair("cursor", cursor);
            } else {
                query
                    .append_pair("order", "desc")
                    .append_pair("archived", "false");
            }
        }
        let path = format!("/api/session?{}", url.query().unwrap_or_default());
        self.session_page(request_id, &path).await
    }

    /// One metadata inventory for a search, rather than one HTTP request per
    /// registered session. Keep the native archive default (no filter).
    /// A slow or transiently failing page leaves the verified pages to the
    /// caller as an incomplete inventory; identity and authorization
    /// failures still fail the whole read.
    pub async fn search_inventory(
        &self,
        limit: usize,
    ) -> Result<OpenCodeSearchInventory, ReadError> {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
        let mut sessions = Vec::new();
        let mut cursor = None::<String>;
        let mut complete = true;
        while sessions.len() < limit {
            let mut url = self.connection.endpoint().clone();
            let remaining = limit - sessions.len();
            {
                let mut query = url.query_pairs_mut();
                query.clear().append_pair("limit", &remaining.to_string());
                if let Some(cursor) = &cursor {
                    query.append_pair("cursor", cursor);
                } else {
                    query.append_pair("order", "desc");
                }
            }
            let path = format!("/api/session?{}", url.query().unwrap_or_default());
            let page = match tokio::time::timeout_at(
                deadline,
                self.session_page("herder-search-inventory", &path),
            )
            .await
            {
                Ok(Ok(page)) => page,
                Ok(Err(error)) if !sessions.is_empty() && is_transient_page_failure(&error) => {
                    complete = false;
                    break;
                }
                Ok(Err(error)) => return Err(error),
                Err(_) => {
                    complete = false;
                    break;
                }
            };
            if page.sessions.is_empty() {
                break;
            }
            sessions.extend(page.sessions.into_iter().take(remaining));
            cursor = page.next;
            if cursor.is_none() {
                break;
            }
        }
        Ok(OpenCodeSearchInventory { sessions, complete })
    }

    async fn session_page(
        &self,
        request_id: impl Into<String>,
        path: &str,
    ) -> Result<OpenCodeSessionPage, ReadError> {
        let request = self
            .connection
            .request(request_id, Method::GET, path)
            .map_err(map_connection_error)?;
        // HTTP errors (especially 401) must never qualify for stale fallback.
        let response = request
            .send()
            .await
            .map_err(|_| ReadError("session_list_transport".into()))?;
        if response.status() == StatusCode::UNAUTHORIZED {
            return Err(ReadError(
                "OpenCode session list rejected the configured identity".into(),
            ));
        }
        if !response.status().is_success() {
            return Err(ReadError(format!(
                "OpenCode session list returned HTTP {}",
                response.status().as_u16()
            )));
        }
        let bytes = response
            .bytes()
            .await
            .map_err(|_| ReadError("session_list_transport".into()))?;
        let wire: SessionListWire =
            serde_json::from_slice(&bytes).map_err(|e| ReadError(e.to_string()))?;
        let mut sessions = Vec::with_capacity(wire.data.len());
        for session in wire.data {
            sessions.push(self.project_session(session)?);
        }
        Ok(OpenCodeSessionPage {
            sessions,
            previous: wire.cursor.previous,
            next: wire.cursor.next,
        })
    }
}

/// Transport and server-side (5xx) failures of `session_page` come back; its
/// identity, authorization, decode and other status failures do not.
fn is_transient_page_failure(error: &ReadError) -> bool {
    error.0 == "session_list_transport"
        || error.0.starts_with("OpenCode session list returned HTTP 5")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn native_active_is_independent_of_recent_history() {
        let rows = json!({"ses_external":{"type":"busy"},
            "ses_retry":{"status":"retry"},"ses_idle":{"type":"idle"}});
        let expected = BTreeSet::from(["ses_external".into(), "ses_retry".into()]);
        assert_eq!(parse_active(rows.clone()).unwrap(), expected);
        assert_eq!(parse_active(json!({"data": rows})).unwrap(), expected);
        assert!(parse_active(json!({"data":{}})).unwrap().is_empty());
        assert!(parse_active(json!({"ses_idle":{"type":"unknown"}})).is_err());
        assert!(parse_active(json!({"data":{"ses_idle":{"type":"unknown"}}})).is_err());
        assert!(parse_active(json!([])).is_err());
    }

    #[test]
    fn page_failures_split_into_transient_and_fatal() {
        assert!(is_transient_page_failure(&ReadError(
            "session_list_transport".into()
        )));
        assert!(is_transient_page_failure(&ReadError(
            "OpenCode session list returned HTTP 503".into()
        )));
        assert!(!is_transient_page_failure(&ReadError(
            "OpenCode session list rejected the configured identity".into()
        )));
        assert!(!is_transient_page_failure(&ReadError(
            "OpenCode session list returned HTTP 404".into()
        )));
    }
}

#[cfg(test)]
#[path = "active_wire_tests.rs"]
mod active_wire_tests;
