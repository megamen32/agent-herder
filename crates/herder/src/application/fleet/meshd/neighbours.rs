//! What the neighbouring herders of this machine look like: their instances and
//! registered sessions, read over meshd in the background. A caller never waits
//! for a neighbour that has been tried before, so a dead one costs nothing.
use super::{fanout, Reply};
#[cfg(unix)]
use super::wire;
use futures_util::future::join_all;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError},
    time::{Duration, Instant},
};

pub type Call = Arc<dyn Fn(String, &'static str, Value) -> Reply + Send + Sync>;

/// How long rows of a silent neighbour stay visible, marked with its error.
const MAX_STALE: Duration = Duration::from_secs(15 * 60);
/// The listing of one instance is at most this many pages, the newest chats first.
const MAX_PAGES: usize = 4;
const FIRST_ANSWER: Duration = Duration::from_secs(2);

/// The last observation of one neighbour.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Neighbour {
    pub key: String,
    /// Node ID, known once the neighbour has answered.
    pub host: Option<String>,
    pub instances: Vec<Value>,
    pub sessions: Vec<Value>,
    /// Some sessions of the reachable machine are missing from `sessions`.
    pub partial: bool,
    /// Instances whose chats could not be read the last time.
    pub silent: Vec<String>,
    /// Why the machine did not answer the last time.
    pub error: Option<&'static str>,
}

#[derive(Clone, Default)]
struct Entry {
    seen: Neighbour,
    answered: Option<Instant>,
    /// When each instance listed its chats.
    heard: BTreeMap<String, Instant>,
    tried: Option<Instant>,
    running: bool,
}

impl Entry {
    /// The entry once a read has ended: an instance that listed its chats was heard now.
    fn after(mut self, read: Result<Neighbour, &'static str>, now: Instant) -> Self {
        if let Ok(seen) = &read {
            self.answered = Some(now);
            let ids = seen.instances.iter().filter_map(|row| row["instance_ref"].as_str());
            let spoke = ids.filter(|id| !seen.silent.iter().any(|silent| silent == id));
            self.heard.extend(spoke.map(|id| (id.to_owned(), now)));
        }
        let age = self.answered.map_or(Duration::MAX, |at| now - at);
        let heard = self.heard.iter().map(|(id, at)| (id.clone(), now - *at)).collect();
        Self { seen: observed(self.seen, age, &heard, read), tried: Some(now), running: false, ..self }
    }
}

/// Read again only on demand: often while it answers, rarely while it does not.
fn due(tried: Option<Duration>, error: bool, running: bool) -> bool {
    let pause = Duration::from_secs(if error { 30 } else { 5 });
    !running && tried.is_none_or(|age| age >= pause)
}

/// The instances of one other machine; replies about this machine are ignored.
fn instances(reply: &Value, local: &str) -> Option<(String, Vec<Value>)> {
    let rows = reply["instances"].as_array()?;
    let remote = |row: &&Value| row["node_ref"].as_str().is_some_and(|n| !n.is_empty() && n != local);
    let host = rows.iter().find(remote)?["node_ref"].as_str()?.to_owned();
    let own = rows.iter().filter(|row| row["node_ref"] == host.as_str()).cloned().collect();
    Some((host, own))
}

/// Puts together what each instance answered: its rows and whether they are all.
fn gathered(host: &str, parts: Vec<(String, Option<(Vec<Value>, bool)>)>) -> (Vec<Value>, bool, Vec<String>) {
    let (mut sessions, mut partial, mut silent) = (Vec::new(), false, Vec::new());
    for (instance, part) in parts {
        let Some((rows, complete)) = part else {
            silent.push(instance);
            continue;
        };
        partial |= !complete;
        if let Value::Array(rows) = fanout::named(json!({"sessions":rows}), &instance, host)["sessions"].take() {
            sessions.extend(rows);
        }
    }
    (sessions, partial || !silent.is_empty(), silent)
}

/// A failed read keeps what was known, of the machine or of one instance; whoever
/// stays silent loses its rows after a while.
fn observed(
    before: Neighbour,
    age: Duration,
    heard: &BTreeMap<String, Duration>,
    read: Result<Neighbour, &'static str>,
) -> Neighbour {
    match read {
        Ok(mut seen) => {
            let recent = |id: &str| heard.get(id).is_some_and(|age| *age <= MAX_STALE);
            let kept = |row: &&Value| before.instance(row).is_some_and(|id| seen.silent.iter().any(|s| s == id) && recent(id));
            let kept: Vec<_> = before.sessions.iter().filter(kept).cloned().collect();
            seen.sessions.extend(kept);
            seen
        }
        Err(error) if age <= MAX_STALE => Neighbour { error: Some(error), ..before },
        Err(error) => Neighbour { error: Some(error), sessions: vec![], ..before },
    }
}

