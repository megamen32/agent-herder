//! Per-topic backpressure from the very same PR states used on the board.
//! Count unique written PRs, not dependent items that happen to name one.

use super::channel::{
    pull_wait::{self, Stage},
    Channel, GoalState, Task,
};
use std::collections::BTreeSet;

const JAM: usize = 8;

#[derive(Default)]
pub(super) struct Queue {
    pulls: BTreeSet<String>,
}

impl Queue {
    pub(super) fn count(&mut self, task: &Task) {
        use Stage::*;
        if task.goal.state.open()
            && !task.needs_owner
            && let Some(wait) = &task.pull_wait
            && wait.is_delivery()
            && matches!(
                wait.stage,
                Unknown | Checks | Review | Merge | Rollout | Repair
            )
        {
            self.pulls.insert(wait.url.to_ascii_lowercase());
        }
    }

    pub(super) fn from_channel(channel: &Channel) -> Self {
        let mut queue = Self::default();
        for task in channel.tasks.values().filter(|t| t.pull_wait.is_some()) {
            if !super::channel::tree::cancelled(channel, task) {
                queue.count(task);
            }
        }
        queue
    }

    pub(super) fn holds(&self, task: &Task, planner: bool) -> bool {
        self.pulls.len() >= JAM && !task.urgent && !planner && !clears(task)
    }

    pub(super) fn reason(&self, task: &Task) -> Option<String> {
        self.holds(task, false).then(|| format!(
            "В проекте {} написанных PR ещё не слиты или не выложены. Сначала — исправления и выкладка; срочное можно запустить сразу.",
            self.pulls.len(),
        ))
    }
}

pub(super) fn clears(task: &Task) -> bool {
    task.pull_wait
        .as_ref()
        .is_some_and(pull_wait::kept_during_work)
}

#[cfg(test)]
mod tests {
    use super::super::channel::fold;
    use super::*;

    #[test]
    fn only_a_projects_written_backlog_holds_normal_work() {
        let records = (1..=35).map(|id| format!(
            r#"{{"type":"task","id":"w{id}","from":"coord","text":"written","pullWait":{{"url":"https://github.com/o/r/pull/{id}","stage":"merge","start":false,"rollout":true}}}}"#
        )).collect::<Vec<_>>().join("\n");
        let c = fold(&format!(
            "{records}\n{}",
            r#"{"type":"task","id":"new","from":"coord","text":"feature"}
{"type":"task","id":"urgent","from":"coord","text":"urgent","urgent":true}
{"type":"task","id":"repair","from":"coord","text":"repair","pullWait":{"url":"https://github.com/o/r/pull/1","stage":"repair","start":false,"rollout":true}}"#
        ));
        let queue = Queue::from_channel(&c);
        assert!(queue.reason(&c.tasks["new"]).unwrap().contains("35"));
        assert!(!queue.holds(&c.tasks["urgent"], false));
        assert!(!queue.holds(&c.tasks["repair"], false));
        assert!(!Queue::default().holds(&c.tasks["new"], false));
    }
}

#[cfg(test)]
mod duplicate_tests {
    use super::*;
    use super::super::channel::fold;

    #[test]
    fn case_variants_of_one_pr_do_not_fill_the_projects_backlog() {
        let tasks = (1..=7).map(|id| format!(r#"{{"type":"task","id":"w{id}","from":"coord","text":"written","pullWait":{{"url":"https://github.com/o/r/pull/{id}","stage":"merge","start":false,"rollout":true}}}}"#)).collect::<Vec<_>>().join("\n");
        let c = fold(&format!("{tasks}\n{}", r#"{"type":"task","id":"duplicate","from":"coord","text":"same PR","pullWait":{"url":"https://github.com/O/R/pull/1","stage":"merge","start":false,"rollout":true}}
{"type":"task","id":"new","from":"coord","text":"feature"}"#));
        assert!(!Queue::from_channel(&c).holds(&c.tasks["new"], false));
    }
}
