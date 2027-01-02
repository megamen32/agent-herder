//! Pull request waits are distinct from blocked work. GitHub readings and
//! rollout evidence arrive as data; only the mailbox owner applies changes.

use super::{GoalLine, GoalState, Task, TaskLine};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const HERDER_REPO: &str = "https://github.com/megamen32/agent-herder/pull/";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Stage {
    #[default]
    Unknown,
    Checks,
    Review,
    Merge,
    Rollout,
    Repair,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PullWait {
    pub url: String,
    pub stage: Stage,
    /// Start a different item when the dependency is ready, not close it.
    start: bool,
    pub rollout: bool,
}

impl PullWait {
    /// A named condition still needs a decision at its fallback date.
    /// The condition itself stays in effect until someone settles it.
    pub(super) fn review_due(&self, task: &Task, now_ms: i64) -> bool {
        self.start && super::deferred::look_at(task).is_some_and(|at| at <= now_ms)
    }

    fn new(url: String, start: bool, rollout: bool) -> Self {
        Self {
            url,
            start,
            rollout,
            stage: Stage::Unknown,
        }
    }
}

/// A worker's PR is the canonical URL appended on a line of its own by the
/// hand-out. Other links in its explanation are not its delivery.
pub(crate) fn delivery(result: &str) -> Option<PullWait> {
    let url = result.lines().rev().map(str::trim).find_map(|line| {
        let url = crate::workflows::autopilot::pull_url(line)?;
        (url == line).then_some(url)
    })?;
    let rollout = url.starts_with(HERDER_REPO);
    Some(PullWait::new(url, false, rollout))
}

fn one_pull(text: &str) -> Option<String> {
    let mut urls = text
        .match_indices("https://github.com/")
        .filter_map(|(i, _)| crate::workflows::autopilot::pull_url(&text[i..]));
    let first = urls.next()?;
    urls.all(|url| url == first).then_some(first)
}

/// Only complete, known conditions can be cleared automatically. Extra
/// requirements (even if they mention the same PR) belong to the planner.
fn dependency(until: &str) -> Option<PullWait> {
    let words = until
        .trim()
        .trim_end_matches('.')
        .split_whitespace()
        .collect::<Vec<_>>();
    let condition = match words.as_slice() {
        [prefix, rest @ ..] if prefix.eq_ignore_ascii_case("pr") => rest,
        _ => words.as_slice(),
    };
    if let Some((address, rest)) = condition.split_first() {
        if let Some(url) =
            crate::workflows::autopilot::pull_url(address).filter(|url| url.as_str() == *address)
        {
            let rollout = match rest.join(" ").to_lowercase().as_str() {
                "merged" | "is merged" | "слит" | "влит" => false,
                "rolled out"
                | "is rolled out"
                | "deployed"
                | "is deployed"
                | "is live"
                | "merged and rolled out"
                | "is merged and rolled out"
                | "merged and rolled out on server-100"
                | "is merged and rolled out on server-100"
                | "выкачен на server-100" => true,
                _ => return None,
            };
            // Only this repository has an installed build we can verify here.
            return (!rollout || url.starts_with(HERDER_REPO))
                .then(|| PullWait::new(url, true, rollout));
        }
    }

    // One older Herder release condition names a local PR number instead.
    let legacy = words.join(" ").to_ascii_lowercase();
    let number = legacy
        .strip_prefix("the release with pr #")?
        .strip_suffix(" is live on server-100")?;
    let number = number.parse::<u64>().ok().filter(|n| *n > 0)?;
    Some(PullWait::new(format!("{HERDER_REPO}{number}"), true, true))
}

/// The still-running workflow compiles its own unchecked draft and can mark
/// it ready. Show that phase without starting a second watcher for its work.
pub(crate) fn draft_check(task: &Task, now_ms: i64) -> Option<PullWait> {
    if task.goal.state != GoalState::Open
        || task.needs_owner
        || task.remind
        || !task
            .due
            .as_deref()
            .and_then(super::parse_due)
            .is_some_and(|at| at > now_ms)
    {
        return None;
    }
    let note = task
        .goal
        .note
        .as_deref()?
        .strip_prefix("GitHub compiles its draft PR:")?;
    let wait = delivery(note)?;
    Some(PullWait {
        stage: Stage::Checks,
        ..wait
    })
}

pub(crate) fn current(task: &Task, now_ms: i64) -> Option<PullWait> {
    if !matches!(task.goal.state, GoalState::Open | GoalState::Blocked)
        || task.needs_owner
        || task.remind
        || task.owner_said.is_some()
    {
        return None;
    }
    // A worker's dated pause without a named condition expires on its
    // ordinary retry date, even if a PR mentioned in the report is still open.
    let timed_pause = task
        .due
        .as_deref()
        .and_then(super::parse_due)
        .is_some_and(|at| at > now_ms);
    if let Some(until) = &task.until {
        let mut wait = dependency(until)?;
        if let Some(saved) = &task.pull_wait {
            if saved.start && saved.url == wait.url && saved.rollout == wait.rollout {
                wait.stage = saved.stage;
            }
        }
        return Some(wait);
    }
    if let Some(wait) = &task.pull_wait {
        if wait.start && !timed_pause {
            return None;
        }
        if crate::workflows::autopilot::pull_url(&wait.url).as_ref() == Some(&wait.url) {
            return Some(wait.clone());
        }
    }
    // A successful delivery is recorded explicitly. Failure reports and
    // blocked notes may link a PR but do not prove that the work is finished.
    if task.goal.state != GoalState::Open || !timed_pause {
        return None;
    }
    let note = task
        .goal
        .note
        .as_deref()?
        .strip_prefix("Waits, nothing to do until then:")?;
    let url = one_pull(note)?;
    let rollout = url.starts_with(HERDER_REPO);
    Some(PullWait::new(url, true, rollout))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reading {
    Waiting(Stage),
    Merged,
    Repair(&'static str),
    ReviewUnavailable,
}

/// The shared head-check reader deduplicates reruns and treats cancelled
/// checks as pending. Unknown mergeability is not evidence of a conflict.
pub(crate) fn reading(pull: &Value, rolled_out: bool, wait: &PullWait) -> Option<Reading> {
    let repair = |reason| {
        if wait.start {
            // Its own delivery item can return to work. A dependent item still
            // cannot start before the named PR is actually merged or live.
            Reading::Waiting(Stage::Repair)
        } else {
            Reading::Repair(reason)
        }
    };
    match pull["state"].as_str()? {
        "CLOSED" => Some(repair("The PR was closed without merging")),
        "MERGED" if !wait.rollout || rolled_out => Some(Reading::Merged),
        "MERGED" => Some(Reading::Waiting(Stage::Rollout)),
        "OPEN" => {
            if pull["conflict"] == true {
                Some(repair("The PR has a merge conflict"))
            } else if !pull["checks"]["failed"].as_array()?.is_empty() {
                Some(repair("PR checks failed"))
            } else if !pull["checks"]["pending"].as_array()?.is_empty()
                || (pull["checks"]["passed"].as_u64()? == 0 && pull["mergeState"] != "CLEAN")
            {
                Some(Reading::Waiting(Stage::Checks))
            } else if pull["draft"] == true {
                Some(Reading::Waiting(Stage::Review))
            } else if pull["conflict"] == false {
                Some(Reading::Waiting(Stage::Merge))
            } else {
                Some(Reading::Waiting(Stage::Unknown))
            }
        }
        _ => None,
    }
}

/// Retry unreadable PRs during the ordinary review window. Named dependencies
/// and dated pauses already have review paths; only a delivery needs this one.
pub(crate) fn unreadable_delivery(task: &Task, wait: &PullWait, now_ms: i64) -> Option<Reading> {
    let changed = task
        .goal
        .at
        .as_deref()
        .and_then(super::parse_due)
        .unwrap_or_default();
    (!wait.start
        && task.until.is_none()
        && now_ms >= changed.saturating_add(super::deferred::LOOK_AGAIN_MS))
    .then_some(Reading::ReviewUnavailable)
}

/// A resolved wait changes the item and releases it through the ordinary
/// task decision, with the original proof and the PR address intact.
pub(crate) fn update(
    task: &Task,
    wait: PullWait,
    reading: Reading,
    recovery: Option<String>,
    at: &str,
) -> Option<TaskLine> {
    let result = task.goal.note.as_deref().unwrap_or_default();
    let mut line = TaskLine {
        id: task.id.clone(),
        goal: GoalLine {
            from: "herder".into(),
            via: Some("pull-wait".into()),
            ..GoalLine::default()
        },
        ..TaskLine::default()
    };
    match reading {
        Reading::Waiting(stage)
            if task.pull_wait.as_ref() == Some(&wait) && stage == wait.stage =>
        {
            return None;
        }
        Reading::Waiting(stage) => {
            if task.goal.state == GoalState::Blocked {
                line.goal.state = Some(GoalState::Open);
                line.goal.note = task.goal.note.clone();
                line.tries = Some(task.tries);
                line.assignee = Some(String::new());
            }
            line.pull_wait = Some(PullWait { stage, ..wait });
            return Some(line);
        }
        Reading::Merged => {
            let proof = if wait.rollout {
                "merged and installed"
            } else {
                "merged"
            };
            line.goal.note = Some(format!("PR {proof}: {}\n{result}", wait.url));
            line.goal.state = Some(if wait.start {
                GoalState::Open
            } else {
                GoalState::Done
            });
            line.assignee = Some(if wait.start && task.size.is_none() {
                recovery.unwrap_or_default()
            } else {
                String::new()
            });
        }
        Reading::ReviewUnavailable => {
            line.goal.note = Some(format!(
                "GitHub did not provide the status of {}. Verify the existing PR before retrying or closing.\n{result}",
                wait.url
            ));
            // The ordinary blocked handler asks an agent to decide; no worker
            // is offered the item and no merge or failure is inferred.
            line.goal.state = Some(GoalState::Blocked);
            line.assignee = Some(String::new());
            line.tries = Some(task.tries);
        }
        Reading::Repair(reason) => {
            line.goal.via = Some("pull-repair".into());
            line.goal.note = Some(format!(
                "{reason}: {}. Continue in that PR; repair it instead of creating another.\n{result}",
                wait.url
            ));
            line.goal.state = Some(GoalState::Open);
            line.assignee = Some(if task.size.is_none() {
                recovery.unwrap_or_default()
            } else {
                String::new()
            });
        }
    }
    line.goal.at = Some(at.into());
    if let Some(note) = &mut line.goal.note {
        note.truncate(note.floor_char_boundary(super::model::MAX_TEXT_BYTES));
    }
    line.due = Some(String::new());
    line.remind = Some(false);
    line.until = Some(String::new());
    Some(line)
}

#[cfg(test)]
#[path = "pull_wait_tests.rs"]
mod tests;
