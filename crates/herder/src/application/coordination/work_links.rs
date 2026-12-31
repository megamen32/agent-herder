//! One read of the work graph: the channel replay supplies item links and
//! paths, the existing hand-out journal supplies session edges. No edge is
//! stored here, and a spawned but unconfirmed child is not a worker.
use super::{
    channel::{
        scoped_plan::{key_of, Plan},
        task_key, Channel, GoalState, Task,
    },
    channel_store::ChannelStore,
    goal_brief,
    model_results::{starts_of, Dispatch, End, Said, WorkRole},
    model_results_read, plan_read,
};
use crate::application::automation_jobs::{JobRecord, JobRegistry};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

type Resolve<'a> = &'a dyn Fn(&str) -> Option<(String, String)>;

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct Session {
    harness: String,
    session_id: String,
    label: String,
    session_ref: String,
    role: Option<WorkRole>,
    current: bool,
}

fn session(
    d: &Dispatch,
    task: &Task,
    role: Option<WorkRole>,
    resolve: Resolve<'_>,
) -> Option<Session> {
    let proof = d.work.as_ref()?;
    let (harness, session_id) = resolve(&proof.session_ref)?;
    if harness.is_empty() || session_id.is_empty() {
        return None;
    }
    let current = task.goal.state == GoalState::Active
        && task.assignee.as_deref() == Some(format!("herder-hands-{}", d.run).as_str())
        && d.end == End::Pending
        && d.said == Said::Waiting;
    Some(Session {
        label: format!("{harness}/{session_id}"),
        harness,
        session_id,
        session_ref: proof.session_ref.clone(),
        role: role.or(proof.role),
        current,
    })
}

fn pull(url: &str) -> Option<&str> {
    let path = url.trim().strip_prefix("https://github.com/")?;
    let (repo, number) = path.split_once("/pull/")?;
    let (owner, repo_name) = repo.split_once('/')?;
    let valid = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
    };
    (valid(owner)
        && valid(repo_name)
        && !number.is_empty()
        && number.bytes().all(|c| c.is_ascii_digit()))
    .then_some(url.trim())
}

fn repair_pull<'a>(topic: &str, task: &'a Task) -> Option<&'a str> {
    if topic != "ci-repair" || task.goal.from != "merge-green" {
        return None;
    }
    pull(
        task.goal
            .text
            .lines()
            .next()?
            .strip_prefix("This pull request is finished but cannot be merged: ")?,
    )
}

fn pr_waits<'a>(jobs: impl Iterator<Item = &'a JobRecord>) -> BTreeSet<String> {
    let latest = jobs
        .filter(|job| {
            job.metadata
                .as_ref()
                .is_some_and(|m| m["workflow_name"] == "merge-green")
        })
        .filter_map(|job| {
            Some((
                job.updated_at_ms,
                job.result
                    .as_ref()
                    .filter(|r| r["waiting"].is_object() || r["going"].is_array())?,
            ))
        })
        .max_by_key(|(at, _)| *at)
        .map(|(_, result)| result);
    latest
        .into_iter()
        .flat_map(|r| {
            r["going"]
                .as_array()
                .or_else(|| r["waiting"]["checks are running"].as_array())
                .into_iter()
                .flatten()
        })
        .filter_map(|key| {
            let (repo, number) = key.as_str()?.split_once('#')?;
            let url = format!("https://github.com/{repo}/pull/{number}");
            pull(&url).map(str::to_owned)
        })
        .collect()
}

