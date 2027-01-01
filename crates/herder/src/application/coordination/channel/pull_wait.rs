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

fn dependency(until: &str) -> Option<PullWait> {
    let words = until.to_lowercase();
    let rollout = [
        "rolled out",
        "rollout",
        "deployed",
        "is live",
        "выклад",
        "выкачен",
    ]
    .iter()
    .any(|w| words.contains(*w));
    if !rollout
        && !["merge", "слиян", "влит"]
            .iter()
            .any(|w| words.contains(*w))
    {
        return None;
    }
    // Older notes about the server-100 Herder release also use a local PR number.
    let url = one_pull(until).or_else(|| {
        if until.contains("https://") || !rollout || !words.contains("server-100") {
            return None;
        }
        let digits: String = words
            .split_once("pr #")?
            .1
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        (digits.parse::<u64>().ok()? > 0).then(|| format!("{HERDER_REPO}{digits}"))
    })?;
    // Only this repository has an installed build we can verify here.
    if rollout && !url.starts_with(HERDER_REPO) {
        return None;
    }
    Some(PullWait::new(url, true, rollout))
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
    if let Some(wait) = &task.pull_wait {
        if wait.start && task.until.is_none() && !timed_pause {
            return None;
        }
        if crate::workflows::autopilot::pull_url(&wait.url).as_ref() == Some(&wait.url) {
            return Some(wait.clone());
        }
    }
    if let Some(until) = &task.until {
        return dependency(until);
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
