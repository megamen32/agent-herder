//! An hourly, read-only pass over the configured Claude Web accounts.
use super::{API, ERROR, Web, existing_login, web_dirs};
use crate::{
    adapters::{ahap_dispatch::Fault, claude::channels::session_id},
    application::{
        account_use::web::{
            Account, FILE, HOUR_MS, State, Thread, WEEK_MS, Week, due, notice, project_id,
        },
        coordination::channel_store::ChannelStore,
    },
};
use futures_util::{StreamExt, stream};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

const PAGES: usize = 240;
const PER_PAGE: Duration = Duration::from_secs(30);
const PER_ACCOUNT: Duration = Duration::from_secs(25 * 60);

pub(crate) fn spawn_usage(state_dir: PathBuf) {
    // Use only profiles explicitly configured for Claude Web. Do not look
    // for credentials in any other home or ask the CLI to refresh them.
    let dirs = web_dirs(
        std::env::var("HERDER_CLAUDE_WEB_CONFIG_DIRS")
            .ok()
            .as_deref(),
        std::env::var("HERDER_CLAUDE_WEB_CONFIG_DIR")
            .ok()
            .as_deref(),
    );
    let profiles = profiles(dirs);
    if profiles.is_empty() {
        return;
    }
    tokio::spawn(async move {
        loop {
            let delay = match run(&state_dir, &profiles).await {
                Ok(attempted) => attempted.map_or(60_000, |at| {
                    (at + HOUR_MS - chrono::Utc::now().timestamp_millis()).max(1_000)
                }),
                Err(_) => {
                    crate::qlog!("Claude Web usage: snapshot or report receipt unavailable");
                    60_000
                }
            };
            tokio::time::sleep(Duration::from_millis(delay as u64)).await;
        }
    });
}

fn profiles(dirs: Vec<PathBuf>) -> BTreeMap<String, PathBuf> {
    let mut profiles = BTreeMap::new();
    let mut ambiguous = BTreeSet::new();
    for dir in dirs {
        if let Some(name) = dir
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_owned)
            && profiles.insert(name.clone(), dir).is_some()
        {
            ambiguous.insert(name);
        }
    }
    profiles.retain(|name, _| !ambiguous.contains(name));
    profiles
}

fn private_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

fn publish(path: &Path, state: &State) -> io::Result<()> {
    // Only the lease holder uses this temporary file; it may be left behind
    // by a crash. Both the temporary file and the published copy are private.
    let tmp = path.with_extension("tmp");
    let mut file = private_file(&tmp)?;
    file.set_len(0)?;
    crate::json_file::to_writer(&mut file, state)?;
    file.sync_all()?;
    fs::rename(tmp, path)?;
    File::open(
        path.parent()
            .ok_or_else(|| io::Error::other("missing parent"))?,
    )?
    .sync_all()
}

