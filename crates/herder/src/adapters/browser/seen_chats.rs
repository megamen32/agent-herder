//! The chats and Dots of the account as the page itself listed them. `assets/chatgpt-network.js` reports what the sidebar
//! and the Dot list loaded (`chats` events in the browser's ring); they are kept in one file per account, so a listing
//! names them without a tab and without a request to the site. The page loads only the top of its lists: a chat that is
//! not named again is still there.
use super::{Config, drafts, page, valid_route};
use crate::adapters::chatgpt::{dot_tasks::{self, Task}, dots};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{LazyLock, Mutex},
    os::unix::fs::PermissionsExt,
    time::{Duration, Instant},
};

/// The most chats kept for one account; the ones not updated for longest go first.
const KEPT: usize = 2_000;
const RING_PAGE: usize = 200;
const RING_PAGES: usize = 20;
/// A listing asks the bridge no more often than this, and reads its ring from the start this often: a bridge that
/// restarted counts its events anew.
const PAUSE: Duration = Duration::from_secs(10);
const AFRESH: Duration = Duration::from_secs(600);
const SEEN_FILE_MODE: u32 = 0o600;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Seen {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// When the site says the chat last changed (milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_ms: Option<i64>,
    /// It is a task of a Dot, not a chat of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<Task>,
}

/// By native id: `/c/<id>` of a chat, `dot_…` of a Dot, `dottask_…` of a Dot's task.
pub(super) type Chats = BTreeMap<String, Seen>;

fn millis(value: &Value) -> Option<i64> {
    match value {
        Value::String(text) => chrono::DateTime::parse_from_rfc3339(text).ok().map(|at| at.timestamp_millis()),
        Value::Number(seconds) => seconds.as_f64().map(|seconds| (seconds * 1000.0) as i64),
        _ => None,
    }
}

/// Pure: the chats of one `chats` event. Rows this reader does not know are left out.
fn parse(event: &Value) -> Vec<(String, Seen)> {
    let rows = event["data"]["chats"].as_array().map(Vec::as_slice).unwrap_or_default();
    rows.iter()
        .filter_map(|row| {
            let id = match row["dot"].as_str() {
                Some(dot) => dots::session_id(dot)?,
                None => row["id"].as_str().filter(|id| valid_route(id) && !dots::is_session(id) && !dot_tasks::is_session(id))?.to_owned(),
            };
            let title = row["title"].as_str().map(str::trim).filter(|title| !title.is_empty()).map(str::to_owned);
            Some((id, Seen { title, at_ms: millis(&row["at"]), task: None }))
        })
        .collect()
}

/// Pure: what is known after `rows`, the later row winning; a row without a title or a time keeps the known one.
fn merge(mut known: Chats, rows: impl IntoIterator<Item = (String, Seen)>, kept: usize) -> Chats {
    for (id, seen) in rows {
        let old = known.entry(id).or_default();
        *old = Seen { title: seen.title.or_else(|| old.title.take()), at_ms: seen.at_ms.or(old.at_ms), task: seen.task.or_else(|| old.task.take()) };
    }
    if known.len() > kept {
        let mut order: Vec<_> = known.iter().map(|(id, seen)| (dots::is_session(id), seen.at_ms, id.clone())).collect();
        order.sort();
        for (_, _, id) in order.into_iter().take(known.len() - kept) {
            known.remove(&id);
        }
    }
    known
}

fn file(config: &Config) -> PathBuf {
    let scope: String = config.scope.chars().filter(char::is_ascii_alphanumeric).take(64).collect();
    drafts::root_in(&config.home).join(format!("seen-{}-{scope}.json", config.provider.name()))
}