impl Neighbour {
    /// The instance that owns a session row; a row of the only instance needs no name.
    pub fn instance<'a>(&'a self, row: &'a Value) -> Option<&'a str> {
        let named = row.pointer("/address/instance/instance_id").or_else(|| row.get("instance_ref"));
        match (named, self.instances.as_slice()) {
            (Some(id), _) => id.as_str(),
            (None, [only]) => only["instance_ref"].as_str(),
            _ => None,
        }
    }

    pub fn harness(&self, row: &Value) -> Option<&str> {
        let id = self.instance(row)?;
        self.instances.iter().find(|instance| instance["instance_ref"] == id)?["harness"].as_str()
    }
}

pub struct Neighbours {
    local: String,
    call: Call,
    state: Mutex<BTreeMap<String, Entry>>,
}

impl Neighbours {
    pub fn new(local: &str, keys: impl IntoIterator<Item = String>, call: Call) -> Arc<Self> {
        let entry = |key: String| (key.clone(), Entry { seen: Neighbour { key, ..Default::default() }, ..Default::default() });
        Arc::new(Self { local: local.into(), call, state: Mutex::new(keys.into_iter().map(entry).collect()) })
    }

    fn state(&self) -> MutexGuard<'_, BTreeMap<String, Entry>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn call(&self, key: &str, tool: &'static str, args: Value) -> Reply {
        (self.call)(key.to_owned(), tool, args)
    }

    /// Makes a session created there addressable before the next listing names it.
    pub fn created(&self, key: &str, session: &str) {
        if let Some(entry) = self.state().get_mut(key) {
            entry.seen.sessions.push(json!({"session_ref":session}));
        }
    }

    async fn read(&self, key: &str) -> Result<Neighbour, &'static str> {
        let reply = self.call(key, "discover_instances", json!({})).await?;
        let (host, instances) = instances(&reply, &self.local).ok_or("fleet_invalid_metadata")?;
        let ids = instances.iter().filter_map(|row| row["instance_ref"].as_str());
        let parts = join_all(ids.map(|id| async move { (id.to_owned(), self.sessions(key, id).await) })).await;
        let (sessions, partial, silent) = gathered(&host, parts);
        Ok(Neighbour { key: key.into(), host: Some(host), instances, sessions, partial, silent, error: None })
    }

    /// The chats of one instance and whether these are all; nothing when it did not answer.
    async fn sessions(&self, key: &str, instance: &str) -> Option<(Vec<Value>, bool)> {
        let mut sessions = Vec::new();
        let mut args = json!({"scope":"all","instance_ref":instance});
        for page in 0..MAX_PAGES {
            let reply = self.call(key, "session_list", args.clone()).await.ok();
            let Some(rows) = reply.as_ref().and_then(|reply| reply["sessions"].as_array()) else {
                return (page > 0).then_some((sessions, false));
            };
            sessions.extend(rows.iter().cloned());
            let reply = reply.as_ref()?;
            match reply["next_cursor"].as_str() {
                Some(cursor) => args["cursor"] = json!(cursor),
                None => return Some((sessions, reply["complete"] != false)),
            }
        }
        Some((sessions, false))
    }

    fn refresh(self: &Arc<Self>) {
        let mut state = self.state();
        for (key, entry) in state.iter_mut() {
            if !due(entry.tried.map(|at| at.elapsed()), entry.seen.error.is_some(), entry.running) {
                continue;
            }
            entry.running = true;
            let (this, key) = (self.clone(), key.clone());
            tokio::spawn(async move {
                // A panic in one read must not leave the neighbour "running" for good.
                let read = {
                    let (this, key) = (this.clone(), key.clone());
                    tokio::spawn(async move { this.read(&key).await })
                };
                let read = read.await.unwrap_or(Err("fleet_reader_failed"));
                let mut state = this.state();
                let Some(entry) = state.get_mut(&key) else { return };
                *entry = std::mem::take(entry).after(read, Instant::now());
            });
        }
    }

    /// Every neighbour that has ever answered.
    pub async fn snapshot(self: &Arc<Self>) -> Vec<Neighbour> {
        self.everyone().await.into_iter().filter(|n| n.host.is_some()).collect()
    }

    /// The silent ones too, without a host. Only the very first read is awaited, briefly.
    pub async fn everyone(self: &Arc<Self>) -> Vec<Neighbour> {
        self.refresh();
        let started = Instant::now();
        loop {
            let state = self.state().clone();
            if started.elapsed() >= FIRST_ANSWER || state.values().all(|e| e.tried.is_some()) {
                return state.into_values().map(|e| e.seen).collect();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}

static SHARED: OnceLock<Option<Arc<Neighbours>>> = OnceLock::new();

/// Names this machine once at startup. Neighbours are the explicitly allowed
/// roster keys; without an allowlist or a local meshd there are none.
#[cfg(unix)]
pub fn start(local: &str) {
    SHARED.get_or_init(|| {
        let keys = wire::parse_allowed(std::env::var("AGENT_HERDER_MESHD_ALLOWED_PEERS").ok().as_deref());
        let client = Arc::new(super::MeshdClient::from_env()?);
        let call: Call = Arc::new(move |key, tool, args| {
            let client = client.clone();
            Box::pin(async move { client.call(&key, tool, &args).await.map_err(|e| e.code()) })
        });
        (!keys.is_empty()).then(|| Neighbours::new(local, keys, call))
    });
}

/// The shared local meshd observation exists only after the native transport
/// was started. Other platforms have no such observation; a configured
/// HTTPS/relay owner remains a separate, real route.
pub fn shared() -> Option<&'static Arc<Neighbours>> {
    SHARED.get()?.as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: fn(u64) -> Duration = Duration::from_secs;

    #[cfg(not(unix))]
    #[test]
    fn unavailable_local_meshd_is_not_a_fabricated_snapshot() {
        assert!(shared().is_none());
    }

    #[test]
    fn a_silent_neighbour_is_tried_less_often_and_never_twice_at_once() {
        for (tried, error, running, expected) in [
            (None, false, false, true),
            (None, false, true, false),
            (Some(S(4)), false, false, false),
            (Some(S(5)), false, false, true),
            (Some(S(29)), true, false, false),
            (Some(S(30)), true, false, true),
        ] {
            assert_eq!(due(tried, error, running), expected, "{tried:?} {error} {running}");
        }
    }

    #[test]
    fn a_neighbour_is_one_other_machine() {
        let row = |node: &str, id: &str| json!({"node_ref":node,"instance_ref":id,"harness":"codex"});
        let reply = json!({"instances":[row("me","x"),row("b","one"),row("c","other"),row("b","two")]});
        let (host, rows) = instances(&reply, "me").unwrap();
        assert_eq!((host.as_str(), rows.len()), ("b", 2));
        assert_eq!(instances(&json!({"instances":[row("me","x")]}), "me"), None);
        assert_eq!(instances(&json!({}), "me"), None);
    }

    #[test]
    fn a_failure_keeps_the_known_machine_and_drops_only_old_rows() {
        let known = Neighbour { host: Some("b".into()), sessions: vec![json!(1)], ..Default::default() };
        let none = BTreeMap::new();
        let recent = observed(known.clone(), S(60), &none, Err("meshd_send_failed"));
        assert_eq!((recent.sessions.len(), recent.error), (1, Some("meshd_send_failed")));
        let old = observed(known.clone(), MAX_STALE + S(1), &none, Err("meshd_send_failed"));
        assert_eq!((old.host.as_deref(), old.sessions.len()), (Some("b"), 0));
        assert_eq!(observed(recent, S(60), &none, Ok(known.clone())), known);
    }

    #[test]
    fn a_silent_instance_keeps_its_rows_for_a_while() {
        let row = |id: &str| json!({"instance_ref":id,"id":id});
        let before = Neighbour { sessions: vec![row("well"), row("late"), row("dead"), row("gone")], ..Default::default() };
        let read = Neighbour { sessions: vec![row("well")], silent: vec!["late".into(), "dead".into()], ..Default::default() };
        let heard = BTreeMap::from([("late".to_owned(), S(60)), ("dead".to_owned(), MAX_STALE + S(1)), ("gone".to_owned(), S(60))]);
        assert_eq!(observed(before, S(0), &heard, Ok(read)).sessions, [row("well"), row("late")]);
    }

    #[test]
    fn only_an_instance_that_answered_is_heard_again() {
        let start = Instant::now();
        let read = |silent: &[&str]| {
            let instances = ["a", "b"].map(|id| json!({"instance_ref":id})).to_vec();
            let sessions = ["a", "b"].iter().filter(|id| !silent.contains(id)).map(|id| json!({"instance_ref":id})).collect();
            Ok(Neighbour { instances, sessions, silent: silent.iter().map(|s| s.to_string()).collect(), ..Default::default() })
        };
        let first = Entry { running: true, ..Default::default() }.after(read(&[]), start);
        assert_eq!((first.running, first.tried, first.answered), (false, Some(start), Some(start)));
        let late = first.clone().after(read(&["b"]), start + S(60));
        assert_eq!(late.heard, BTreeMap::from([("a".to_owned(), start + S(60)), ("b".to_owned(), start)]));
        assert_eq!(late.seen.sessions.len(), 2);
        let old = late.after(read(&["b"]), start + MAX_STALE + S(1));
        assert_eq!(old.seen.sessions, [json!({"instance_ref":"a"})]);
        let failed = first.after(Err("meshd_send_failed"), start + S(9));
        assert_eq!((failed.answered, failed.tried, failed.seen.sessions.len()), (Some(start), Some(start + S(9)), 2));
    }

    #[test]
    fn rows_are_gathered_under_the_name_of_their_instance() {
        let parts = vec![("a".into(), Some((vec![json!({"id":1})], true))), ("b".into(), None)];
        let row = json!({"id":1,"instance_ref":"a","node_ref":"host"});
        assert_eq!(gathered("host", parts), (vec![row], true, vec!["b".into()]));
        assert_eq!(gathered("host", vec![("a".into(), Some((vec![], true)))]), (vec![], false, vec![]));
        assert_eq!(gathered("host", vec![("a".into(), Some((vec![], false)))]), (vec![], true, vec![]));
    }

    #[test]
    fn a_row_takes_the_harness_of_its_own_instance() {
        let two = Neighbour {
            instances: vec![json!({"instance_ref":"a","harness":"codex"}), json!({"instance_ref":"b","harness":"zcode"})],
            ..Default::default()
        };
        let row = |id: &str| json!({"address":{"instance":{"instance_id":id}}});
        assert_eq!(two.harness(&row("b")), Some("zcode"));
        assert_eq!(two.harness(&row("gone")), None);
        assert_eq!(two.harness(&json!({})), None);
    }

    #[tokio::test]
    async fn a_hung_neighbour_does_not_hide_or_delay_the_others() {
        let call: Call = Arc::new(|key, tool, args| {
            Box::pin(async move {
                if key == "hung" {
                    std::future::pending::<()>().await;
                }
                Ok(match (tool, args["cursor"].as_str()) {
                    ("discover_instances", _) => json!({"instances":[{"node_ref":key,"instance_ref":"i","harness":"codex"}]}),
                    (_, None) => json!({"sessions":[1],"next_cursor":"more"}),
                    _ => json!({"sessions":[2],"next_cursor":null}),
                })
            })
        });
        let all = Neighbours::new("me", ["hung".to_owned(), "well".to_owned()], call);
        let seen = all.snapshot().await;
        assert_eq!(seen.len(), 1);
        assert_eq!((seen[0].host.as_deref(), &seen[0].sessions), (Some("well"), &vec![json!(1), json!(2)]));
        assert!(!seen[0].partial);
        let everyone: Vec<_> = all.everyone().await.into_iter().map(|n| (n.key, n.host)).collect();
        assert_eq!(everyone, [("hung".into(), None), ("well".into(), Some("well".into()))]);
    }

    #[tokio::test]
    async fn a_reachable_machine_with_a_failed_or_endless_listing_is_partial_not_silent() {
        let call: Call = Arc::new(|key, tool, _| {
            Box::pin(async move {
                match (tool, key.as_str()) {
                    ("discover_instances", _) => Ok(json!({"instances":[{"node_ref":key,"instance_ref":"i","harness":"codex"}]})),
                    (_, "endless") => Ok(json!({"sessions":[1],"next_cursor":"more"})),
                    (_, "gap") => Ok(json!({"sessions":[1],"complete":false})),
                    _ => Err("fleet_read_deadline"),
                }
            })
        });
        let all = Neighbours::new("me", ["endless", "gap", "slow"].map(str::to_owned), call);
        let seen: Vec<_> = all.snapshot().await.into_iter().map(|n| (n.sessions.len(), n.partial, n.error)).collect();
        assert_eq!(seen, [(4, true, None), (1, true, None), (0, true, None)]);
    }

    /// Live on server-100: Codex has hundreds of chats and filled every page of the
    /// merged listing, and an instance that failed once lost its chats.
    #[tokio::test]
    async fn no_instance_takes_the_place_of_another() {
        let call: Call = Arc::new(|_, tool, args| {
            Box::pin(async move {
                let row = |id: &str| json!({"instance_ref":id,"node_ref":"b","harness":"h"});
                let chat = |id: &str| json!({"session_ref":format!("s-{id}"),"id":id});
                match (tool, args["instance_ref"].as_str()) {
                    ("discover_instances", _) => Ok(json!({"instances":[row("endless"),row("refuses"),row("last")]})),
                    (_, None | Some("endless")) => Ok(json!({"sessions":[chat("endless")],"next_cursor":"more"})),
                    (_, Some("last")) => Ok(json!({"sessions":[chat("last")],"complete":true})),
                    _ => Err("fleet_owner_refused"),
                }
            })
        });
        let seen = Neighbours::new("me", ["b".to_owned()], call).snapshot().await.remove(0);
        let owners: Vec<_> = seen.sessions.iter().map(|row| (row["id"].as_str().unwrap(), seen.instance(row))).collect();
        assert_eq!(owners.last(), Some(&("last", Some("last"))), "{owners:?}");
        assert_eq!((owners.len(), seen.partial), (MAX_PAGES + 1, true));
    }
}