fn other_waits(
    channel: &Channel,
    topic: &str,
    task: &Task,
    now_ms: i64,
    asks: &[&Dispatch],
    checks: &BTreeSet<String>,
    jobs: &[std::sync::Arc<JobRecord>],
) -> Vec<Value> {
    if !task.goal.state.open() {
        return vec![];
    }
    let mut waits = Vec::new();
    if let Some((_, _, nonce, _)) = super::channel::blocked::letter(channel, topic, task, now_ms)
        && let Some(post) = channel
            .posts
            .iter()
            .rev()
            .find(|m| m.from == "herder" && m.nonce.as_deref() == Some(nonce.as_str()))
        && !channel
            .posts
            .iter()
            .any(|reply| reply.reply_to == Some(post.seq))
    {
        waits.push(json!({"kind":"letter","topic":topic,"seq":post.seq}));
    }
    let mut prs = receipt_prs(asks);
    if let Some(url) = repair_pull(topic, task) {
        prs.insert(url);
    }
    // A structured hand-out result names the PR. Free-form note mentions,
    // branch names and identical PR numbers in different repos do not.
    waits.extend(
        prs.into_iter()
            .filter(|url| checks.contains(*url))
            .map(|url| json!({"kind":"pr","url":url})),
    );
    if let Some(run) = task
        .assignee
        .as_deref()
        .and_then(|s| s.strip_prefix("herder-hands-"))
        && task.goal.state == GoalState::Active
        && let Some(job) = jobs
            .iter()
            .find(|job| job.id == run && !job.state.terminal())
        && let Some(saved) = job.result.as_ref()
    {
        let selected: BTreeSet<_> = starts_of(saved)
            .filter_map(|start| {
                crate::workflows::archive_policy::item(start["prompt"].as_str()?)
                    .map(|(topic, id)| key_of(topic, id))
            })
            .collect();
        // A run-wide wait is attributable only when the run selected just
        // this item; a shared run's unrelated waits do not belong to it.
        if selected.len() == 1 && selected.contains(&key_of(topic, &task.id)) {
            for wait in saved["pending"].as_array().into_iter().flatten() {
                let Some(key) = wait["key"].as_str() else {
                    continue;
                };
                if saved["journal"].get(key).is_some() || wait["kind"] != "wait" {
                    continue;
                }
                let args = &wait["args"];
                if args["kind"] == "mcpResource"
                    && let (Some(target), Some(uri)) =
                        (args["target"].as_str(), args["uri"].as_str())
                {
                    waits.push(json!({"kind":"resource","target":target,"uri":uri}));
                }
            }
        }
    }
    waits
}

fn receipt_prs<'a>(asks: &[&'a Dispatch]) -> BTreeSet<&'a str> {
    asks.iter()
        .filter_map(|d| {
            (d.said == Said::Done).then_some(())?;
            pull(d.work.as_ref()?.pr.as_deref()?)
        })
        .collect()
}

#[derive(Default)]
struct Edges<'a> {
    by_item: BTreeMap<String, Vec<&'a Dispatch>>,
    tasks: BTreeMap<String, &'a Task>,
    repairs: BTreeMap<&'a str, Vec<&'a Dispatch>>,
}

impl<'a> Edges<'a> {
    fn new(channels: &'a [(String, Channel)], asks: &'a [Dispatch]) -> Self {
        let mut edges = Self::default();
        for ask in asks.iter().filter(|ask| ask.work.is_some()) {
            edges
                .by_item
                .entry(key_of(&ask.topic, &ask.item))
                .or_default()
                .push(ask);
        }
        for (topic, c) in channels {
            for task in c.tasks.values() {
                edges.tasks.insert(key_of(topic, &task.id), task);
                if let Some(pr) = repair_pull(topic, task)
                    && let Some(asks) = edges.by_item.get(&key_of(topic, &task.id))
                {
                    edges
                        .repairs
                        .entry(pr)
                        .or_default()
                        .extend(asks.iter().copied());
                }
            }
        }
        edges
    }

    fn item(&self, topic: &str, id: &str) -> &[&'a Dispatch] {
        self.by_item
            .get(&key_of(topic, id))
            .map_or(&[], Vec::as_slice)
    }

    fn linked(&self, asks: &[&'a Dispatch]) -> Vec<(&'a Dispatch, Option<WorkRole>)> {
        asks.iter()
            .map(|d| (*d, None))
            .chain(receipt_prs(asks).into_iter().flat_map(|pr| {
                self.repairs
                    .get(pr)
                    .into_iter()
                    .flatten()
                    .map(|d| (*d, Some(WorkRole::Repairer)))
            }))
            .collect()
    }
}

struct Read<'a> {
    plan: &'a Plan,
    jobs: &'a [std::sync::Arc<JobRecord>],
    checks: BTreeSet<String>,
    resolve: Resolve<'a>,
    now_ms: i64,
}

