//! The existing mailbox pass reconciles delivery. All network/model reads
//! run outside the topic lock; a compare-and-set applies each observation.

use super::channel::{
    decide_task,
    delivery_review::{self, Review},
    pull_wait::{self, PullWait, Reading},
    recovery_recipient, task_key, Channel, Clock, GoalLine, Outcome, Task, TaskLine,
};
use super::{channel_store::ChannelStore, delivery_revision as revision, mailbox::Context};
use futures_util::{future::BoxFuture, stream, StreamExt};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
};

#[derive(Clone)]
pub struct Item {
    topic: String,
    path: PathBuf,
    task: Task,
    wait: Option<PullWait>,
}

pub type ReviewWords =
    std::sync::Arc<dyn Fn(String) -> BoxFuture<'static, Option<String>> + Send + Sync>;

pub(super) fn candidates(topic: &str, path: &Path, channel: &Channel, now_ms: i64) -> Vec<Item> {
    channel
        .tasks
        .values()
        .filter(|task| !super::channel::tree::cancelled(channel, task))
        .filter_map(|task| {
            let wait = if delivery_review::pending(task) && task.goal.state.open() {
                None
            } else {
                Some(
                    pull_wait::current(task)
                        .or_else(|| {
                            (task.goal.state == super::channel::GoalState::Open
                                && !task.needs_owner && !task.remind)
                                .then(|| pull_wait::repair_wait(task).cloned())
                                .flatten()
                        })
                        .or_else(|| pull_wait::historical(topic, task, now_ms))?,
                )
            };
            Some(Item {
                topic: topic.into(),
                path: path.into(),
                task: task.clone(),
                wait,
            })
        })
        .collect()
}

fn requests(items: &[Item]) -> BTreeMap<String, bool> {
    let mut requests = BTreeMap::new();
    for wait in items.iter().filter_map(|item| item.wait.as_ref()) {
        requests
            .entry(wait.url.clone())
            .and_modify(|rollout| *rollout |= wait.rollout)
            .or_insert(wait.rollout);
    }
    requests
}

async fn observe(
    url: String,
    rollout: bool,
    running: &BTreeMap<String, String>,
) -> (String, Option<(Value, Option<String>)>) {
    let fact = crate::workflows::autopilot::pull(&url, Path::new("gh"))
        .await
        .ok();
    let mut revision = None;
    if let Some(pull) = &fact
        && rollout
        && pull["state"] == "MERGED"
        && let Some(repo) = revision::repo(&url)
        && let Some(live) = running.get(repo)
        && let Some(merged) = pull["mergeCommit"].as_str()
        && revision::installed(repo, merged, live).await
    {
        revision = Some(live.strip_prefix("dev-").unwrap_or(live).to_owned());
    }
    (url, fact.map(|p| (p, revision)))
}

/// A subscription is not part of the observed delivery or scope question.
fn same_observation(current: &Task, observed: &Task) -> bool {
    if current == observed { return true; }
    let mut observed = observed.clone();
    observed.followers.clone_from(&current.followers);
    *current == observed
}

