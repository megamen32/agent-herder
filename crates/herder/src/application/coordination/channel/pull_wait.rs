//! Pull request waits are distinct from blocked work. GitHub readings and
//! rollout evidence arrive as data; only the mailbox owner applies changes.

use super::{Channel, GoalLine, GoalState, Task, TaskLine};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const USERIO_REPO: &str = "https://github.com/megamen32/universal-userio/pull/";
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
    Live,
    Acceptance,
    Verify,
    Proved,
    Merged,
    Repair,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PullWait {
    pub url: String,
    pub stage: Stage,
    /// Start a different item when the dependency is ready, not close it.
    pub(super) start: bool,
    pub rollout: bool,
    #[serde(default, rename = "noRollout")]
    pub no_rollout: bool,
    #[serde(
        default,
        rename = "liveRevision",
        skip_serializing_if = "Option::is_none"
    )]
    pub live_revision: Option<String>,
}

impl PullWait {
    pub(crate) fn is_delivery(&self) -> bool {
        !self.start
    }

    fn new(url: String, start: bool, rollout: bool) -> Self {
        Self {
            url,
            start,
            rollout,
            no_rollout: false,
            stage: Stage::Unknown,
            live_revision: None,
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
    let rollout = requires_rollout(&url, result);
    Some(PullWait {
        no_rollout: super::delivery_review::no_rollout(result),
        ..PullWait::new(url, false, rollout)
    })
}

fn requires_rollout(url: &str, note: &str) -> bool {
    !super::delivery_review::no_rollout(note)
        && (url.starts_with(HERDER_REPO)
            || url.starts_with(USERIO_REPO)
            || note
                .lines()
                .any(|l| l.trim().starts_with("Rollout required:")))
}

pub(crate) fn kept_during_work(wait: &PullWait) -> bool {
    matches!(
        wait.stage,
        Stage::Live | Stage::Acceptance | Stage::Repair | Stage::Proved
    )
}

/// Local shorthand is recognized only for the two known backfills, and only
/// if all named PRs are the same. Never infer a PR from a task description.
pub(crate) fn reported(topic: &str, note: &str) -> Option<PullWait> {
    if let Some(wait) = delivery(note) {
        return Some(wait);
    }
    let repo = match topic {
        "agent-herder" => Some(HERDER_REPO),
        "universal-userio" => Some(USERIO_REPO),
        _ => None,
    };
    let lower = note.to_ascii_lowercase();
    let mut urls = note
        .match_indices("https://github.com/")
        .filter_map(|(i, _)| crate::workflows::autopilot::pull_url(&note[i..]))
        .chain(lower.match_indices("pr ").filter_map(|(i, _)| {
            let tail = lower.get(i + 3..)?.trim_start_matches('#');
            let end = tail.bytes().take_while(u8::is_ascii_digit).count();
            let n = tail.get(..end)?.parse::<u64>().ok()?;
            (n > 0)
                .then(|| format!("{}{n}", repo.unwrap_or_default()))
                .filter(|_| repo.is_some())
        }));
    let url = urls.next()?;
    urls.all(|other| other == url).then(|| {
        let rollout = requires_rollout(&url, note);
        PullWait::new(url, false, rollout)
    })
}

/// The old hand-out used Done for a pushed PR. Pick up only recent handovers;
/// never rescan the entire lifetime of the topic for old PRs.
pub(crate) fn historical(topic: &str, task: &Task, now_ms: i64) -> Option<PullWait> {
    if task.pull_wait.is_some()
        || task.needs_owner
        || task.remind
        || task.until.as_deref().is_some_and(|until| dependency(until).is_none())
        || !matches!(
            task.goal.state,
            GoalState::Done | GoalState::Open | GoalState::Blocked
        )
    {
        return None;
    }
    let note = task.goal.note.as_deref()?;
    if task.goal.state != GoalState::Done
        && !note.starts_with("Waits, nothing to do until then:")
        && !note.starts_with("Not finished by the strongest models")
    {
        return None;
    }
    let at = super::parse_due(task.goal.at.as_deref()?)?;
    (0..=48 * 60 * 60 * 1000)
        .contains(&(now_ms - at))
        .then(|| reported(topic, note))
        .flatten()
}

fn one_pull(text: &str) -> Option<String> {
    let mut urls = text
        .match_indices("https://github.com/")
        .filter_map(|(i, _)| crate::workflows::autopilot::pull_url(&text[i..]));
    let first = urls.next()?;
    urls.all(|url| url == first).then_some(first)
}

fn dependency(until: &str) -> Option<PullWait> {
    let words = until.trim().trim_end_matches('.').to_ascii_lowercase();
    // An until condition may also require credentials, approval, or a second
    // action. Only a complete, unambiguous PR-only expression is ours to clear;
    // all other expressions remain with the ordinary planner.
    let (url, suffix) = if let Some(url) = one_pull(until) {
        let prefix = words.strip_prefix("pr ").unwrap_or(&words);
        let lower_url = url.to_ascii_lowercase();
        let suffix = prefix.strip_prefix(lower_url.as_str())?.trim();
        (url, suffix)
    } else {
        let tail = words.strip_prefix("the release with pr #")?;
        let digits: String = tail.chars().take_while(char::is_ascii_digit).collect();
        if digits.parse::<u64>().ok()? == 0 { return None; }
        let suffix = tail.strip_prefix(digits.as_str())?.trim();
        if suffix != "is live on server-100" { return None; }
        (format!("{HERDER_REPO}{digits}"), suffix)
    };
    let rollout = match suffix {
        "merged" | "is merged" | "влит" | "слит" => false,
        "merged and rolled out" | "is merged and rolled out"
        | "merged and rolled out on server-100" | "is merged and rolled out on server-100"
        | "is deployed" | "deployed" | "is live" | "is live on server-100"
        | "выложен" | "выкачен" | "слит и выложен" => true,
        _ => return None,
    };
    Some(PullWait::new(url, true, rollout))
}

/// The still-running workflow compiles its own unchecked draft and can mark
/// it ready. Show that phase without starting a second watcher for its work.
pub(crate) fn draft_check(task: &Task, now_ms: i64) -> Option<PullWait> {
    if task.goal.state != GoalState::Open
        || task.needs_owner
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

pub(crate) fn repair_wait(task: &Task) -> Option<&PullWait> {
    task.pull_wait.as_ref().filter(|w| w.stage == Stage::Repair)
}

pub(crate) fn current(task: &Task) -> Option<PullWait> {
    if !matches!(task.goal.state, GoalState::Open | GoalState::Blocked) || task.needs_owner || task.remind {
        return None;
    }
    if let Some(wait) = &task.pull_wait {
        if let Some(until) = &task.until
            && (!wait.start || !dependency(until).is_some_and(|d| d.url == wait.url && d.rollout == wait.rollout))
        {
            return None;
        }
        if crate::workflows::autopilot::pull_url(&wait.url).as_ref() == Some(&wait.url) {
            return (!matches!(
                wait.stage,
                Stage::Live | Stage::Acceptance | Stage::Proved | Stage::Merged | Stage::Repair
            ))
            .then(|| wait.clone());
        }
    }
    if let Some(until) = &task.until {
        return dependency(until);
    }
    let note = task.goal.note.as_deref()?;
    // Read back items written by older hand-out runs. Don't treat PR links in
    // task descriptions (or in arbitrary failure reports) as delivery.
    let start = note.starts_with("Waits, nothing to do until then:");
    let legacy_worker = note.starts_with("Not finished by the strongest models") || start;
    let words = note.to_lowercase();
    let says_ready = [
        "ready",
        "green",
        "checks",
        "merge",
        "rollout",
        "зелён",
        "слит",
        "влит",
        "выклад",
    ]
    .iter()
    .any(|word| words.contains(*word));
    if !legacy_worker && !(task.goal.state == GoalState::Blocked && says_ready) {
        return None;
    }
    let url = one_pull(note)?;
    let rollout = requires_rollout(&url, note);
    Some(PullWait::new(url, start, rollout))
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
    match pull["state"].as_str()? {
        "CLOSED" => Some(Reading::Repair("The PR was closed without merging")),
        "MERGED" if !wait.rollout || rolled_out => Some(Reading::Merged),
        "MERGED" => Some(Reading::Waiting(Stage::Rollout)),
        "OPEN" => {
            if pull["conflict"] == true {
                Some(Reading::Repair("The PR has a merge conflict"))
            } else if !pull["checks"]["failed"].as_array()?.is_empty() {
                Some(Reading::Repair("PR checks failed"))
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
    channel: &Channel,
    task: &Task,
    mut wait: PullWait,
    reading: Reading,
    recovery: Option<String>,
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
    let start = wait.start;
    match reading {
        Reading::Waiting(stage)
            if task.pull_wait.as_ref() == Some(&wait) && stage == wait.stage =>
        {
            return None
        }
        Reading::Waiting(stage) => {
            if task.goal.state != GoalState::Open {
                line.goal.state = Some(GoalState::Open);
                line.goal.note = task.goal.note.clone();
                line.tries = Some(task.tries);
                line.assignee = Some(String::new());
            }
            line.pull_wait = Some(PullWait { stage, ..wait });
            return Some(line);
        }
        Reading::Merged => {
            let proof = match wait.live_revision.as_deref() {
                Some(sha) => format!("PR live on running revision {sha}"),
                None if wait.rollout => "PR merged and installed".into(),
                None if super::delivery_review::no_rollout(result) => {
                    "PR merged (no rollout required)".into()
                }
                None => "PR merged (rollout not configured)".into(),
            };
            let gain = super::tree::gain(channel, task);
            let owner = gain == super::plan::Gain::Owner;
            let accepted = super::delivery_review::proved(gain, Some(&wait), result);
            // Merge-only is not an implicit waiver for a runtime change.
            let accept_now = accepted
                && (!owner
                    || wait.live_revision.is_some()
                    || super::delivery_review::no_rollout(result));
            line.goal.note = Some(format!("{proof}: {}\n{result}", wait.url));
            line.goal.state = Some(if wait.start || !accept_now {
                GoalState::Open
            } else {
                GoalState::Done
            });
            line.assignee = Some(if (wait.start || !accept_now) && task.size.is_none() {
                recovery.unwrap_or_default()
            } else {
                String::new()
            });
            if !wait.start {
                wait.stage = if owner && accept_now {
                    Stage::Proved
                } else if wait.live_revision.is_some() {
                    Stage::Live
                } else if owner {
                    Stage::Acceptance
                } else {
                    Stage::Merged
                };
                line.pull_wait = Some(wait);
            }
        }
        Reading::Repair(reason) => {
            line.goal.via = Some("pull-repair".into());
            if !wait.start {
                line.pull_wait = Some(PullWait {
                    stage: Stage::Repair,
                    ..wait.clone()
                });
            }
            let action = if wait.start {
                "Check and arrange repair of the dependency first; its rollout is still required before the original work."
            } else {
                "Continue in that PR; repair it instead of creating another."
            };
            line.goal.note = Some(format!("{reason}: {}. {action}\n{result}", wait.url));
            line.goal.state = Some(GoalState::Open);
            line.assignee = Some(if task.size.is_none() || wait.start {
                recovery.unwrap_or_default()
            } else {
                String::new()
            });
        }
    }
    if let Some(note) = &mut line.goal.note {
        note.truncate(note.floor_char_boundary(super::model::MAX_TEXT_BYTES));
    }
    line.due = Some(String::new());
    line.remind = Some(false);
    if start {
        line.until = Some(String::new());
    }
    Some(line)
}

#[cfg(test)]
#[path = "pull_wait_tests.rs"]
mod tests;