async fn run(state_dir: &Path, profiles: &BTreeMap<String, PathBuf>) -> io::Result<Option<i64>> {
    fs::create_dir_all(state_dir)?;
    let lease = private_file(&state_dir.join("claude-web-usage.lock"))?;
    match lease.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(None),
        Err(fs::TryLockError::Error(err)) => return Err(err),
    }
    let path = state_dir.join(FILE);
    let mut state: State = match File::open(&path) {
        Ok(file) => serde_json::from_reader(io::BufReader::new(file))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => State::default(),
        Err(e) => return Err(e),
    };
    let now = chrono::Utc::now().timestamp_millis();
    let store = ChannelStore::from_env();
    if let Some(store) = &store
        && flush(store, &path, &mut state, now).is_err()
    {
        crate::qlog!("Claude Web usage: pending report receipt unavailable");
    }
    if !due(state.attempted, now) {
        // Retry pending delivery without opening another provider scan.
        return Ok(state.attempted.filter(|_| state.pending.is_none()));
    }
    state.attempted = Some(now);
    state
        .accounts
        .retain(|profile, _| profiles.contains_key(profile));
    for name in profiles.keys() {
        state
            .accounts
            .entry(name.clone())
            .or_insert_with(|| Account {
                inventory_unavailable: true,
                ..Account::default()
            });
    }
    // Reserve the hour before any network call. Losing this process neither
    // advances a session cursor nor immediately starts another remote scan.
    publish(&path, &state)?;
    for (profile, dir) in profiles {
        let started = chrono::Utc::now().timestamp_millis();
        let account = state.accounts.entry(profile.clone()).or_default();
        if !due(account.attempted, started) {
            continue;
        }
        account.attempted = Some(started);
        account.inventory_unavailable = true;
        publish(&path, &state)?;
        let account = state
            .accounts
            .get_mut(profile)
            .ok_or_else(|| io::Error::other("missing profile"))?;
        if !matches!(
            tokio::time::timeout(PER_ACCOUNT, scan(dir, account, started - 1)).await,
            Ok(Ok(()))
        ) {
            account.inventory_unavailable = true;
        }
        publish(&path, &state)?;
    }
    let post_at = chrono::Utc::now().timestamp_millis();
    if let Some(store) = &store
        && state.pending.is_none()
        && due(state.reported, post_at)
        && let Some(pick) = notice::prepare(store, &state, post_at)?
    {
        state.pending = Some(pick);
        publish(&path, &state)?;
        flush(store, &path, &mut state, post_at)?;
    }
    Ok(state.attempted.filter(|_| state.pending.is_none()))
}

fn flush(store: &ChannelStore, path: &Path, state: &mut State, now: i64) -> io::Result<()> {
    if let Some(pick) = &state.pending {
        match notice::send(store, pick, now)? {
            notice::Delivery::Delivered => state.reported = Some(now),
            notice::Delivery::Retry => return Ok(()),
            notice::Delivery::Expired => {} // A stale report must not block later reports.
        }
        state.pending = None;
        publish(path, state)?;
    }
    Ok(())
}

async fn scan(dir: &Path, account: &mut Account, to: i64) -> Result<(), Fault> {
    let web = existing_login(API, dir).await?;
    if let Ok(Some(week)) = tokio::time::timeout(PER_PAGE, weekly(&web)).await {
        account.week = Some(week);
    }
    let joined = tokio::time::timeout(PER_PAGE, web.joined())
        .await
        .map_err(|_| ERROR)??;
    let projects: BTreeMap<_, _> = joined
        .iter()
        .filter_map(|row| Some((project_id(row)?, row)))
        .collect();
    account
        .threads
        .retain(|_, t| projects.contains_key(t.project.as_str()));
    let mut candidates = BTreeMap::new();
    let mut unread_projects = 0;
    for (id, project) in projects {
        let threads = tokio::time::timeout(PER_PAGE, web.threads(id)).await;
        let threads = match &threads {
            Ok(Ok(rows)) => {
                let found = sessions(project, rows);
                // Withdraw stale or newly restricted session references.
                account
                    .threads
                    .retain(|session, t| t.project != id || found.contains(session));
                found
            }
            _ => {
                unread_projects += 1;
                // Unconfirmed thread membership is not permission to read.
                sessions(project, &[])
            }
        };
        for s in threads {
            candidates.entry(s).or_insert(id);
        }
    }
    let retained = to - WEEK_MS;
    account.unread_projects = unread_projects;
    account.inventory_unavailable = false;
    account.unread_sessions = candidates.len();
    let mut reads = stream::iter(
        candidates
            .into_iter()
            .map(|(id, project)| {
                let web = &web;
                let mut thread = account
                    .threads
                    .get(&id)
                    .cloned()
                    .unwrap_or_else(|| Thread::new(project.to_owned(), retained));
                project.clone_into(&mut thread.project);
                async move {
                    let scanned = tail(web, &id, &thread, retained, to).await;
                    (id, scanned)
                }
            })
            .collect::<Vec<_>>(),
    )
    .buffer_unordered(4);
    while let Some((id, scanned)) = reads.next().await {
        if let Ok(thread) = scanned {
            account.unread_sessions -= 1;
            account.threads.insert(id, thread);
        }
    }
    for thread in account.threads.values_mut() {
        thread.prune(retained);
    }
    Ok(())
}

