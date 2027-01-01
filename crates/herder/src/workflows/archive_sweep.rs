//! Rebuild ownership from durable dispatches. Only a changed, quiet session needs a history check.
use super::archive_policy::{ItemState, at_rest, chat_state, held_stays, item, listed_is_stale, owner_wrote, should_archive, wait_minutes};
use super::*;
use workflows_core::journal::JournalValue;
use crate::application::coordination::{channel::GoalState, channel_store::ChannelStore, worker_models};

pub(super) struct Sweep {
    next: u64,
    interval: u64,
    running: Option<tokio::task::JoinHandle<Cache>>,
}

#[derive(Default)]
pub(super) struct Cache {
    /// Runs changed before this moment are already in `children`.
    read_to: u64,
    children: BTreeMap<String, Child>,
    checked: BTreeMap<String, (String, i64)>,
    activity: BTreeMap<String, (i64, bool)>,
}

struct Child {
    dispatch: Value,
    over: bool,
    /// The ask of this chat got its answer.
    answered: bool,
    key: String,
    item: Option<(String, String)>,
}

impl Default for Sweep {
    fn default() -> Self {
        let interval = if cfg!(debug_assertions) && std::env::var_os("HERDER_TEST_FAST_ARCHIVE").is_some() {
            10_000
        } else {
            300_000
        };
        Self {
            next: unix_ms().saturating_add(interval),
            interval,
            running: None,
        }
    }
}

impl Sweep {
    pub(super) fn tick(&mut self, app: &Arc<WorkflowApplication>) {
        let now = unix_ms();
        if now < self.next || self.running.as_ref().is_some_and(|task| !task.is_finished()) {
            return;
        }
        self.next = now.saturating_add(self.interval);
        let previous = self.running.take();
        let app = app.clone();
        self.running = Some(tokio::spawn(async move {
            let mut cache = match previous {
                Some(task) => task.await.unwrap_or_default(),
                None => Cache::default(),
            };
            let Some(store) = ChannelStore::from_env() else {
                return cache;
            };
            let minutes = worker_models::file::read(&store).0.archive_after_minutes;
            if minutes == 0 {
                return Cache::default();
            }
            let reader = app.clone();
            let Ok(Ok(mut cache)) = tokio::task::spawn_blocking(move || {
                cache.load(&reader)?;
                if !cache.children.is_empty() {
                    cache.activity = activity(&reader).unwrap_or_default();
                }
                Ok::<_, std::io::Error>(cache)
            })
            .await
            else {
                return Cache::default();
            };
            cache.sweep(&app, &store, now, minutes).await;
            cache
        }));
    }
}

fn snapshot(job: &JobRecord) -> Option<&Value> {
    // A completed workflow's result is arbitrary guest output. Only engine snapshots own sessions.
    let live = || job.result.as_ref().filter(|result| result["dispatch"].is_object());
    let saved = match job.state {
        JobState::Interrupted => live().or(job.metadata.as_ref()),
        _ if job.state.terminal() => job.metadata.as_ref(),
        _ => live(),
    }?;
    saved["dispatch"].is_object().then_some(saved)
}

/// Whether the saved journal entry of an ask holds an answer, in any of its saved shapes.
fn said_ok(entry: &Value) -> bool {
    <JournalValue as serde::Deserialize>::deserialize(entry).is_ok_and(|said| said.is_ok())
}