fn edit(
    store: &ChannelStore,
    item: &Item,
    decide: impl Fn(&Channel, &Task, &Clock<'_>) -> Option<TaskLine>,
) -> io::Result<Option<Task>> {
    let ctx = Context::now("delivery".into())?;
    let clock = Clock {
        now_ms: ctx.now_ms,
        at: &ctx.at,
        new_id: &ctx.new_id,
    };
    store.transact(&item.path, |channel| {
        let changed = channel
            .tasks
            .get(&task_key(&item.task.id))
            .filter(|task| same_observation(task, &item.task) && !super::channel::tree::cancelled(channel, task))
            .and_then(|task| decide(channel, task, &clock))
            .and_then(|mut line| {
                line.goal.at = Some(ctx.at.clone());
                decide_task(channel, &item.topic, line, &clock).ok()
            })
            .filter(|edit| edit.line.is_some());
        Outcome {
            result: changed.as_ref().map(|edit| edit.task.clone()),
            line: changed.and_then(|edit| edit.line),
        }
    })
}

async fn pull_round(store: ChannelStore, items: Vec<Item>) -> io::Result<()> {
    let requests = requests(&items);
    if requests.is_empty() {
        return Ok(());
    }
    let containers = revision::parse_targets(
        &std::env::var("AGENT_HERDER_DELIVERY_CONTAINERS").unwrap_or_default()
    );
    let repos: BTreeSet<_> = requests
        .iter()
        .filter(|(_, rollout)| **rollout)
        .filter_map(|(url, _)| revision::repo(url).map(str::to_owned))
        .collect();
    let running: BTreeMap<_, _> = stream::iter(repos)
        .map(|repo| {
            let containers = &containers;
            async move {
                revision::revision(&repo, containers)
                    .await
                    .map(|live| (repo, live))
            }
        })
        .buffer_unordered(8)
        .filter_map(std::future::ready)
        .collect()
        .await;

    let readings: BTreeMap<_, _> = stream::iter(requests)
        .map(|(url, rollout)| observe(url, rollout, &running))
        .buffer_unordered(8)
        .collect()
        .await;
    tokio::task::spawn_blocking(move || {
        for item in &items {
            let Some(wait) = &item.wait else { continue };
            let Some(Some((pull, live))) = readings.get(&wait.url) else { continue };
            let Some(reading) = pull_wait::reading(pull, live.is_some(), wait) else { continue };
            if matches!(reading, Reading::Waiting(stage) if item.task.pull_wait.as_ref() == Some(wait) && stage == wait.stage)
                || matches!(reading, Reading::Repair(_)) && wait.stage == pull_wait::Stage::Repair {
                continue;
            }
            if let Err(error) = edit(&store, item, |channel, task, clock| {
                let recovery = (task.size.is_none() || item.task.until.is_some())
                    .then(|| recovery_recipient(channel, &item.topic, task, clock.now_ms));
                let mut wait = wait.clone();
                wait.live_revision = live.clone();
                pull_wait::update(channel, task, wait, reading, recovery)
            }) {
                crate::qlog!("PR wait: could not settle {}/{}: {error}", item.topic, item.task.id);
            }
        }
        let missing = readings.values().filter(|result| result.is_none()).count();
        if missing > 0 {
            crate::qlog!("PR wait: no GitHub observation for {missing} pull request(s); will retry on the next mailbox pass");
        }
        Ok(())
    }).await.map_err(io::Error::other)?
}

async fn review_state(store: ChannelStore, item: Item, state: Review) -> io::Result<Option<Task>> {
    tokio::task::spawn_blocking(move || {
        edit(&store, &item, |_, task, _| {
            Some(TaskLine {
                id: task.id.clone(),
                delivery_review: Some(state.clone()),
                goal: GoalLine {
                    from: "herder".into(),
                    ..GoalLine::default()
                },
                ..TaskLine::default()
            })
        })
    })
    .await
    .map_err(io::Error::other)?
}

async fn review_one(store: ChannelStore, mut item: Item, ask: ReviewWords) -> io::Result<()> {
    let review = match item.task.delivery_review.clone() {
        Some(Review::Recorded { verdict }) => return finish_review(store, item, *verdict).await,
        Some(Review::Queued) => {
            let Some(task) = review_state(store.clone(), item.clone(), Review::Asked).await? else {
                return Ok(());
            };
            item.task = task;
            match delivery_review::prompt(&item.task) {
                Some(prompt) => ask(prompt)
                    .await
                    .map_or(Review::Unavailable, |text| delivery_review::read(&text)),
                None => Review::Unavailable,
            }
        }
        // A previous owner may have delivered the question before stopping.
        // Never send it again for this report when there is no receipt.
        _ => Review::Unavailable,
    };
    let recorded = Review::Recorded {
        verdict: Box::new(review.clone()),
    };
    let Some(task) = review_state(store.clone(), item.clone(), recorded).await? else {
        return Ok(());
    };
    item.task = task;
    // The verdict is durable before filing a gap. A damaged/truncated second
    // append does not lose the missing requirement or repeat the model turn.
    finish_review(store, item, review).await
}

async fn finish_review(store: ChannelStore, item: Item, review: Review) -> io::Result<()> {
    tokio::task::spawn_blocking(move || {
        let ctx = Context::now("delivery-review".into())?;
        let clock = Clock {
            now_ms: ctx.now_ms,
            at: &ctx.at,
            new_id: &ctx.new_id,
        };
        store.transact(&item.path, |channel| {
            let change = (|| {
                let task = channel.tasks.get(&task_key(&item.task.id))?;
                if !delivery_review::pending(task)
                    || !task.goal.state.open()
                    || super::channel::tree::cancelled(channel, task)
                    || !same_observation(task, &item.task)
                {
                    return None;
                }
                let (mut line, child) = delivery_review::resolved(channel, task, review.clone());
                line.goal.at = Some(ctx.at.clone());
                let parent = decide_task(channel, &item.topic, line, &clock).ok()?.line?;
                let child = match child.filter(|c| !channel.tasks.contains_key(&task_key(&c.id))) {
                    Some(mut child) => {
                        child.goal.at = Some(ctx.at.clone());
                        let id = format!("{}-gap", clock.new_id);
                        decide_task(
                            channel,
                            &item.topic,
                            child,
                            &Clock {
                                new_id: &id,
                                ..clock
                            },
                        )
                        .ok()?
                        .line
                    }
                    None => None,
                };
                Some(
                    child
                        .into_iter()
                        .chain([parent])
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
            })();
            Outcome {
                result: (),
                line: change,
            }
        })
    })
    .await
    .map_err(io::Error::other)?
}

pub async fn round(store: ChannelStore, items: Vec<Item>, ask: ReviewWords) -> io::Result<()> {
    let (pulls, reviews): (Vec<_>, Vec<_>) =
        items.into_iter().partition(|item| item.wait.is_some());
    let review = async {
        // Preserve the usual two-review budget. Failed writes must not take
        // both slots forever; advance within this pass until two reviews were
        // settled or this snapshot is exhausted. Never cancel an in-flight ask.
        let mut reviews = reviews.into_iter();
        let mut settled = 0;
        while settled < 2 {
            let batch: Vec<_> = reviews.by_ref().take(2 - settled).collect();
            if batch.is_empty() { break; }
            let results = stream::iter(batch)
                .map(|item| review_one(store.clone(), item, ask.clone()))
                .buffer_unordered(2)
                .collect::<Vec<_>>().await;
            for result in results {
                match result {
                    Ok(()) => settled += 1,
                    Err(error) => crate::qlog!("Delivery review: {error}"),
                }
            }
        }
    };
    let (pull, ()) = tokio::join!(pull_round(store.clone(), pulls), review);
    pull
}

#[cfg(test)]
mod tests {
    use super::super::channel::fold;
    use super::*;

    #[test]
    fn candidates_select_scope_review_and_delivery_without_io() {
        use pull_wait::Stage;

        let c = fold(
            r#"{"type":"task","id":"cancelled-parent","text":"stop","from":"coord","state":"cancelled"}
{"type":"task","id":"cancelled-child","parent":"cancelled-parent","text":"stop","from":"coord","state":"open","deliveryReview":{"status":"queued"},"until":"https://github.com/megamen32/agent-herder/pull/42 merged"}
{"type":"task","id":"review","text":"review first","from":"coord","state":"open","deliveryReview":{"status":"queued"},"until":"https://github.com/megamen32/agent-herder/pull/42 merged"}
{"type":"task","id":"dependency","text":"wait for PR","from":"coord","state":"open","until":"https://github.com/megamen32/agent-herder/pull/42 merged"}
{"type":"task","id":"repair","text":"repair PR","from":"coord","state":"open","pullWait":{"url":"https://github.com/megamen32/agent-herder/pull/42","stage":"repair","start":false,"rollout":true}}
{"type":"task","id":"repair-reminder","text":"leave it for later","from":"coord","state":"open","due":"2027-01-02","remind":true,"pullWait":{"url":"https://github.com/megamen32/agent-herder/pull/42","stage":"repair","start":false,"rollout":true}}
{"type":"task","id":"historical","text":"read back recent report","from":"coord","state":"done","note":"Worker report.\nhttps://github.com/megamen32/agent-herder/pull/42","at":"2026-12-30T12:00:00Z"}
{"type":"task","id":"stale","text":"leave old reports alone","from":"coord","state":"done","note":"Worker report.\nhttps://github.com/megamen32/agent-herder/pull/42","at":"2026-12-28T12:00:00Z"}
{"type":"task","id":"ordinary","text":"no scope or PR evidence","from":"coord","state":"open"}"#,
        );
        let topic = "agent-herder";
        let path = Path::new("agent-herder.jsonl");
        let now_ms = 1_798_718_400_000; // 2026-12-31T12:00:00Z
        let actual: BTreeMap<_, _> = candidates(topic, path, &c, now_ms)
            .into_iter()
            .map(|item| {
                assert_eq!(item.topic, topic);
                assert_eq!(item.path.as_path(), path);
                (item.task.id, item.wait.map(|wait| (wait.stage, wait.is_delivery())))
            })
            .collect();

        assert_eq!(
            actual,
            BTreeMap::from([
                ("dependency".into(), Some((Stage::Unknown, false))),
                ("historical".into(), Some((Stage::Unknown, true))),
                ("repair".into(), Some((Stage::Repair, true))),
                ("review".into(), None),
            ]),
        );
    }

    #[test]
    fn one_github_read_for_every_named_pr_even_across_topics() {
        let c = fold(
            r#"{"type":"task","id":"a","text":"do","from":"a","until":"https://github.com/megamen32/agent-herder/pull/42 merged"}
{"type":"task","id":"b","text":"do","from":"a","until":"https://github.com/megamen32/agent-herder/pull/42 merged and rolled out"}"#,
        );
        let items: Vec<_> = c
            .tasks
            .values()
            .map(|t| Item {
                topic: t.id.clone(),
                path: PathBuf::new(),
                task: t.clone(),
                wait: pull_wait::current(t),
            })
            .collect();
        assert_eq!(
            requests(&items),
            BTreeMap::from([(format!("{}42", pull_wait::HERDER_REPO), true)])
        );
    }
}

#[cfg(test)]
mod review_receipt_tests {
    use super::*;
    use super::super::channel::fold;

    // A normal queued owner review has already passed its delivered-path
    // acceptance; the fixture represents a report with no rollout.
    const QUEUED: &str = r#"{"type":"task","id":"a","from":"coord","text":"Owner: «Do this»","gain":"owner","state":"open","note":"No rollout: fixture report\nCheck passed on delivered path: synthetic report observed","deliveryReview":{"status":"queued"}}"#;

    #[test]
    fn subscription_change_does_not_invalidate_a_received_verdict() {
        let c = fold(QUEUED);
        let item = &c.tasks["a"];
        let mut subscribed = item.clone();
        subscribed.followers.push("observer".into());
        assert!(same_observation(&subscribed, item));
        subscribed.goal.check = Some("new criterion".into());
        assert!(!same_observation(&subscribed, item));
    }

    #[tokio::test]
    async fn two_unwritable_topic_files_do_not_starve_a_third_review() {
        let root = tempfile::tempdir().unwrap();
        let store = ChannelStore::new(root.path());
        let bad1 = root.path().join("bad1");
        let bad2 = root.path().join("bad2");
        std::fs::create_dir(&bad1).unwrap();
        std::fs::create_dir(&bad2).unwrap();
        let good = root.path().join("good.jsonl");
        std::fs::write(&good, QUEUED).unwrap();
        let c = fold(QUEUED);
        let items = [bad1.clone(), bad2.clone(), good.clone()].into_iter().map(|path| Item {
            topic:"test".into(), path, task:c.tasks["a"].clone(), wait:None,
        }).collect();
        round(store.clone(), items, std::sync::Arc::new(|_| Box::pin(async {
            Some(r#"{"covered":"all","missing":""}"#.into())
        }))).await.unwrap();
        for unwritable in [&bad1, &bad2] {
            assert!(unwritable.is_dir());
            assert!(std::fs::read_dir(unwritable).unwrap().next().is_none());
        }
        let settled = store.read(&good).unwrap();
        let task = &settled.tasks["a"];
        assert_eq!(task.goal.state, super::super::channel::GoalState::Done);
        assert_eq!(task.delivery_review, Some(Review::Checked { covered: "all".into(), missing: "".into() }));
        assert!(task.goal.note.as_deref().unwrap().contains("Check passed on delivered path: synthetic report observed"));
    }
}
