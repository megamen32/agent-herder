use super::{catalog, json, Arc, Panel, ScopedTaskServer, Value};
use std::time::{Duration, Instant};
use tokio::sync::{watch, Mutex};

type Rows = Vec<Value>;
type Read = Result<Rows, &'static str>;
type Snapshot = (Read, bool, bool);

#[derive(Debug, PartialEq)]
enum Refresh {
    Replace,
    Keep,
    Clear,
}

fn refresh(result: &Snapshot) -> Refresh {
    match result {
        (Ok(_), false, _) => Refresh::Replace,
        (Err(code), _, _) if transient(code) => Refresh::Keep,
        _ => Refresh::Clear,
    }
}
type Observation<'a> = (&'a str, Read, Option<(Instant, Rows)>);

pub(super) struct Listing {
    pub rows: Rows,
    pub degraded: Rows,
    pub warming: bool,
}

fn wait(elapsed_ms: u128) -> Duration {
    Duration::from_millis(2000u128.saturating_sub(elapsed_ms) as u64)
}
fn allow_cached(harness: &str, failed: bool) -> bool {
    failed && harness != "opencode"
}

fn merge<'a>(
    sources: impl IntoIterator<Item = (Observation<'a>, bool, bool)>,
    now: Instant,
) -> Listing {
    let mut list = Listing {
        rows: vec![],
        degraded: vec![],
        warming: false,
    };
    for ((instance, result, cache), partial, warming) in sources {
        list.warming |= warming;
        match result {
            Ok(rows) => {
                if partial {
                    list.degraded
                        .push(json!({"instance":instance,"error":"partial","cached":false}));
                }
                list.rows.extend(rows);
            }
            Err(error) => {
                let fallback = cache.filter(|(at, _)| {
                    now.duration_since(*at) <= Duration::from_secs(60) && transient(error)
                });
                list.degraded
                    .push(json!({"instance":instance,"error":error,"cached":fallback.is_some()}));
                if let Some((_, rows)) = fallback {
                    list.rows.extend(rows);
                }
            }
        }
    }
    // The panel cannot address two registrations with the same host, harness and ID.
    let address = |row: &Value| {
        Some((
            row["hostId"].as_str()?.to_owned(),
            row["harness"].as_str()?.to_owned(),
            row["id"].as_str()?.to_owned(),
        ))
    };
    let mut seen = std::collections::HashSet::new();
    let duplicates: std::collections::HashSet<_> = list
        .rows
        .iter()
        .filter_map(address)
        .filter(|key| !seen.insert(key.clone()))
        .collect();
    if !duplicates.is_empty() {
        list.rows
            .retain(|row| address(row).is_none_or(|key| !duplicates.contains(&key)));
        list.degraded
            .push(json!({"error":"ambiguous_instance","cached":false}));
    }
    list
}

#[derive(Default)]
struct State {
    pending: Option<watch::Receiver<Option<Snapshot>>>,
    cache: Option<(Instant, Rows)>,
}

#[derive(Clone)]
pub struct Source {
    pub(super) instance: String,
    pub(super) host: String,
    pub(super) harness: String,
    pub(super) server: Arc<ScopedTaskServer>,
    state: Arc<Mutex<State>>,
}

fn project(value: &Value, harness: &str, host: &str) -> Snapshot {
    let rows = value["sessions"]
        .as_array()
        .ok_or("invalid_sessions")
        .and_then(|items| {
            items
                .iter()
                .map(|item| Panel::source_row(item, harness, host).map_err(|_| "invalid_session"))
                .collect()
        });
    (
        rows,
        value["complete"] != true
            || value["native_coverage_complete"] == false
            || value["partial"] == true
            || value["warming"] == true,
        value["warming"] == true,
    )
}

impl Source {
    pub fn new(instance: &str, host: &str, harness: &str, server: Arc<ScopedTaskServer>) -> Self {
        Self {
            instance: instance.into(),
            host: host.into(),
            harness: harness.into(),
            server,
            state: Arc::default(),
        }
    }

