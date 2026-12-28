//! Hands out the items of a plan without a model, so whoever wrote it spends
//! nothing on that. Pure: what may start now and with which words, and what an
//! answer means for the item. The workflow `example.hand-out` only carries
//! them to the models and back.

use super::channel::{Channel, GoalState, Size, Standing, Task, chains, gains, standing};
use super::worker_models::{self, Place, WorkerModels};
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;

/// Every start has its own id, so a second run cannot take over an item.
const HANDS: &str = "herder-hands-";

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Start {
    pub topic: String,
    pub id: String,
    pub me: String,
    pub prompt: String,
    pub route: Vec<Place>,
    pub folder: String,
}

/// A manual request selects one project even if automatic hand-out is off.
pub fn projects<'a>(models: &'a WorkerModels, topic: Option<&'a str>, start: usize) -> Vec<(&'a str, usize)> {
    let limit = start.min(models.parallel);
    if let Some(topic) = topic {
        return vec![(topic, limit)];
    }
    models.projects.iter().filter(|(_, project)| project.hand_out).map(|(name, _)| (name.as_str(), limit)).collect()
}

/// Items to start now, at most `parallel` in work: what is good for the owner first, then the longest chain.
/// An item without a size, a folder or a place to run is left alone.
pub fn startable(channel: &Channel, topic: &str, models: &WorkerModels, parallel: usize, now_ms: i64, run: &str, follows_checks: bool) -> Vec<Start> {
    let folder = models.projects.get(topic).and_then(|project| project.folder.clone());
    let Some(folder) = folder else { return vec![] };
    let of = |wanted| move |task: &&Task| standing(channel, task, now_ms) == wanted;
    let ours = |task: &&Task| task.assignee.as_deref().is_some_and(|who| who.starts_with(HANDS));
    let busy = channel.tasks.values().filter(of(Standing::Held)).filter(ours).count();
    let (chains, gains) = (chains(channel), gains(channel));
    let mut free: Vec<(&String, &Task)> = channel.tasks.iter().filter(|(_, task)| of(Standing::Free)(task)).collect();
    free.sort_by_key(|(key, _)| (gains.get(*key).copied(), Reverse(chains.get(*key).copied())));
    let start = |(_, task): (&String, &Task)| {
        let names = worker_models::for_item(models, topic, task.size?);
        let route: Vec<Place> = worker_models::route(models, &names).into_iter().cloned().collect();
        (!route.is_empty()).then(|| Start {
            topic: topic.to_owned(),
            id: task.id.clone(),
            me: format!("{HANDS}{run}"),
            prompt: prompt(channel, topic, task, follows_checks),
            route,
            folder: folder.clone(),
        })
    };
    free.into_iter().filter_map(start).take(parallel.saturating_sub(busy)).collect()
}