/// What the account's lists named so far. Fail open: an unreadable file is an empty list.
pub(super) fn known(config: &Config) -> Chats {
    std::fs::read(file(config)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

fn save(config: &Config, chats: &Chats) -> std::io::Result<()> {
    let path = file(config);
    if let Some(root) = path.parent() {
        private_root(root)?;
    }
    let part = path.with_extension(format!("{}.part", std::process::id()));
    std::fs::write(&part, serde_json::to_vec(chats)?)?;
    // Account-scoped listing; protect titles and routes from permissive umasks.
    std::fs::set_permissions(&part, std::fs::Permissions::from_mode(SEEN_FILE_MODE))?;
    std::fs::rename(part, path)
}

/// The draft root ours alone, whatever the umask: the draft store refuses a root that others may write to, and every
/// draft of the account with it. The listing of the chats used to make it with `create_dir_all` (0775 under umask 002);
/// one made that way is closed here.
fn private_root(root: &std::path::Path) -> std::io::Result<()> {
    drafts::directory_file(root, true)?.set_permissions(std::fs::Permissions::from_mode(0o700))
}

/// Take `rows` in. One at a time: two looks of one account must not undo each other. Whether they are kept.
pub(super) fn take_in(config: &Config, rows: impl IntoIterator<Item = (String, Seen)>) -> (Chats, bool) {
    static STORE: Mutex<()> = Mutex::new(());
    let _one = STORE.lock().unwrap_or_else(|e| e.into_inner());
    let before = known(config);
    let after = merge(before.clone(), rows, KEPT);
    let kept = after == before || save(config, &after).map_err(|error| crate::adapters::chatgpt::diag_emit(&format!("chatgpt seen chats not saved: {error}"))).is_ok();
    (after, kept)
}

/// Keep the Dots among the ids that a listing of the account named.
pub(super) fn take_in_dots(config: &Config, ids: &[String]) {
    let dots: Vec<_> = ids.iter().filter(|id| dots::is_session(id)).map(|id| (id.clone(), Seen::default())).collect();
    if !dots.is_empty() {
        take_in(config, dots);
    }
}

/// Keep the tasks that the panel of `dot` listed.
pub(super) fn take_in_tasks(config: &Config, dot: &str, answer: &Value) -> usize {
    let rows: Vec<_> = dot_tasks::listed(dot, answer).into_iter()
        .map(|(id, title, at, task)| (id, Seen { title, at_ms: millis(&at), task: Some(task) })).collect();
    let count = rows.len();
    take_in(config, rows);
    count
}

#[cfg(test)]
pub(super) fn list_for_test(config: &Config, id: &str) {
    save(config, &Chats::from([(id.to_owned(), Seen::default())])).unwrap();
}

#[cfg(test)]
pub(super) fn list_task_for_test(config: &Config, id: &str, state: &str, at_ms: i64) {
    let task = Task { status: Some(state.to_owned()), ..Task::default() };
    save(config, &Chats::from([(id.to_owned(), Seen { title: None, at_ms: Some(at_ms), task: Some(task) })])).unwrap();
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Walk {
    since: u64,
    afresh: Instant,
    asked: Instant,
    /// This look has not ended yet.
    looking: bool,
}

/// Pure: the walk of a look at `now`; `None` while the last look is recent or still goes on (a slow bridge must not collect them).
fn next_walk(last: Option<Walk>, now: Instant) -> Option<Walk> {
    match last {
        None => Some(Walk { since: 0, afresh: now, asked: now, looking: true }),
        Some(walk) if walk.looking || now.duration_since(walk.asked) < PAUSE => None,
        Some(walk) if now.duration_since(walk.afresh) >= AFRESH => Some(Walk { since: 0, afresh: now, asked: now, looking: true }),
        Some(walk) => Some(Walk { asked: now, looking: true, ..walk }),
    }
}

static WALKS: LazyLock<Mutex<HashMap<PathBuf, Walk>>> = LazyLock::new(Mutex::default);

/// The look of one account, ended however it ends: with an answer, without one or cancelled.
struct Look(PathBuf);

impl Drop for Look {
    fn drop(&mut self) {
        if let Some(walk) = WALKS.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&self.0) {
            walk.looking = false;
        }
    }
}

/// Take in what the pages of this browser listed since the last look, and name everything known. No request to the site,
/// no tab; without the bridge it is what was known before.
pub(super) async fn refresh(config: &Config) -> Chats {
    let (Some(mcp), Some(browser)) = (config.bezbrowser.clone(), config.browser_id.as_deref()) else { return known(config) };
    let (key, now) = (file(config), Instant::now());
    let since = {
        let mut walks = WALKS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(walk) = next_walk(walks.get(&key).copied(), now) else { return known(config) };
        walks.insert(key.clone(), walk);
        walk.since
    };
    let look = Look(key);
    let Some((events, next)) = page::named_events(mcp, browser, "chats", since, RING_PAGE, RING_PAGES).await else { return known(config) };
    let (after, kept) = take_in(config, events.iter().flat_map(parse));
    if !kept {
        // The events are read again next time.
        return after;
    }
    if let Some(walk) = WALKS.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&look.0) {
        walk.since = next;
    }
    after
}

/// The same look behind an answer that cannot wait for it: an account whose runner is always at work is looked at all the same.
pub(super) fn refresh_behind(config: &Config) {
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        let config = config.clone();
        runtime.spawn(async move { refresh(&config).await });
    }
}