    async fn read(&self) -> Result<Snapshot, &'static str> {
        let request = snapshot_request();
        let reply = self.server.panel_call(request).await.ok_or("unsupported")?;
        let value = reply.structured_content.unwrap_or(Value::Null);
        if reply.is_error == Some(true) {
            return Err(failure(&value));
        }
        Ok(project(&value, &self.harness, &self.host))
    }

    // Both endpoints share one admitted refresh. A late success warms the next request.
    async fn observe(&self, start: Instant) -> (Observation<'_>, bool, bool) {
        let mut rx = {
            let mut state = self.state.lock().await;
            state
                .pending
                .get_or_insert_with(|| {
                    let (tx, rx) = watch::channel(None);
                    let source = self.clone();
                    tokio::spawn(async move {
                        let result = source
                            .read()
                            .await
                            .unwrap_or_else(|e| (Err(e), false, false));
                        let mut state = source.state.lock().await;
                        match refresh(&result) {
                            Refresh::Replace => {
                                state.cache = result
                                    .0
                                    .as_ref()
                                    .ok()
                                    .map(|rows| (Instant::now(), rows.clone()))
                            }
                            Refresh::Keep => (),
                            Refresh::Clear => state.cache = None,
                        }
                        tx.send_replace(Some(result));
                        state.pending = None;
                    });
                    rx
                })
                .clone()
        };
        let (rows, partial, warming) =
            match tokio::time::timeout(wait(start.elapsed().as_millis()), rx.changed()).await {
                Ok(Ok(())) => rx.borrow().clone().unwrap(),
                Ok(Err(_)) => {
                    let mut state = self.state.lock().await;
                    if state.pending.as_ref().is_some_and(|p| p.same_channel(&rx)) {
                        state.pending = None;
                    }
                    (Err("worker_failed"), false, false)
                }
                Err(_) => (Err("timeout"), false, false),
            };
        // OpenCode's current grants cannot be checked when its native list fails.
        let cache = if allow_cached(&self.harness, rows.is_err()) {
            self.state.lock().await.cache.clone()
        } else {
            None
        };
        ((&self.instance, rows, cache), partial, warming)
    }
}

pub(super) fn snapshot_request() -> catalog::Dispatched {
    let mut request = catalog::dispatch("session_list", json!({})).expect("static session list");
    if let catalog::Request::Sessions(catalog::Sessions::List { panel_snapshot, .. }) =
        &mut request.request
    {
        *panel_snapshot = true;
    }
    request
}

fn transient(code: &str) -> bool {
    // An unfinished read can still return an access refusal.
    code == "session_list_transport"
}

fn failure(value: &Value) -> &'static str {
    match value["code"].as_str() {
        Some("session_list_transport") => "session_list_transport",
        Some("owner_read_timeout" | "owner_read_cooling_down") => "owner_read_timeout",
        Some("owner_busy" | "owner_queue_full" | "owner_queue_timeout" | "node_busy") => {
            "owner_busy"
        }
        Some("owner_adapter_unavailable") => "owner_adapter_unavailable",
        _ => "owner_refused",
    }
}