impl Cache {
    /// Reads the runs changed since the last load, also those that already moved to the history.
    pub(super) fn load(&mut self, app: &WorkflowApplication) -> std::io::Result<()> {
        let started = unix_ms();
        let since = self.read_to.saturating_sub(60_000);
        for job in app.jobs.newest_in_time(
            Newest::Updated,
            usize::MAX,
            |_, updated| updated >= since,
            true,
            |job: &JobRecord| job.kind == "workflow" && app.owns_job(job) && snapshot(job).is_some(),
        )? {
            self.record(app, &job);
        }
        self.read_to = started;
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn knows(&self, session: &str) -> bool {
        self.children.contains_key(session)
    }

    pub(super) fn record(&mut self, app: &WorkflowApplication, job: &JobRecord) {
        if job.kind != "workflow" || !app.owns_job(job) {
            return;
        }
        let Some(saved) = snapshot(job) else { return };
        let Some(rows) = saved["dispatch"].as_object() else {
            return;
        };
        let ended = job.state.terminal();
        for (key, d) in rows {
            let Some(session) = d["session_ref"].as_str() else {
                continue;
            };
            if d["created_child"] != true {
                continue;
            }
            let started = d["dispatched_at"].as_u64();
            if self
                .children
                .get(session)
                .is_some_and(|old| old.dispatch["dispatched_at"].as_u64() > started)
            {
                continue;
            }
            let over = ended || saved["journal"].get(key).is_some_and(|said| !said.is_null());
            let answered = said_ok(&saved["journal"][key]);
            let ask = format!("{}:{key}", job.id);
            // The same ask went on in another chat, for example with the next model.
            for (other, child) in &mut self.children {
                child.over |= child.key == ask && other != session;
            }
            let item = serde_json::from_value(d["hand_out_item"].clone())
                .ok()
                .or_else(|| self.children.get(session)?.item.clone());
            let mut dispatch = json!({});
            for field in [
                "created_child",
                "session_ref",
                "child_instance",
                "remote",
                "harness",
                "dispatched_at",
                "last_message_id",
                "turn_id",
                "hand_out_item",
            ] {
                if let Some(value) = d.get(field) {
                    dispatch[field] = value.clone();
                }
            }
            self.children.insert(
                session.to_owned(),
                Child {
                    dispatch,
                    over,
                    answered,
                    item,
                    key: ask,
                },
            );
        }
    }

    pub(super) async fn sweep(&mut self, app: &WorkflowApplication, store: &ChannelStore, now: u64, minutes: u64) {
        let Some(host) = &app.host else { return };
        let mut groups = BTreeMap::new();
        let mut topics = BTreeMap::new();
        let mut archived = 0usize;
        let mut skipped = BTreeMap::<&'static str, usize>::new();
        for (session, child) in &self.children {
            let d = &child.dispatch;
            let (revision, archived) = self.activity.get(session).copied().unwrap_or_default();
            if archived
                || self
                    .checked
                    .get(session)
                    .is_some_and(|(key, at)| key == &child.key && *at == revision)
            {
                continue;
            }
            let legacy = child.item.is_none() && d.get("hand_out_item").is_none();
            if !legacy && !should_archive(state_of(store, child, &mut topics), 0, false, false, now, minutes) {
                continue;
            }
            let Some(instance) = d["child_instance"].as_str() else {
                continue;
            };
            groups
                .entry((d["remote"] == true, instance.to_owned()))
                .or_insert_with(std::collections::BTreeSet::new)
                .insert(session.clone());
        }
        for ((remote, instance), mut sessions) in groups {
            let Some(port) = (if remote { FLEET.get() } else { host.reads.get() }) else {
                continue;
            };
            let harness = port.instance_harness(&instance);
            if harness
                .as_deref()
                .is_some_and(|id| !manifest::caps(id).idle_session_costs)
            {
                continue;
            }
            let mut cursor = None::<String>;
            loop {
                let mut list = autopilot::list_request(&instance, cursor.as_deref());
                if let catalog::Request::Sessions(catalog::Sessions::List { panel_snapshot, .. }) = &mut list {
                    *panel_snapshot = true;
                }
                let result = port.call(&host.identity, list).await;
                let page = autopilot::answer_of(result.as_ref());
                if result.is_some_and(|r| r.is_error == Some(true)) || page["code"].is_string() {
                    break;
                }
                let Some(rows) = page["sessions"].as_array().filter(|rows| !rows.is_empty()) else {
                    break;
                };
                for row in rows {
                    let Some(session) = row["session_ref"].as_str() else {
                        continue;
                    };
                    if !sessions.contains(session) {
                        continue;
                    }
                    let Some(child) = self.children.get_mut(session) else {
                        continue;
                    };
                    // Older dispatches predate the item link; only their history says whose they are.
                    let legacy = child.item.is_none() && child.dispatch.get("hand_out_item").is_none();
                    let one_answer = !legacy && child.item.is_none();
                    let held = row["human_stop"]["held"] == true;
                    // A spent chat that its run stopped is over like an answered one.
                    let finished = child.answered || (held && one_answer && child.over);
                    let by_record = !legacy && listed_is_stale(&row["status"], finished);
                    let wait = wait_minutes(ItemState::NotHandedOut, minutes);
                    let Some(moved) = (if by_record {
                        Some(record_activity(row, &child.dispatch))
                    } else {
                        due_activity(row, now, wait)
                    }) else {
                        continue;
                    };
                    sessions.remove(session);
                    if held_stays(held, child.over, one_answer) {
                        *skipped.entry("human_stop").or_default() += 1;
                        continue;
                    }
                    if row["needsPermission"] == true {
                        *skipped.entry("needs_permission").or_default() += 1;
                        continue;
                    }
                    let d = &child.dispatch;
                    let caps = manifest::caps(harness.as_deref().or(d["harness"].as_str()).unwrap_or_default());
                    let Some(request) = ask_target::archive_child(d, caps, &format!("{}:{moved}", child.key)) else {
                        *skipped.entry("unsupported").or_default() += 1;
                        continue;
                    };
                    let state = if legacy {
                        ItemState::NotHandedOut
                    } else {
                        state_of(store, child, &mut topics)
                    };
                    let busy = !by_record && !at_rest(&row["status"]);
                    if !should_archive(state, moved, busy, false, now, minutes) {
                        *skipped.entry("active").or_default() += 1;
                        continue;
                    }
                    let last = if by_record {
                        // The status says nothing, but words the owner added still keep the chat.
                        let read = autopilot::read_archive_session(port.as_ref(), &host.identity, session).await;
                        let messages = read.as_ref().and_then(|(_, history)| history["messages"].as_array());
                        if messages.is_some_and(|rows| owner_added(app, session, &child.dispatch, rows)) {
                            *skipped.entry("owner_input").or_default() += 1;
                            continue;
                        }
                        moved
                    } else {
                        match quiet_history(app, port.as_ref(), &host.identity, session, child, moved).await {
                            Ok(last) => last,
                            // The answer is on record: a history nobody can read hides nothing that is waited for.
                            Err("incomplete_history" | "empty_history") if finished && !legacy => moved,
                            Err(why) => {
                                *skipped.entry(why).or_default() += 1;
                                continue;
                            }
                        }
                    };
                    // The per-sweep cache predates the history reads.
                    if !should_archive(state_of(store, child, &mut Topics::new()), last, false, false, now, minutes) {
                        *skipped.entry("item_or_activity_changed").or_default() += 1;
                        continue;
                    } else if port
                        .call(&host.identity, request)
                        .await
                        .is_some_and(|r| r.is_error != Some(true))
                    {
                        archived += 1;
                    } else {
                        *skipped.entry("archive_failed").or_default() += 1;
                        continue;
                    }
                    let revision = self.activity.get(session).copied().unwrap_or_default().0;
                    self.checked.insert(session.to_owned(), (child.key.clone(), revision));
                }
                let Some(next) = page["next_cursor"]
                    .as_str()
                    .filter(|s| !s.is_empty() && Some(*s) != cursor.as_deref())
                else {
                    break;
                };
                cursor = Some(next.to_owned());
            }
        }
        let due = archived + skipped.values().sum::<usize>();
        if due > 0 {
            eprintln!("archive_sweep due={due} archived={archived} skipped={skipped:?}");
        }
    }
}

type Topics = BTreeMap<String, Option<crate::application::coordination::channel::Channel>>;

/// Reads the history of a resting chat: when it last moved, or why it stays.
async fn quiet_history(
    app: &WorkflowApplication,
    port: &dyn crate::mcp::transport::ApplicationPort,
    identity: &crate::auth::identity::ConnectionIdentity,
    session: &str,
    child: &mut Child,
    moved: u64,
) -> Result<u64, &'static str> {
    let legacy = child.item.is_none() && child.dispatch.get("hand_out_item").is_none();
    let (status, history) = autopilot::read_archive_session(port, identity, session)
        .await
        .ok_or("incomplete_history")?;
    if status["lastActivityAt"] != moved || !at_rest(&status["status"]) {
        return Err("status_changed");
    }
    let messages = history["messages"].as_array().filter(|rows| !rows.is_empty()).ok_or("empty_history")?;
    if legacy {
        child.item = messages
            .iter()
            .filter(|m| m["role"] == "user")
            .find_map(|m| m["text"].as_str()?.lines().find_map(item))
            .map(|(t, i)| (t.to_owned(), i.to_owned()));
        if child.item.is_none() && !child.over {
            return Err("unanswered");
        }
    }
    if owner_added(app, session, &child.dispatch, messages) {
        return Err("owner_input");
    }
    Ok(messages
        .iter()
        .flat_map(|m| [autopilot::row_time_ms(m), m["completed"].as_f64()])
        .flatten()
        .map(|ms| ms as u64)
        .fold(moved, u64::max))
}

