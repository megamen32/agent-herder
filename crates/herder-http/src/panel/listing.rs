use super::{Arc, Panel, Value, catalog, json};
use herder::application::scoped_stop::mcp_task_server::ScopedTaskServer;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, watch};

type Rows = Vec<Value>;
type Read = Result<Rows, &'static str>;
type Snapshot = (Read, bool, bool);

#[derive(Debug, PartialEq)]
enum Refresh {
    Replace,
    Keep,
    Clear,
}

// Owners list only registered sessions, so most real pages are partial: a partial page
// with rows is still the best known answer, and an empty one while warming says nothing new.
fn refresh(result: &Snapshot) -> Refresh {
    match result {
        (Ok(_), false, _) => Refresh::Replace,
        (Ok(rows), true, _) if !rows.is_empty() => Refresh::Replace,
        (Ok(_), true, true) => Refresh::Keep,
        (Err(code), _, _) if transient(code) => Refresh::Keep,
        _ => Refresh::Clear,
    }
}
struct Observation<'a> {
    instance: &'a str,
    read: Read,
    cache: Option<(Instant, Rows)>,
    cache_on_failure: bool,
}

pub(super) struct Listing {
    pub rows: Rows,
    pub degraded: Rows,
    pub warming: bool,
    /// Coverage gaps hidden by normal neighbour-list projection; only held filtering uses this.
    pub held_neighbour_incomplete: bool,
}

fn wait(elapsed_ms: u128) -> Duration {
    Duration::from_millis(2000u128.saturating_sub(elapsed_ms) as u64)
}
/// How long a last good snapshot may stand in for a stalled read. Cached rows skip the
/// grant projection of a fresh read, so a revoked session stays visible at most this long.
const MAX_STALE: Duration = Duration::from_secs(15 * 60);

// Stale-while-revalidate: a failed read may fall back to the last good snapshot for a
// bounded time. The source's own flag decides; the harness name never does.
fn cached_rows(error: &str, age: Duration, cache_on_failure: bool) -> bool {
    cache_on_failure && transient(error) && age <= MAX_STALE
}

/// Which owner a row came from: with it the list knows the account of a chat.
fn from_instance(mut rows: Rows, instance: &str) -> Rows {
    for row in rows.iter_mut().filter(|row| row.is_object()) {
        row["instanceId"] = json!(instance);
    }
    rows
}