impl Panel {
    pub(super) async fn listing(&self) -> Listing {
        let start = Instant::now();
        let results =
            futures_util::future::join_all(self.sources.iter().map(|s| s.observe(start))).await;
        merge(results, Instant::now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_policy() {
        for (result, expected) in [
            ((Ok(vec![]), false, false), Refresh::Replace),
            ((Err("session_list_transport"), false, false), Refresh::Keep),
            ((Err("owner_refused"), false, false), Refresh::Clear),
            ((Ok(vec![json!(1)]), true, false), Refresh::Clear),
            ((Ok(vec![]), true, true), Refresh::Clear),
        ] {
            assert_eq!(refresh(&result), expected);
        }
    }

    #[test]
    fn snapshot_is_panel_only() {
        assert!(matches!(
            snapshot_request().request,
            catalog::Request::Sessions(catalog::Sessions::List {
                panel_snapshot: true,
                ..
            })
        ));
        assert!(catalog::dispatch("session_list", json!({"panel_snapshot":true})).is_err());
    }

    #[test]
    fn projection_keeps_source_identity_and_coverage() {
        let (rows, partial, warm) = project(
            &json!({"sessions":[{"id":"a"}],"complete":true,"native_coverage_complete":false}),
            "codex",
            "node",
        );
        let rows = rows.unwrap();
        assert_eq!(rows[0]["hostId"], "node");
        assert_eq!(rows[0]["harness"], "codex");
        assert!(partial && !warm);
        assert!(project(&Value::Null, "x", "y").0.is_err());
        let now = Instant::now();
        assert!(merge(
            [(
                ("a", Err("owner_refused"), Some((now, vec![json!(1)]))),
                false,
                false
            )],
            now
        )
        .rows
        .is_empty());
    }

    #[test]
    fn ambiguous_panel_addresses_are_not_offered_as_clickable_chats() {
        let row = json!({"hostId":"a","harness":"codex","id":"same"});
        let other = json!({"hostId":"b","harness":"codex","id":"same"});
        let result = merge(
            [
                (
                    ("first", Ok(vec![row.clone(), other.clone()]), None),
                    false,
                    false,
                ),
                (("second", Ok(vec![row]), None), false, false),
            ],
            Instant::now(),
        );
        assert_eq!(result.rows, [other]);
        assert_eq!(result.degraded[0]["error"], "ambiguous_instance");
    }

    #[test]
    fn deadline_and_cache_boundaries() {
        for (harness, failed, expected) in [
            ("opencode", true, false),
            ("codex", true, true),
            ("codex", false, false),
        ] {
            assert_eq!(allow_cached(harness, failed), expected);
        }
        assert!(transient("session_list_transport"));
        assert!(!transient("timeout"));
        assert!(!transient("owner_read_timeout"));
        assert!(!transient("source_unavailable"));
        assert!(!transient("owner_busy"));
        assert_eq!(
            failure(&json!({"code":"session_list_transport"})),
            "session_list_transport"
        );
        assert_eq!(
            failure(&json!({"code":"source_unavailable"})),
            "owner_refused"
        );
        assert_eq!(
            failure(&json!({"code":"owner_read_cooling_down"})),
            "owner_read_timeout"
        );
        assert_eq!(failure(&json!({"code":"unauthorized"})), "owner_refused");
        assert_eq!(wait(1999), Duration::from_millis(1));
        assert_eq!(wait(2001), Duration::ZERO);
        let cached = vec![json!({"id":"old"})];
        let good = Ok(vec![json!({"id":"fresh"})]);
        let bad = Err("session_list_transport");
        let at = Instant::now();
        let now = at + Duration::from_secs(60);
        let list = merge(
            [
                (("a", good, None), false, false),
                (("b", bad, Some((at, cached.clone()))), false, false),
                (
                    (
                        "c",
                        Err("session_list_transport"),
                        Some((at - Duration::from_secs(1), cached)),
                    ),
                    false,
                    false,
                ),
            ],
            now,
        );
        assert_eq!(list.rows, [json!({"id":"fresh"}), json!({"id":"old"})]);
        assert_eq!(
            list.degraded,
            [
                json!({"instance":"b","error":"session_list_transport","cached":true}),
                json!({"instance":"c","error":"session_list_transport","cached":false})
            ]
        );
        let empty = merge(
            [(("a", Ok(vec![]), Some((now, vec![json!(1)]))), false, false)],
            now,
        );
        assert!(empty.rows.is_empty() && empty.degraded.is_empty());
        let warm = merge([(("b", Ok(vec![]), None), true, true)], now);
        assert!(warm.warming && warm.degraded[0]["error"] == "partial");
    }
}
