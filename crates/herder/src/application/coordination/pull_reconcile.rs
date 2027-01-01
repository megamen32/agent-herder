//! One pass of the mailbox owner's PR reconciliation. Read GitHub outside
//! the topic locks, then compare the item and apply the decision atomically.

use super::channel::{
    decide_task,
    pull_wait::{self, PullWait, Reading, HERDER_REPO},
    recovery_recipient, standing, task_key, Channel, Clock, Outcome, Standing, Task,
};
use super::channel_store::ChannelStore;
use futures_util::{stream, StreamExt};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

#[derive(Clone)]
pub struct Item {
    topic: String,
    path: PathBuf,
    task: Task,
    wait: PullWait,
}

pub(super) fn candidates(
    topic: &str,
    path: &Path,
    channel: &Channel,
    now_ms: i64,
) -> Vec<Item> {
    channel
        .tasks
        .values()
        .filter(|task| !super::channel::tree::cancelled(channel, task))
        .filter_map(|task| {
            Some(Item {
                topic: topic.into(),
                path: path.into(),
                task: task.clone(),
                wait: pull_wait::current(task, now_ms)?,
            })
        })
        .collect()
}

fn sha(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|c| c.is_ascii_hexdigit())
}

fn compare_path(version: &str, merged: &str) -> Option<String> {
    let installed = match version.strip_prefix("dev-") {
        Some(head) if sha(head) => head,
        _ if version.strip_prefix('v').is_some_and(|tag| {
            let parts: Vec<_> = tag.split('.').collect();
            parts.len() == 3
                && parts
                    .iter()
                    .all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()))
        }) =>
        {
            version
        }
        _ => return None,
    };
    sha(merged).then(|| format!("repos/megamen32/agent-herder/compare/{merged}...{installed}"))
}

async fn installed(pull: &Value, version: &str) -> bool {
    let Some(path) = pull["mergeCommit"]
        .as_str()
        .and_then(|oid| compare_path(version, oid))
    else {
        return false;
    };
    let output = tokio::process::Command::new("gh")
        .args(["api", "--hostname", "github.com", &path, "--jq", ".status"])
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(Duration::from_secs(10), output).await {
        Ok(Ok(reply)) if reply.status.success() => matches!(
            String::from_utf8_lossy(&reply.stdout).trim(),
            "ahead" | "identical"
        ),
        _ => false,
    }
}

fn requests(items: &[Item]) -> BTreeMap<String, bool> {
    let mut requests = BTreeMap::new();
    for item in items {
        requests
            .entry(item.wait.url.clone())
            .and_modify(|rollout| *rollout |= item.wait.rollout)
            .or_insert(item.wait.rollout);
    }
    requests
}

async fn observe(url: String, rollout: bool, version: &str) -> (String, Option<(Value, bool)>) {
    let fact = crate::workflows::autopilot::pull(&url, Path::new("gh"))
        .await
        .ok();
    let live = match &fact {
        Some(pull) if rollout && url.starts_with(HERDER_REPO) && pull["state"] == "MERGED" => {
            installed(pull, version).await
        }
        _ => false,
    };
    (url, fact.map(|p| (p, live)))
}

fn apply(store: &ChannelStore, item: &Item, reading: Reading, clock: &Clock<'_>) -> io::Result<()> {
    store.transact(&item.path, |channel| {
        let current = channel.tasks.get(&task_key(&item.task.id));
        let line = current
            .filter(|task| {
                // A verified merge can satisfy the condition even when its
                // fallback review is due. Pending readings must not postpone it.
                **task == item.task
                    && pull_wait::current(task, clock.now_ms).as_ref() == Some(&item.wait)
                    && match standing(channel, task, clock.now_ms) {
                        Standing::Pull => true,
                        Standing::Decide => reading == Reading::Merged,
                        _ => false,
                    }
            })
            .and_then(|task| {
                let recovery = (task.size.is_none() || item.task.until.is_some())
                    .then(|| recovery_recipient(channel, &item.topic, task, clock.now_ms));
                let edit = pull_wait::update(task, item.wait.clone(), reading, recovery, clock.at)?;
                decide_task(channel, &item.topic, edit, clock).ok()?.line
            });
        Outcome { result: (), line }
    })
}

/// Invoke on the regular mailbox tick and at owner start; don't delay mail
/// delivery while GitHub is slow. Reads are deduplicated across items.
pub async fn round(store: ChannelStore, items: Vec<Item>) -> io::Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let readings: BTreeMap<_, _> = stream::iter(requests(&items))
        .map(|(url, rollout)| observe(url, rollout, crate::VERSION))
        .buffer_unordered(8)
        .collect()
        .await;
    tokio::task::spawn_blocking(move || {
        let ctx = super::mailbox::Context::now("pull-wait".into())?;
        for (i, item) in items.iter().enumerate() {
            let Some(Some((pull, live))) = readings.get(&item.wait.url) else { continue };
            let Some(reading) = pull_wait::reading(pull, *live, &item.wait) else { continue };
            if matches!(reading, Reading::Waiting(stage) if item.task.pull_wait.as_ref() == Some(&item.wait) && stage == item.wait.stage) {
                continue;
            }
            let id = format!("{}-{i}", ctx.new_id);
            let clock = Clock { now_ms: ctx.now_ms, at: &ctx.at, new_id: &id };
            if let Err(error) = apply(&store, item, reading, &clock) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::coordination::channel::fold;

    #[test]
    fn rollout_compares_the_merge_to_the_running_release_not_to_main() {
        let merged = "a".repeat(40);
        let installed = "b".repeat(40);
        for (version, valid) in [
            (format!("dev-{installed}"), true),
            ("v1.2.3".into(), true),
            ("0.1.0".into(), false),
            ("dev-abc".into(), false),
            ("v1.2.3/other".into(), false),
        ] {
            let expected = version.strip_prefix("dev-").unwrap_or(&version);
            assert_eq!(
                compare_path(&version, &merged),
                valid
                    .then(|| format!("repos/megamen32/agent-herder/compare/{merged}...{expected}"))
            );
        }
        assert!(!sha("invalid"));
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
                wait: pull_wait::current(t, 0).unwrap(),
            })
            .collect();
        assert_eq!(
            requests(&items),
            BTreeMap::from([(format!("{HERDER_REPO}42"), true)])
        );
    }
}
