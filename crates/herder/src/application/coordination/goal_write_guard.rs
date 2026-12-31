//! Atomic transitions for a producer that can either queue work or do it directly.

use super::{GoalState, Task, TaskLine};
use serde::Deserialize;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Guard {
    FileOnce,
    CancelUnheld,
}

impl Guard {
    /// Checked under the same topic lock as the write, never against a stale read.
    pub(super) fn allows(self, current: Option<&Task>, line: &TaskLine) -> Result<bool, &'static str> {
        match (self, line.goal.state) {
            (Self::FileOnce, Some(GoalState::Open | GoalState::Cancelled)) => Ok(current.is_none()),
            (Self::CancelUnheld, Some(GoalState::Cancelled)) => Ok(current.is_some_and(|task| {
                task.goal.from == line.goal.from
                    && task.goal.state == GoalState::Open
                    && task.assignee.as_deref().is_none_or(str::is_empty)
            })),
            _ => Err("invalid_goal_write_guard"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_missing_item_is_filed_and_only_unheld_open_work_is_cancelled() {
        let mut line = TaskLine::default();
        line.goal.from = "producer".into();
        line.goal.state = Some(GoalState::Open);
        let mut task = Task::default();
        task.goal.from = line.goal.from.clone();
        task.goal.state = GoalState::Done;
        assert_eq!(Guard::FileOnce.allows(None, &line), Ok(true));
        assert_eq!(Guard::FileOnce.allows(Some(&task), &line), Ok(false));
        line.goal.state = Some(GoalState::Cancelled);
        assert_eq!(Guard::FileOnce.allows(Some(&task), &line), Ok(false));
        assert_eq!(Guard::FileOnce.allows(None, &line), Ok(true));
        assert_eq!(Guard::CancelUnheld.allows(None, &line), Ok(false));
        for state in [GoalState::Open, GoalState::Active, GoalState::Blocked, GoalState::Done, GoalState::Cancelled] {
            task.goal.state = state;
            task.assignee = None;
            assert_eq!(Guard::CancelUnheld.allows(Some(&task), &line), Ok(state == GoalState::Open));
        }
        task.goal.state = GoalState::Open;
        task.assignee = Some("worker".into());
        assert_eq!(Guard::CancelUnheld.allows(Some(&task), &line), Ok(false));
        task.assignee = None;
        line.goal.from = "other".into();
        assert_eq!(Guard::CancelUnheld.allows(Some(&task), &line), Ok(false));
    }
}