fn sessions(project: &Value, rows: &[Value]) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    ids.extend(session_id(&project["channel_session_id"]));
    for thread in rows {
        if restricted(thread) {
            continue;
        }
        ids.extend(
            thread["bound_sessions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|s| !restricted(s))
                .filter_map(|s| session_id(&s["id"])),
        );
    }
    ids
}

fn restricted(row: &Value) -> bool {
    (!row["device_protected"].is_null() && row["device_protected"] != false)
        || !row["device_protected_at"].is_null()
}

fn next_cursor(page: &Value) -> Result<Option<String>, Fault> {
    match &page["next_cursor"] {
        Value::Null => Ok(None),
        Value::String(cursor) => Ok((!cursor.is_empty()).then(|| cursor.clone())),
        Value::Number(cursor) => Ok(Some(cursor.to_string())),
        _ => Err(ERROR),
    }
}

async fn tail(web: &Web, id: &str, old: &Thread, retained: i64, to: i64) -> Result<Thread, Fault> {
    let path = format!(
        "../code/sessions/{}/events",
        id.replacen("session_", "cse_", 1)
    );
    let mut thread = old.clone();
    let from = thread.lower(retained);
    let mut cursor: Option<String> = None;
    for _ in 0..PAGES {
        let mut query = vec![("limit", "100"), ("sort_order", "desc")];
        if let Some(cursor) = &cursor {
            query.push(("cursor", cursor));
        }
        let page = tokio::time::timeout(PER_PAGE, web.fetch(&path, &query, false))
            .await
            .map_err(|_| ERROR)??;
        let rows = page["data"].as_array().ok_or(ERROR)?;
        let older = thread.read_page(rows, from, to).map_err(|_| ERROR)?;
        let next = next_cursor(&page)?;
        if older || next.is_none() {
            thread.through = Some(to);
            return Ok(thread);
        }
        if next == cursor || rows.is_empty() {
            return Err(ERROR);
        }
        cursor = next;
    }
    Err(ERROR)
}

