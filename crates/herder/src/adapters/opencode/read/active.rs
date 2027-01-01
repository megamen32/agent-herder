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
    /// registered session. Stop when every requested ID has been seen, the
    /// native inventory ends or the shared deadline expires. Keep the native
    /// archive default (no filter).
    pub async fn search_inventory(
        &self,
        requested: &BTreeSet<String>,
    ) -> Result<OpenCodeSearchInventory, ReadError> {
        const PAGE_SIZE: &str = "256";
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
        let mut pending = requested.clone();
        let mut sessions = Vec::new();
        let mut cursor = None::<String>;
        let mut used_cursors = BTreeSet::new();
        let mut verified_page = false;
        while !pending.is_empty() {
            let mut url = self.connection.endpoint().clone();
            {
                let mut query = url.query_pairs_mut();
                query.clear().append_pair("limit", PAGE_SIZE);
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
                Ok(Err(error)) if verified_page && is_transient_page_failure(&error) => break,
                Ok(Err(error)) => return Err(error),
                Err(_) => break,
            };
            verified_page = true;
            let (remaining, matches) = select_search_metadata(requested, pending, page.sessions);
            pending = remaining;
            sessions.extend(matches);
            match page.next {
                Some(next) if used_cursors.insert(next.clone()) => cursor = Some(next),
                _ => break,
            }
        }
        Ok(OpenCodeSearchInventory {
            sessions,
            complete: pending.is_empty(),
        })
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

/// Keep only requested observations, including duplicates so the caller can
/// still reject ambiguous identity. Unregistered rows do not consume the budget
/// of IDs the search needs to find.
fn select_search_metadata(
    requested: &BTreeSet<String>,
    mut pending: BTreeSet<String>,
    rows: Vec<OpenCodeSession>,
) -> (BTreeSet<String>, Vec<OpenCodeSession>) {
    let matches = rows
        .into_iter()
        .filter(|row| {
            let id = &row.address.native_session_id;
            pending.remove(id);
            requested.contains(id)
        })
        .collect();
    (pending, matches)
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
    fn unrelated_native_rows_do_not_exhaust_the_requested_inventory() {
        let row = |id: String| OpenCodeSession {
            address: SessionAddress {
                instance: InstanceRef {
                    node: crate::domain::address::NodeRef("test".into()),
                    instance_id: "opencode".into(),
                },
                native_session_id: id,
            },
            title: None,
            parent_session_id: None,
            project_id: "project".into(),
            outcome: None,
            needs_permission: None,
            model: None,
            time: OpenCodeSessionTime {
                created: 0.0, updated: 0.0, busy: None, idle: None, archived: None,
            },
            directory: "/work".into(),
        };
        let older = row("ses_older_registered".into());
        let requested = BTreeSet::from([older.address.native_session_id.clone()]);
        let first = (0..256).map(|i| row(format!("ses_unregistered_{i}"))).collect();
        let (pending, matches) = select_search_metadata(&requested, requested.clone(), first);
        assert!(matches.is_empty());
        assert_eq!(pending, requested);
        let (pending, matches) =
            select_search_metadata(&requested, pending, vec![older.clone(), older.clone()]);
        assert!(pending.is_empty());
        assert_eq!(matches, vec![older.clone(), older], "keep duplicates for identity validation");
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