/// What the worker needs and nothing else.
fn prompt(channel: &Channel, topic: &str, task: &Task, follows_checks: bool) -> String {
    let before = task.after.iter().filter_map(|id| channel.tasks.get(&id.trim().to_lowercase()));
    let left: String = before
        .filter_map(|task| Some(format!("\n- {}: {}", task.id, task.goal.note.as_deref()?)))
        .collect();
    let part = |title: &str, text: Option<&str>| text.filter(|text| !text.is_empty()).map(|text| format!("{title}{text}"));
    let parts = [
        Some(format!("{}: you do this one item of the shared list \"{topic}\".\n\n{}", task.id, task.goal.text)),
        part("Done when: ", task.goal.check.as_deref()),
        part("Results of the items before it:", Some(&left)),
        part("Said about this item earlier: ", task.goal.note.as_deref()),
        Some("Work in the current folder and follow its AGENTS.md. Do only this item. Other agents work beside you: use your own git worktree and branch for changes. One check of the result is enough. Do not ask the owner and do not change the shared list; that is done for you.".into()),
        follows_checks.then(|| "If the item ends in a PR, answer as soon as it is open and pushed, with its address (https://github.com/OWNER/REPO/pull/N) in pr. Do not wait for CI. Herder follows the checks and comes back if a check fails.".to_string()),
        Some("Answer outcome done with a result others can build on (what changed, where, the output of the check). If you could not finish, answer outcome not_done and say in result what stopped you.".into()),
    ];
    parts.into_iter().flatten().collect::<Vec<_>>().join("\n\n")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ended {
    Done,
    NotDone,
    /// No answer came. The worker may still be at it, so nobody else is sent.
    Lost,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    pub outcome: Ended,
    pub result: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Change {
    pub state: GoalState,
    pub size: Option<Size>,
    pub assignee: Option<String>,
    pub note: String,
}

/// Closed, given to stronger models, or back to whoever filed it.
pub fn change(task: &Task, answer: &Answer) -> Change {
    let result = &answer.result;
    let stronger = match task.size {
        Some(Size::S) => Some(Size::M),
        Some(Size::M) => Some(Size::L),
        Some(Size::L) | None => None,
    };
    let back = |note| Change { state: GoalState::Blocked, size: None, assignee: Some(task.goal.from.clone()), note };
    match (answer.outcome, stronger) {
        (Ended::Done, _) => Change { state: GoalState::Done, size: None, assignee: None, note: result.clone() },
        (Ended::NotDone, Some(size)) => Change { state: GoalState::Open, size: Some(size), assignee: None, note: format!("Not finished: {result}") },
        (Ended::NotDone, None) => back(format!("Not finished by the strongest models: {result}")),
        (Ended::Lost, _) => back(format!("The worker did not answer and may still be at it, check before starting it again: {result}")),
    }
}

#[cfg(test)]
mod tests {
    use super::super::channel::fold;
    use super::*;
    use crate::workflows::child_title;
    use serde_json::json;

    fn item(id: &str, more: &str) -> String {
        format!("{{\"type\":\"task\",\"id\":\"{id}\",\"from\":\"lead\",\"text\":\"do {id}\"{more}}}\n")
    }

    fn models() -> WorkerModels {
        serde_json::from_value(json!({
            "sizes": {"S": ["Dot", "GLM"], "M": ["Advice only"]},
            "projects": {"p": {"folder": "/srv/p"}},
            "places": {"GLM": {"instance": "oc", "model": "glm"}}
        }))
        .unwrap()
    }

    #[test]
    fn explicit_topics_override_opt_in_but_share_the_limit() {
        let models: WorkerModels = serde_json::from_value(json!({
            "parallel":3, "projects":{"a":{"handOut":true},"b":{},"c":{"handOut":true}}
        })).unwrap();
        for (topic, start, expected) in [
            (None, 100, vec![("a", 3), ("c", 3)]),
            (None, 2, vec![("a", 2), ("c", 2)]),
            (Some("b"), 100, vec![("b", 3)]),
            (Some("b"), 1, vec![("b", 1)]),
        ] {
            assert_eq!(projects(&models, topic, start), expected);
        }
        assert!(projects(&WorkerModels::default(), None, 100).is_empty());
    }

    fn ids(file: &str, topic: &str, parallel: usize) -> Vec<String> {
        let starts = startable(&fold(file), topic, &models(), parallel, 0, "r1", false);
        starts.into_iter().map(|start| start.id).collect()
    }

    #[test]
    fn the_pr_instruction_waits_for_a_workflow_that_follows_checks() {
        let file = item("ui", r#","size":"S""#);
        for (follows_checks, wanted) in [(false, false), (true, true)] {
            let start = &startable(&fold(&file), "p", &models(), 1, 0, "r1", follows_checks)[0];
            let said = start.prompt.contains("with its address (https://github.com/OWNER/REPO/pull/N) in pr");
            assert_eq!(said, wanted, "{follows_checks}: {}", start.prompt);
        }
    }

    #[test]
    fn only_items_that_can_run_start_and_the_longest_chain_goes_first() {
        let file = [
            item("alone", r#","size":"S""#),
            item("first", r#","size":"S""#),
            item("next", r#","size":"S","after":["first"]"#),
            item("lead-only", ""),
            item("no-place", r#","size":"M""#),
        ]
        .concat();
        assert_eq!(ids(&file, "p", 9), ["first", "alone"]);
        assert_eq!(ids(&file, "p", 1), ["first"]);
        assert!(ids(&file, "no-folder", 9).is_empty());
        let tidy = item("split", r#","size":"S","gain":"tidy""#) + &item("after-split", r#","size":"S","gain":"tidy","after":["split"]"#);
        let useful = item("page", r#","size":"S","gain":"owner""#);
        assert_eq!(ids(&(file.clone() + &tidy + &useful), "p", 9), ["page", "first", "alone", "split"], "gain outweighs a chain");
        let busy = file + &item("run", r#","size":"S","state":"active","assignee":"herder-hands-r0""#);
        assert_eq!(ids(&busy, "p", 2), ["first"]);
        assert!(ids(&busy, "p", 1).is_empty());
    }

    #[test]
    fn the_worker_gets_the_check_and_what_the_items_before_left() {
        let file = item("api", r#","state":"done","note":"PR 7""#)
            + &item("other", r#","state":"done","note":"not yours""#)
            + &item("ui", r#","size":"S","after":["API"],"check":"page opens""#);
        let start = &startable(&fold(&file), "p", &models(), 1, 0, "r1", false)[0];
        assert_eq!((start.me.as_str(), start.folder.as_str()), ("herder-hands-r1", "/srv/p"));
        for part in ["do ui", "Done when: page opens", "- api: PR 7"] {
            assert!(start.prompt.contains(part), "{part}: {}", start.prompt);
        }
        assert!(!start.prompt.contains("not yours"));
    }

    #[test]
    fn the_first_line_names_the_item_so_the_sessions_tell_themselves_apart() {
        let file = item("relay-off-reason", r#","size":"S""#);
        let start = &startable(&fold(&file), "p", &models(), 1, 0, "r1", false)[0];
        let first = start.prompt.lines().next().unwrap();
        assert!(first.starts_with("relay-off-reason:"), "{first}");
        let title = child_title("hand-out", None, &start.prompt);
        for word in ["relay", "off", "reason"] {
            assert!(title.contains(word), "{title}: {word}");
        }
    }

    #[test]
    fn what_an_answer_does_to_the_item() {
        for (size, outcome, state, next, assignee) in [
            ("S", Ended::Done, GoalState::Done, None, None),
            ("S", Ended::NotDone, GoalState::Open, Some(Size::M), None),
            ("M", Ended::NotDone, GoalState::Open, Some(Size::L), None),
            ("L", Ended::NotDone, GoalState::Blocked, None, Some("lead")),
            ("S", Ended::Lost, GoalState::Blocked, None, Some("lead")),
        ] {
            let channel = fold(&item("a", &format!(r#","size":"{size}""#)));
            let got = change(&channel.tasks["a"], &Answer { outcome, result: "why".into() });
            assert_eq!((got.state, got.size, got.assignee.as_deref()), (state, next, assignee), "{size} {outcome:?}");
            assert!(got.note.contains("why"));
        }
    }
}