fn merge<'a>(
    sources: impl IntoIterator<Item = (Observation<'a>, bool, bool)>,
    now: Instant,
) -> Listing {
    let mut list = Listing {
        rows: vec![],
        degraded: vec![],
        warming: false,
        held_neighbour_incomplete: false,
    };
    for (observation, partial, warming) in sources {
        list.warming |= warming;
        let instance = observation.instance;
        match observation.read {
            Ok(rows) => {
                let rows = from_instance(rows, instance);
                if partial {
                    list.degraded
                        .push(json!({"instance":instance,"error":"partial","cached":false}));
                }
                list.rows.extend(rows);
            }
            Err(error) => {
                let fallback = observation.cache.filter(|(at, _)| {
                    cached_rows(
                        error,
                        now.saturating_duration_since(*at),
                        observation.cache_on_failure,
                    )
                });
                list.degraded.push(match &fallback {
                    Some((at, _)) => json!({
                        "instance":instance,
                        "error":error,
                        "cached":true,
                        "stale_ms":now.saturating_duration_since(*at).as_millis() as u64
                    }),
                    None => json!({"instance":instance,"error":error,"cached":false}),
                });
                if let Some((_, rows)) = fallback {
                    list.rows.extend(from_instance(rows, instance));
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

/// The panel's sources, read again on each request, so an owner added at runtime is seen.
pub type Sources = Arc<dyn Fn() -> Arc<Vec<Source>> + Send + Sync>;

/// Sources that never change, for a panel built from a fixed list.
#[cfg(test)]
pub fn fixed_sources(sources: Vec<Source>) -> Sources {
    let sources = Arc::new(sources);
    Arc::new(move || sources.clone())
}

#[derive(Clone)]
pub struct Source {
    pub(super) instance: String,
    pub(super) host: String,
    pub(super) harness: String,
    pub(super) server: Arc<ScopedTaskServer>,
    // Whether the last good snapshot may stand in for a failed read. Every source
    // starts with true; a source whose access cannot be re-checked may set false.
    cache_on_failure: bool,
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
    pub(super) fn cached_title(&self, native:&str)->Option<String>{
        let state=self.state.try_lock().ok()?;
        let (_,rows)=state.cache.as_ref()?;
        rows.iter().find(|row|row["id"]==native)?["title"].as_str().map(str::to_owned)
    }
    pub fn new(instance: &str, host: &str, harness: &str, server: Arc<ScopedTaskServer>) -> Self {
        Self {
            instance: instance.into(),
            host: host.into(),
            harness: harness.into(),
            server,
            cache_on_failure: true,
            state: Arc::default(),
        }
    }

    /// A source whose rows must never outlive a failed read (its grants cannot be
    /// re-checked without one) opts out of the stale fallback here.
    pub fn with_cache_on_failure(mut self, cache_on_failure: bool) -> Self {
        self.cache_on_failure = cache_on_failure;
        self
    }

    async fn read(&self) -> Result<Snapshot, &'static str> {
        let request = snapshot_request();
        let reply = self.server.panel_call(request).await.ok_or("unsupported")?;
        let value = reply.structured_content.unwrap_or(Value::Null);
        if reply.is_error == Some(true) {
            return Err(failure(&value));
        }
        let (mut rows, partial, warming) = project(&value, &self.harness, &self.host);
        for row in rows.iter_mut().flatten() {
            row["instance"] = json!(self.instance);
        }
        Ok((rows, partial, warming))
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
        let observation = Observation {
            instance: &self.instance,
            read: rows,
            cache: self.state.lock().await.cache.clone(),
            cache_on_failure: self.cache_on_failure,
        };
        (observation, partial, warming)
    }
}

pub(super) fn snapshot_request() -> catalog::Dispatched {
    whole(catalog::dispatch("session_list", json!({})).expect("static session list"))
}

/// Asks a listing for everything at once instead of a page; other requests stay as they are.
pub(crate) fn whole(mut request: catalog::Dispatched) -> catalog::Dispatched {
    if let catalog::Request::Sessions(catalog::Sessions::List { panel_snapshot, .. }) =
        &mut request.request
    {
        *panel_snapshot = true;
    }
    request
}

fn transient(code: &str) -> bool {
    // An unfinished read can still return an access refusal.
    matches!(
        code,
        "session_list_transport" | "timeout" | "owner_read_timeout"
    )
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
    /// The owners of the panel as they are at this call.
    pub fn sources(&self) -> Arc<Vec<Source>> {
        (self.sources)()
    }

    pub(super) async fn listing(&self) -> Listing {
        let start = Instant::now();
        let sources = self.sources();
        let off = herder::application::switched_off::load();
        let local = futures_util::future::join_all(
            sources.iter().filter(|s| !off.instance(&s.instance)).map(|s| s.observe(start)),
        );
        let (results, (rows, notes, held_neighbour_incomplete)) =
            tokio::join!(local, super::neighbour_rows::read(&off));
        let mut list = merge(results, Instant::now());
        list.rows.extend(rows);
        list.degraded.extend(notes);
        list.held_neighbour_incomplete = held_neighbour_incomplete;
        list
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observed(
        instance: &str,
        read: Read,
        cache: Option<(Instant, Rows)>,
        cache_on_failure: bool,
    ) -> (Observation<'_>, bool, bool) {
        (
            Observation {
                instance,
                read,
                cache,
                cache_on_failure,
            },
            false,
            false,
        )
    }

    #[test]
    fn refresh_policy() {
        for (result, expected) in [
            ((Ok(vec![]), false, false), Refresh::Replace),
            ((Err("session_list_transport"), false, false), Refresh::Keep),
            ((Err("owner_read_timeout"), false, false), Refresh::Keep),
            ((Err("owner_refused"), false, false), Refresh::Clear),
            ((Ok(vec![json!(1)]), true, false), Refresh::Replace),
            ((Ok(vec![json!(1)]), true, true), Refresh::Replace),
            ((Ok(vec![]), true, true), Refresh::Keep),
            ((Ok(vec![]), true, false), Refresh::Clear),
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
        let other = catalog::dispatch("discover_projects", json!({})).unwrap();
        assert!(matches!(whole(other).request, catalog::Request::Discover(_)));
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
        assert!(
            merge(
                [observed(
                    "a",
                    Err("owner_refused"),
                    Some((now, vec![json!(1)])),
                    true
                )],
                now
            )
            .rows
            .is_empty()
        );
    }

    #[test]
    fn ambiguous_panel_addresses_are_not_offered_as_clickable_chats() {
        let row = json!({"hostId":"a","harness":"codex","id":"same"});
        let other = json!({"hostId":"b","harness":"codex","id":"same"});
        let result = merge(
            [
                observed("first", Ok(vec![row.clone(), other.clone()]), None, true),
                observed("second", Ok(vec![row]), None, true),
            ],
            Instant::now(),
        );
        assert_eq!(result.rows, from_instance(vec![other], "first"));
        assert_eq!(result.degraded[0]["error"], "ambiguous_instance");
    }

    #[test]
    fn transient_codes_are_timeouts_and_transport_drops() {
        for (code, expected) in [
            ("session_list_transport", true),
            ("timeout", true),
            ("owner_read_timeout", true),
            ("owner_busy", false),
            ("owner_refused", false),
            ("worker_failed", false),
            ("source_unavailable", false),
        ] {
            assert_eq!(transient(code), expected, "{code}");
        }
    }

    #[test]
    fn cached_rows_table() {
        let fresh = Duration::from_secs(5);
        for (error, age, cache_on_failure, expected) in [
            ("timeout", fresh, true, true),
            ("timeout", fresh, false, false),
            ("timeout", MAX_STALE, true, true),
            ("timeout", MAX_STALE + Duration::from_secs(1), true, false),
            ("session_list_transport", fresh, true, true),
            ("owner_read_timeout", fresh, true, true),
            ("owner_read_timeout", fresh, false, false),
            ("owner_refused", fresh, true, false),
            ("worker_failed", fresh, true, false),
        ] {
            assert_eq!(
                cached_rows(error, age, cache_on_failure),
                expected,
                "{error} {cache_on_failure}"
            );
        }
    }

    #[test]
    fn failure_mapping_and_wait_deadline() {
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
    }

    #[test]
    fn stale_snapshot_is_served_within_the_bound_when_allowed() {
        let cached = vec![json!({"id":"old"})];
        let at = Instant::now() + MAX_STALE;
        let now = at + Duration::from_secs(600);
        let list = merge(
            [
                observed("a", Ok(vec![json!({"id":"fresh"})]), None, true),
                observed("b", Err("timeout"), Some((at, cached.clone())), true),
                observed(
                    "c",
                    Err("session_list_transport"),
                    Some((at - Duration::from_secs(1), cached.clone())),
                    false,
                ),
                observed("d", Err("owner_refused"), Some((at, cached.clone())), true),
                observed(
                    "e",
                    Err("timeout"),
                    Some((now - MAX_STALE - Duration::from_secs(1), cached)),
                    true,
                ),
            ],
            now,
        );
        assert_eq!(list.rows, [json!({"id":"fresh","instanceId":"a"}), json!({"id":"old","instanceId":"b"})]);
        assert_eq!(
            list.degraded,
            [
                json!({"instance":"b","error":"timeout","cached":true,"stale_ms":600_000u64}),
                json!({"instance":"c","error":"session_list_transport","cached":false}),
                json!({"instance":"d","error":"owner_refused","cached":false}),
                json!({"instance":"e","error":"timeout","cached":false}),
            ]
        );
    }

    #[test]
    fn empty_fresh_read_and_warming_flags() {
        let now = Instant::now();
        let empty = merge(
            [observed("a", Ok(vec![]), Some((now, vec![json!(1)])), true)],
            now,
        );
        assert!(empty.rows.is_empty() && empty.degraded.is_empty());
        let warm = merge(
            [(
                Observation {
                    instance: "b",
                    read: Ok(vec![]),
                    cache: None,
                    cache_on_failure: true,
                },
                true,
                true,
            )],
            now,
        );
        assert!(warm.warming && warm.degraded[0]["error"] == "partial");
    }
}

/// Pure: whether an owner read names the same instance, node, harness and session as a target.
pub fn matches_owner(
    owner: &Value,
    source: (&str, &str, &str),
    target: (Option<&str>, &str, &str),
) -> bool {
    let (instance, node, kind) = source;
    let (host, harness, id) = target;
    kind == harness
        && host.is_none_or(|h| h == node)
        && owner["instance_ref"] == instance
        && owner["node_ref"] == node
        && owner["native_session_id"] == id
        && owner["harness"] == harness
}
