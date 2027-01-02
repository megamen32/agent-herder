//! One pass of the mailbox owner's PR reconciliation. Read GitHub outside
//! the topic locks, then compare the item and apply the decision atomically.

use super::channel::{
    Channel, Clock, Outcome, Standing, Task, decide_task,
    pull_wait::{self, HERDER_REPO, PullWait, Reading},
    recovery_recipient, standing, task_key,
};
use super::channel_store::ChannelStore;
use futures_util::{StreamExt, stream};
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

pub(super) fn candidates(topic: &str, path: &Path, channel: &Channel, now_ms: i64) -> Vec<Item> {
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

fn observation(item: &Item, fact: Option<&(Value, bool)>, now_ms: i64) -> Option<Reading> {
    let reading = fact
        .and_then(|(pull, live)| pull_wait::reading(pull, *live, &item.wait))
        .or_else(|| pull_wait::unreadable_delivery(&item.task, &item.wait, now_ms))?;
    // Avoid locking a topic on every poll when its recorded stage is current.
    if matches!(reading, Reading::Waiting(stage) if item.task.pull_wait.as_ref() == Some(&item.wait) && stage == item.wait.stage)
    {
        return None;
    }
    Some(reading)
}

fn decide_observation(
    channel: &Channel,
    item: &Item,
    reading: Reading,
    clock: &Clock<'_>,
) -> Outcome<()> {
    let line = (|| {
        let task = channel.tasks.get(&task_key(&item.task.id))?;
        if *task != item.task || pull_wait::current(task, clock.now_ms).as_ref() != Some(&item.wait)
        {
            return None;
        }
        // A verified merge can satisfy the condition even when its fallback
        // review is due. Pending readings must not postpone it.
        match standing(channel, task, clock.now_ms) {
            Standing::Pull => {}
            Standing::Decide if reading == Reading::Merged => {}
            _ => return None,
        }
        let recovery = (task.size.is_none() || task.until.is_some())
            .then(|| recovery_recipient(channel, &item.topic, task, clock.now_ms));
        let edit = pull_wait::update(task, item.wait.clone(), reading, recovery, clock.at)?;
        decide_task(channel, &item.topic, edit, clock).ok()?.line
    })();
    Outcome { result: (), line }
}

fn apply(store: &ChannelStore, item: &Item, reading: Reading, clock: &Clock<'_>) -> io::Result<()> {
    store.transact(&item.path, |channel| {
        decide_observation(channel, item, reading, clock)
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
            let fact = readings.get(&item.wait.url).and_then(Option::as_ref);
            let Some(reading) = observation(item, fact, ctx.now_ms) else { continue };
            let id = format!("{}-{i}", ctx.new_id);
            let clock = Clock { now_ms: ctx.now_ms, at: &ctx.at, new_id: &id };
            if let Err(error) = apply(&store, item, reading, &clock) {
                crate::qlog!("PR wait: could not settle {}/{}: {error}", item.topic, item.task.id);
            }
        }
        let missing = readings.values().filter(|result| result.is_none()).count();
        if missing > 0 {
            crate::qlog!("PR wait: no GitHub observation for {missing} pull request(s); retrying waits that have not reached review");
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
    fn an_observation_applies_only_to_the_unchanged_wait_in_an_eligible_standing() {
        let input = r#"{"type":"task","id":"a","text":"do","from":"planner","at":"2026-12-30","due":"2027-01-02","until":"https://github.com/o/r/pull/42 is merged"}"#;
        let channel = fold(input);
        let due = crate::application::coordination::channel::parse_due("2027-01-02").unwrap();
        let item = candidates("test", Path::new("unused"), &channel, due - 1).remove(0);
        let pending = Reading::Waiting(pull_wait::Stage::Checks);
        let clock = Clock {
            now_ms: due - 1,
            at: "2027-01-01T23:59:59.999Z",
            new_id: "one",
        };

        assert_eq!(
            standing(&channel, &channel.tasks["a"], clock.now_ms),
            Standing::Pull
        );
        assert!(
            decide_observation(&channel, &item, pending, &clock)
                .line
                .is_some()
        );

        let edited = fold(&format!(
            "{input}\n{}",
            r#"{"type":"task","id":"a","from":"planner","text":"new brief"}"#
        ));
        assert_eq!(
            standing(&edited, &edited.tasks["a"], clock.now_ms),
            Standing::Pull
        );
        assert!(
            decide_observation(&edited, &item, Reading::Merged, &clock)
                .line
                .is_none()
        );

        // The channel may have changed without changing the item itself.
        let child = input.replace(r#""id":"a""#, r#""id":"a","parent":"p""#);
        let parent = r#"{"type":"task","id":"p","text":"direction","from":"planner"}"#;
        let before = fold(&format!("{parent}\n{child}"));
        let child_item = candidates("test", Path::new("unused"), &before, clock.now_ms).remove(0);
        let cancelled = fold(&format!(
            "{parent}\n{child}\n{}",
            r#"{"type":"task","id":"p","from":"planner","state":"cancelled"}"#
        ));
        assert!(cancelled.tasks["a"] == child_item.task);
        assert_eq!(
            standing(&cancelled, &cancelled.tasks["a"], clock.now_ms),
            Standing::Closed
        );
        assert!(
            decide_observation(&cancelled, &child_item, Reading::Merged, &clock)
                .line
                .is_none()
        );

        let clock = Clock {
            now_ms: due,
            at: "2027-01-02T00:00:00Z",
            ..clock
        };
        assert_eq!(
            standing(&channel, &channel.tasks["a"], clock.now_ms),
            Standing::Decide
        );
        assert!(
            decide_observation(&channel, &item, pending, &clock)
                .line
                .is_none()
        );
        let line = decide_observation(&channel, &item, Reading::Merged, &clock)
            .line
            .unwrap();
        let settled = fold(&format!("{input}\n{line}"));
        assert!(settled.tasks["a"].until.is_none());
        assert!(settled.tasks["a"].due.is_none());
    }

    #[test]
    fn an_unreadable_delivery_goes_to_blocked_review_after_its_retry_window() {
        use crate::application::coordination::channel::{GoalState, due_lines, offers};
        let url = "https://github.com/o/r/pull/42";
        let input = serde_json::json!({
            "type": "task", "id": "a", "text": "do", "from": "author",
            "state": "open", "note": "worker proof", "at": "2026-12-26",
            "pullWait": pull_wait::delivery(url).unwrap(),
        });
        let input = format!(
            "{}\n{input}",
            r#"{"type":"join","from":"author","session":"codex:author"}"#
        );
        let channel = fold(&input);
        let deadline = crate::application::coordination::channel::parse_due("2027-01-02").unwrap();
        let item = candidates("test", Path::new("unused"), &channel, deadline).remove(0);
        assert!(observation(&item, None, deadline - 1).is_none());
        assert_eq!(
            observation(
                &item,
                Some(&(serde_json::json!({"state": "MERGED"}), false)),
                deadline
            ),
            Some(Reading::Merged)
        );
        let pending = serde_json::json!({
            "state": "OPEN", "conflict": false, "checks": {"failed": [], "pending": ["ci"]},
        });
        assert_eq!(
            observation(&item, Some(&(pending, false)), deadline),
            Some(Reading::Waiting(pull_wait::Stage::Checks))
        );

        let reading = observation(&item, None, deadline).unwrap();
        assert_eq!(reading, Reading::ReviewUnavailable);
        let clock = Clock {
            now_ms: deadline,
            at: "2027-01-02T00:00:00Z",
            new_id: "one",
        };
        let report = decide_observation(&channel, &item, reading, &clock)
            .line
            .unwrap();
        let ledger = format!("{input}\n{report}");
        let after = fold(&ledger);
        let task = &after.tasks["a"];
        assert_eq!(task.goal.state, GoalState::Blocked);
        assert!(task.goal.note.as_ref().unwrap().contains("worker proof"));
        assert!(candidates("test", Path::new("unused"), &after, deadline).is_empty());
        assert!(offers(&after, "worker", deadline).is_empty());
        assert!(
            decide_observation(&after, &item, reading, &clock)
                .line
                .is_none()
        );

        let clock = Clock {
            new_id: "review",
            ..clock
        };
        let letters = due_lines(&after, "test", &clock);
        let after_mail = fold(&format!("{ledger}\n{}", letters.join("\n")));
        assert!(
            after_mail
                .posts
                .iter()
                .any(|post| post.text.contains(url) && post.text.contains("decide the next step"))
        );
        assert!(due_lines(&after_mail, "test", &clock).is_empty());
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