async fn weekly(web: &Web) -> Option<Week> {
    let reading = crate::adapters::limit_resets::claude_oauth_week(&web.client, &web.token).await?;
    Week::from_oauth(&reading, chrono::Utc::now().timestamp_millis())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pending_usage_report_survives_rejection_until_delivery() {
        let dir = tempfile::tempdir().unwrap();
        let store = ChannelStore::new(dir.path());
        let topic = store.topic_path("usage-test").unwrap();
        fs::create_dir_all(topic.parent().unwrap()).unwrap();
        let bind = |session: &str, at: i64| {
            let join = json!({"type":"join", "from":"lead", "session":session});
            let role = json!({
                "type":"address", "from":"owner", "name":"coordinator",
                "kind":"role", "holder":"lead", "untilMs":at + 100_000, "atMs":at
            });
            fs::write(&topic, format!("{join}\n{role}\n")).unwrap();
        };

        let now = 1_798_621_200_000;
        let mut state: State = serde_json::from_value(json!({
            "pending": {
                "topic":"usage-test", "recipient":"lead",
                "session":"claude-web:chan_ABC", "at":now
            },
            "accounts": {}
        }))
        .unwrap();
        let path = dir.path().join(FILE);
        publish(&path, &state).unwrap();
        let pending = fs::read(&path).unwrap();

        bind("chan_DEF", now);
        flush(&store, &path, &mut state, now).unwrap();
        assert!(
            state.pending.is_some(),
            "a rejected send must remain pending"
        );
        assert_eq!(state.reported, None);
        assert_eq!(fs::read(&path).unwrap(), pending);
        assert!(store.read(&topic).unwrap().posts.is_empty());

        // The same binding can retry while the observation is still fresh.
        let retry = now + 60_000;
        bind("chan_ABC", retry);
        let mut state: State = serde_json::from_slice(&pending).unwrap();
        flush(&store, &path, &mut state, retry).unwrap();
        assert!(state.pending.is_none());
        assert_eq!(state.reported, Some(retry));
        assert_eq!(store.read(&topic).unwrap().posts.len(), 1);
        let saved: State = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert!(saved.pending.is_none());
        assert_eq!(saved.reported, Some(retry));

        // Replay the original pending record as if the process had stopped
        // after appending the post but before saving the receipt.
        let mut state: State = serde_json::from_slice(&pending).unwrap();
        flush(&store, &path, &mut state, retry + HOUR_MS).unwrap();
        assert!(state.pending.is_none());
        assert_eq!(state.reported, Some(retry + HOUR_MS));
        assert_eq!(store.read(&topic).unwrap().posts.len(), 1);
    }

    #[test]
    fn expired_usage_report_is_not_marked_delivered() {
        let dir = tempfile::tempdir().unwrap();
        let store = ChannelStore::new(dir.path());
        let topic = store.topic_path("usage-test").unwrap();
        fs::create_dir_all(topic.parent().unwrap()).unwrap();
        let now = 1_798_621_200_000;
        let expired_at = now + HOUR_MS;
        let reported = now - HOUR_MS;
        // Even if the original coordinator returns, the old observation
        // must not be sent after expiry or block the next report.
        let join = json!({"type":"join", "from":"lead", "session":"chan_ABC"});
        let role = json!({
            "type":"address", "from":"owner", "name":"coordinator",
            "kind":"role", "holder":"lead", "untilMs":expired_at + 100_000,
            "atMs":expired_at
        });
        fs::write(&topic, format!("{join}\n{role}\n")).unwrap();
        let path = dir.path().join(FILE);
        let mut state: State = serde_json::from_value(json!({
            "pending": {
                "topic":"usage-test", "recipient":"lead",
                "session":"claude-web:chan_ABC", "at":now
            },
            "reported": reported,
            "accounts": {}
        }))
        .unwrap();
        publish(&path, &state).unwrap();
        flush(&store, &path, &mut state, expired_at).unwrap();
        assert!(state.pending.is_none());
        assert_eq!(state.reported, Some(reported));
        assert!(store.read(&topic).unwrap().posts.is_empty());
        let saved: State = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert!(saved.pending.is_none());
        assert_eq!(saved.reported, Some(reported));
    }

    #[test]
    fn only_session_identifiers_in_unrestricted_rows_are_selected() {
        let project = json!({"channel_session_id":"cse_ABC"});
        let rows = [
            json!({"bound_sessions":[{"id":"cse_DEF"},{"id":"session_DEF"},{"id":"cse_bad","device_protected":true}]}),
            json!({"device_protected":true,"bound_sessions":[{"id":"cse_other"}]}),
            json!({"bound_sessions":[{"id":"../../other"},{"id":"session_unread","device_protected_at":"now"}]}),
        ];
        assert_eq!(
            sessions(&project, &rows),
            ["session_ABC".to_owned(), "session_DEF".to_owned()].into()
        );
    }

    #[test]
    fn duplicate_profile_labels_are_not_combined() {
        let dirs = ["/one/shared", "/two/shared", "/two/only"].map(PathBuf::from);
        assert_eq!(
            profiles(dirs.into()),
            BTreeMap::from([("only".to_owned(), "/two/only".into())])
        );
    }

    #[test]
    fn supports_both_cursor_encodings_and_rejects_malformed_pages() {
        for (page, expected) in [
            (json!({"next_cursor":12}), Some("12")),
            (json!({"next_cursor":"opaque"}), Some("opaque")),
            (json!({"next_cursor":null}), None),
            (json!({"next_cursor":""}), None),
        ] {
            assert_eq!(next_cursor(&page).unwrap().as_deref(), expected);
        }
        assert!(next_cursor(&json!({"next_cursor":true})).is_err());
    }
}
