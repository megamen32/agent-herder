//! Rebuild ownership from durable dispatches. Only a changed, quiet session needs a history check.
use super::archive_policy::{ItemState, item, owner_wrote, should_archive};
use super::*;
use crate::application::coordination::{channel::GoalState, channel_store::ChannelStore, worker_models};

pub(super) struct Sweep {
    next: u64,
    interval: u64,
    running: Option<tokio::task::JoinHandle<Cache>>,
}

#[derive(Default)]
struct Cache {
    loaded: bool,
    children: BTreeMap<String, Child>,
    checked: BTreeMap<String, (String, i64)>,
    activity: BTreeMap<String, (i64, bool)>,
}

struct Child {
    dispatch: Value,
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
                if !cache.loaded {
                    for job in reader.jobs.newest(Newest::Updated, usize::MAX, |job| {
                        job.kind == "workflow" && reader.owns_job(job) && snapshot(job).is_some()
                    })? {
                        cache.record(&reader, &job);
                    }
                    cache.loaded = true;
                } else {
                    for job in reader.jobs.live()? {
                        cache.record(&reader, &job);
                    }
                }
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
    let saved = if job.state.terminal() {
        job.metadata.as_ref()
    } else {
        job.result.as_ref()
    }?;
    saved["dispatch"].is_object().then_some(saved)
}

impl Cache {
    fn record(&mut self, app: &WorkflowApplication, job: &JobRecord) {
        if job.kind != "workflow" || !app.owns_job(job) {
            return;
        }
        let Some(saved) = snapshot(job) else { return };
        let Some(rows) = saved["dispatch"].as_object() else {
            return;
        };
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
            let answered =
                serde_json::from_value::<JournalValue>(saved["journal"][key].clone()).is_ok_and(|v| v.is_ok());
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
                    answered,
                    item,
                    key: format!("{}:{key}", job.id),
                },
            );
        }
    }

    async fn sweep(&mut self, app: &WorkflowApplication, store: &ChannelStore, now: u64, minutes: u64) {
        let Some(host) = &app.host else { return };
        let mut groups = BTreeMap::new();
        let mut topics = BTreeMap::new();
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
        for ((remote, instance), sessions) in groups {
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
                let page = autopilot::answer_of(port.call(&host.identity, list).await.as_ref());
                if page["native_coverage_complete"] == false {
                    break;
                }
                for row in page["sessions"].as_array().into_iter().flatten() {
                    let Some(session) = row["session_ref"].as_str() else {
                        continue;
                    };
                    let Some(moved) = row["lastActivity"].as_str().and_then(autopilot::last_activity_ms) else {
                        continue;
                    };
                    if !sessions.contains(session)
                        || row["human_stop"]["held"] == true
                        || row["needsPermission"] == true
                    {
                        continue;
                    }
                    let Some(child) = self.children.get_mut(session) else {
                        continue;
                    };
                    let d = &child.dispatch;
                    let caps = manifest::caps(harness.as_deref().or(d["harness"].as_str()).unwrap_or_default());
                    let Some(request) = ask_target::archive_child(d, caps, &format!("{}:{moved}", child.key)) else {
                        continue;
                    };
                    // Older dispatches predate the item link. Inspect their original prompt once,
                    // including when no answer ever reached the journal.
                    let legacy = child.item.is_none() && d.get("hand_out_item").is_none();
                    let state = if legacy {
                        ItemState::NotHandedOut
                    } else {
                        state_of(store, child, &mut topics)
                    };
                    if !should_archive(state, moved, row["status"] != "idle", false, now, minutes) {
                        continue;
                    }
                    let (status, history) =
                        autopilot::read_session(port.as_ref(), &host.identity, session, &[], 0).await;
                    if status["lastActivityAt"] != moved
                        || status["status"] != "idle"
                        || history["page"]["next_cursor"].is_string()
                        || history["page"]["complete"] == false
                    {
                        continue;
                    }
                    let Some(messages) = history["page"]["messages"].as_array().filter(|rows| !rows.is_empty()) else {
                        continue;
                    };
                    if legacy {
                        child.item = messages
                            .iter()
                            .filter(|m| m["role"] == "user")
                            .find_map(|m| m["text"].as_str()?.lines().find_map(item))
                            .map(|(t, i)| (t.to_owned(), i.to_owned()));
                        if child.item.is_none() && !child.answered {
                            continue;
                        }
                    }
                    let mut delivered = receipts(app, session);
                    if let Some(turn) = d["turn_id"].as_str() {
                        delivered.push(turn.to_owned());
                    }
                    let owner = owner_wrote(messages, d["last_message_id"].as_str(), &delivered);
                    let last = messages
                        .iter()
                        .flat_map(|m| [autopilot::row_time_ms(m), m["completed"].as_f64()])
                        .flatten()
                        .map(|ms| ms as u64)
                        .fold(moved, u64::max);
                    if owner
                        || (should_archive(state_of(store, child, &mut topics), last, false, owner, now, minutes)
                            && port
                                .call(&host.identity, request)
                                .await
                                .is_some_and(|r| r.is_error != Some(true)))
                    {
                        let revision = self.activity.get(session).copied().unwrap_or_default().0;
                        self.checked.insert(session.to_owned(), (child.key.clone(), revision));
                    }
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
    }
}

type Topics = BTreeMap<String, Option<crate::application::coordination::channel::Channel>>;

fn state_of(store: &ChannelStore, child: &Child, topics: &mut Topics) -> ItemState {
    let Some((topic, id)) = &child.item else {
        return if child.answered {
            ItemState::NotHandedOut
        } else {
            ItemState::AwaitingAnswer
        };
    };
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