impl Read<'_> {
    fn item(
        &self,
        topic: &str,
        channel: &Channel,
        task: &Task,
        edges: &Edges<'_>,
        only_session: Option<&str>,
    ) -> Value {
        let asks = edges.item(topic, &task.id);
        let mut sessions = BTreeMap::new();
        for (d, role) in edges.linked(asks) {
            if only_session.is_some_and(|wanted| {
                d.work
                    .as_ref()
                    .is_none_or(|proof| proof.session_ref != wanted)
            }) {
                continue;
            }
            let origin = edges
                .tasks
                .get(&key_of(&d.topic, &d.item))
                .copied()
                .unwrap_or(task);
            if let Some(row) = session(d, origin, role, self.resolve) {
                sessions
                    .entry((row.session_ref.clone(), row.role))
                    .and_modify(|previous: &mut Session| previous.current |= row.current)
                    .or_insert(row);
            }
        }
        let mut waits = other_waits(
            channel,
            topic,
            task,
            self.now_ms,
            asks,
            &self.checks,
            self.jobs,
        );
        waits.extend(self.plan.waiting_on(topic, task).iter().filter_map(|key| {
            let item = self.plan.item(key)?;
            Some(json!({"kind":"item","topic":item.topic,"id":item.id}))
        }));
        let reverse: Vec<_> = self
            .plan
            .waits_for_item(&key_of(topic, &task.id))
            .iter()
            .map(|item| json!({"kind":"item","topic":item.topic,"id":item.id}))
            .collect();
        let mut view = goal_brief::item(topic, channel, &task.id, self.now_ms)
            .expect("item is part of the replay");
        view["work"] = json!({
            "sessions": sessions.into_values().collect::<Vec<_>>(),
            "waitsFor": waits,
            "waitedBy": reverse,
        });
        view
    }
}

pub(super) fn read(
    store: &ChannelStore,
    jobs: Option<&JobRegistry>,
    topic: Option<&str>,
    id: Option<&str>,
    requested_session: Option<&str>,
    now_ms: i64,
    resolve: Resolve<'_>,
) -> Result<Value, super::channel::Code> {
    if id.is_some() && topic.is_none() {
        return Err("topic_or_cwd_required");
    }
    if requested_session.is_some_and(|session| resolve(session).is_none()) {
        return Err("session_unavailable");
    }
    let mut channels = plan_read::all(store).map_err(|_| "coordination_unavailable")?;
    let plan = plan_read::snapshot(&channels);
    for (topic, channel) in &mut channels {
        plan_read::scope(topic, channel, &plan);
    }
    let (asks, jobs, mut issues) = jobs
        .map(|jobs| model_results_read::work_records(store, jobs, now_ms))
        .unwrap_or_else(|| (vec![], vec![], vec!["Журнал запусков недоступен."]));
    let edges = Edges::new(&channels, &asks);
    let read = Read {
        plan: &plan,
        jobs: &jobs,
        checks: pr_waits(jobs.iter().map(|job| job.as_ref())),
        resolve,
        now_ms,
    };
    if let (Some(topic), Some(id)) = (topic, id) {
        let (_, channel) = channels
            .iter()
            .find(|(t, _)| t == topic)
            .ok_or("task_not_found")?;
        let task = channel.tasks.get(&task_key(id)).ok_or("task_not_found")?;
        let mut item = read.item(topic, channel, task, &edges, None);
        if edges.linked(edges.item(topic, id)).iter().any(|(d, _)| {
            d.work
                .as_ref()
                .is_some_and(|proof| resolve(&proof.session_ref).is_none())
        }) {
            issues.push("Некоторые сессии нельзя подтвердить или прочитать с текущими правами.");
        }
        item["work"]["issues"] = json!(issues);
        return Ok(item);
    }
    let session = requested_session.ok_or("session_unavailable")?;
    let mut items = Vec::new();
    for (name, channel) in &channels {
        if topic.is_some_and(|topic| topic != name) {
            continue;
        }
        for task in channel.tasks.values().filter(|task| {
            edges
                .linked(edges.item(name, &task.id))
                .iter()
                .any(|(d, _)| {
                    d.work
                        .as_ref()
                        .is_some_and(|proof| proof.session_ref == session)
                })
        }) {
            items.push(read.item(name, channel, task, &edges, Some(session)));
        }
    }
    Ok(json!({"items":items, "issues":issues}))
}

#[cfg(test)]
#[path = "work_links_tests.rs"]
mod tests;