/// Whether the owner wrote into the chat after its answer: a message that herder did not deliver.
fn owner_added(app: &WorkflowApplication, session: &str, dispatch: &Value, messages: &[Value]) -> bool {
    let mut delivered = receipts(app, session);
    if let Some(turn) = dispatch["turn_id"].as_str() {
        delivered.push(turn.to_owned());
    }
    owner_wrote(messages, dispatch["last_message_id"].as_str(), &delivered)
}

/// When a chat last moved by what is known without its status: when it was asked, or a later listed activity.
fn record_activity(row: &Value, dispatch: &Value) -> u64 {
    let listed = row["lastActivity"].as_str().and_then(autopilot::last_activity_ms);
    listed.into_iter().chain(dispatch["dispatched_at"].as_u64()).max().unwrap_or_default()
}

fn due_activity(row: &Value, now: u64, minutes: u64) -> Option<u64> {
    let moved = autopilot::last_activity_ms(row["lastActivity"].as_str()?)?;
    (matches!(row["status"].as_str(), Some(status) if status != "unknown")
        && now.saturating_sub(moved) >= minutes.saturating_mul(60_000))
    .then_some(moved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_chat_last_moved_at_its_ask_or_its_later_listed_activity() {
        for (listed, asked, moved) in [
            (json!(null), json!(5_000), 5_000),
            (json!("not a time"), json!(5_000), 5_000),
            (json!("1970-01-01T00:00:09Z"), json!(5_000), 9_000),
            (json!("1970-01-01T00:00:01Z"), json!(5_000), 5_000),
            (json!("1970-01-01T00:00:09Z"), json!(null), 9_000),
            (json!(null), json!(null), 0),
        ] {
            let (row, dispatch) = (json!({"lastActivity": listed}), json!({"dispatched_at": asked}));
            assert_eq!(record_activity(&row, &dispatch), moved, "{row} {dispatch}");
        }
    }

    #[test]
    fn due_requires_native_status_and_old_activity() {
        let mut row = json!({"status":"idle","lastActivity":"1970-01-01T00:00:01Z"});
        assert_eq!(due_activity(&row, 61_000, 1), Some(1000));
        assert_eq!(due_activity(&row, 60_999, 1), None);
        row["status"] = json!("unknown");
        assert_eq!(due_activity(&row, 61_000, 1), None);
        assert_eq!(due_activity(&json!({"status":"idle"}), 61_000, 1), None);
    }

    #[test]
    fn an_answer_is_read_from_every_saved_journal_shape() {
        for (entry, answered) in [
            (json!({"settlement": {"order": 1, "result": {"ok": true, "value": "kind", "rev": 2, "issued_rev": 1}}}), true),
            (json!({"ok": true, "value": null}), true),
            (json!({"settlement": {"order": 1, "result": {"ok": false, "error": "refused", "rev": 2, "issued_rev": 1}}}), false),
            (Value::Null, false),
        ] {
            assert_eq!(said_ok(&entry), answered, "{entry}");
        }
    }
}

fn state_of(store: &ChannelStore, child: &Child, topics: &mut Topics) -> ItemState {
    let state = child.item.as_ref().map(|(topic, id)| {
        let channel = topics
            .entry(topic.clone())
            .or_insert_with(|| store.topic_path(topic).and_then(|p| store.read(&p).ok()));
        match channel
            .as_ref()
            .and_then(|c| c.tasks.get(&id.to_lowercase()))
            .map(|task| task.goal.state)
        {
            Some(GoalState::Done) => ItemState::Done,
            Some(GoalState::Cancelled) => ItemState::Cancelled,
            Some(GoalState::Blocked) => ItemState::Blocked,
            Some(_) => ItemState::Active,
            None => ItemState::Failed,
        }
    });
    chat_state(state, child.over)
}

// A confirmed delivery after an archive makes the session eligible again, even across restarts.
fn activity(app: &WorkflowApplication) -> rusqlite::Result<BTreeMap<String, (i64, bool)>> {
    let Some(path) = &app.session_db else {
        return Ok(BTreeMap::new());
    };
    let db = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut q = db.prepare(
        "WITH latest AS (SELECT target, MAX(rowid) AS revision FROM intents WHERE state='confirmed' GROUP BY target)
         SELECT l.target, l.revision, CASE WHEN json_valid(t.result_json)
           THEN json_extract(t.result_json, '$.archived') IS 1 ELSE 0 END
         FROM latest l JOIN intents i ON i.rowid=l.revision JOIN tasks t ON t.task_id=i.task_id",
    )?;
    q.query_map([], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?))))?
        .collect()
}

fn receipts(app: &WorkflowApplication, session: &str) -> Vec<String> {
    let Some(path) = &app.session_db else { return vec![] };
    let Ok(db) = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return vec![];
    };
    let Ok(mut q) = db.prepare("SELECT json_extract(native_receipt,'$.native_id') FROM intents WHERE target=?1 AND state='confirmed' AND json_valid(native_receipt)") else { return vec![] };
    q.query_map([session], |row| row.get::<_, String>(0))
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
}