/// Pure: what a listing adds to the row of a seen chat.
pub(super) fn describe(config: &Config, mut row: Value, seen: &Seen) -> Value {
    // The account's own lists named it and herder did not create it: a person opened it,
    // unless it is a task a Dot's agents run.
    row["meta"]["startSign"] = json!(match (&seen.task, row["meta"]["sourceRoute"].as_str().is_some_and(|route| route.contains("/dots/"))) {
        (Some(_), _) => "dot_task",
        (None, true) => "dot",
        (None, false) => "client_chat",
    });
    if row.get("lastActivity").is_none()
        && let Some(at) = seen.at_ms.and_then(chrono::DateTime::from_timestamp_millis)
    {
        row["lastActivity"] = json!(at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
    }
    if let Some(task) = &seen.task {
        // The thread of a Dot: under it in the list, on its page. What the site says about it is not a turn of herder's.
        row["parentThreadId"] = json!(config.provider.public_route(&task.dot));
        row["meta"]["sourceRoute"] = json!(format!("{}{}", config.provider.origin(), dot_tasks::path(task)));
        row["meta"]["taskStatus"] = json!(task.status);
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "6b26a218-9318-83eb-be97-1b9b22e4ae43";
    const B: &str = "6b269f83-c9c8-83ed-9be5-7be28e3ad169";

    fn event(rows: Value) -> Value {
        json!({"name": "chats", "data": {"chats": rows}})
    }

    fn seen(title: Option<&str>, at_ms: Option<i64>) -> Seen {
        Seen { title: title.map(str::to_owned), at_ms, task: None }
    }

    /// A host with umask 002 hands out 0775 directories: a root an older listing made that way kept every draft of the
    /// account refused.
    #[test]
    fn a_draft_root_writable_by_others_is_closed_and_the_store_takes_it() {
        use crate::adapters::{browser::Provider, cdp::CdpTargetIdentity};
        let home = tempfile::tempdir().unwrap();
        let config = Config {
            provider: Provider::ChatGpt,
            identity: CdpTargetIdentity { node_id: "n".into(), instance_id: "i".into(), browser_context_id: "c".into(), target_id: "t".into() },
            endpoint: String::new(), scope: "a".repeat(64), origin_port: None, extension: None, browser_id: None,
            bezbrowser_namespace: None, bezbrowser_legacy_namespace: None, bezbrowser: None,
            home: home.path().into(), cwd: home.path().into(),
        };
        let root = drafts::root_in(home.path());
        let store = || drafts::DraftStore::new(home.path(), "chatgpt", &"a".repeat(64), "e", "n", "i", "c");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o775)).unwrap();
        assert_eq!(store().list().unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);

        save(&config, &Chats::new()).unwrap();
        assert_eq!(std::fs::metadata(&root).unwrap().permissions().mode() & 0o077, 0);
        assert!(store().list().is_ok(), "the draft store takes the root again");
        assert_eq!(std::fs::metadata(file(&config)).unwrap().permissions().mode() & 0o077, 0, "the listing of the chats is ours alone");
    }

    #[test]
    fn table_rows_of_an_event_become_chats() {
        let dot = format!("{}~{}", "a".repeat(64), "b".repeat(32));
        for (row, expected) in [
            (json!({"id": A, "title": " Чат ", "at": "2026-12-24T10:00:00Z"}), Some((A.to_owned(), seen(Some("Чат"), Some(1_798_106_400_000))))),
            (json!({"id": A, "title": null, "at": 1.5}), Some((A.to_owned(), seen(None, Some(1_500))))),
            (json!({"dot": dot, "title": "Точка"}), Some((format!("dot_{}_{}", "a".repeat(64), "b".repeat(32)), seen(Some("Точка"), None)))),
            (json!({"dot": format!("{A}~{}", "b".repeat(32))}), Some((format!("dot_{A}_{}", "b".repeat(32)), seen(None, None)))),
            (json!({"dot": "bad"}), None),
            (json!({"id": "../x"}), None),
            (json!({"id": format!("dottask_{}", "a".repeat(32))}), None),
            (json!(7), None),
        ] {
            assert_eq!(parse(&event(json!([row.clone()]))), expected.into_iter().collect::<Vec<_>>(), "{row}");
        }
        assert!(parse(&json!({"data": null})).is_empty());
    }

    #[test]
    fn table_when_the_ring_is_looked_at_and_from_where() {
        let start = Instant::now();
        let last = Walk { since: 7, afresh: start, asked: start, looking: false };
        let millisecond = Duration::from_millis(1);
        for (name, last, now, expected) in [
            ("first look", None, start, Some(Walk { since: 0, afresh: start, asked: start, looking: true })),
            ("too soon", Some(last), start + PAUSE - millisecond, None),
            ("goes on from the cursor", Some(last), start + PAUSE, Some(Walk { asked: start + PAUSE, looking: true, ..last })),
            ("the last look still goes on", Some(Walk { looking: true, ..last }), start + AFRESH, None),
            ("a restarted bridge is read from its start", Some(last), start + AFRESH, Some(Walk { since: 0, afresh: start + AFRESH, asked: start + AFRESH, looking: true })),
        ] {
            assert_eq!(next_walk(last, now), expected, "{name}");
        }
    }

    #[test]
    fn a_later_event_wins_and_a_chat_that_is_not_named_again_stays() {
        let events = [
            event(json!([{"id": A, "title": "old", "at": 1}, {"id": B, "title": "b", "at": 2}])),
            event(json!([{"id": A, "title": "new"}])),
        ];
        let chats = merge(Chats::new(), events.iter().flat_map(parse), 10);
        assert_eq!(chats, Chats::from([(A.into(), seen(Some("new"), Some(1_000))), (B.into(), seen(Some("b"), Some(2_000)))]));
    }

    #[test]
    fn a_full_store_lets_the_oldest_chat_go_and_keeps_the_dots() {
        let dot = format!("{}~{}", "a".repeat(64), "b".repeat(32));
        let events = [event(json!([{"dot": dot}, {"id": A, "at": 5}, {"id": B, "at": 9}]))];
        let left: Vec<_> = merge(Chats::new(), events.iter().flat_map(parse), 2).into_keys().collect();
        assert_eq!(left.len(), 2);
        assert!(!left.contains(&A.to_owned()), "{left:?}");
    }
}
