//! Who chose a shared item's date. The date remains visible even when it
//! is only an agent's suggestion, not a condition for dispatch.

use super::{Channel, Gain, Task, TaskLine, parse_due, tree};
use serde::{Deserialize, Serialize};

const DAY_MS: i64 = 86_400_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DueBy {
    Owner,
    Agent,
    AgentAdvisory,
    HandOut,
}

/// Classify a tool-supplied date or one generated for its reminder. Other
/// writers (including worker answers and owner choices) set their own origin.
pub(super) fn classify(channel: &Channel, current: Option<&Task>, mut line: TaskLine, now_ms: i64) -> TaskLine {
    if !line.date_from_goal_set {
        return line;
    }
    let Some(due) = line.due.as_deref().and_then(parse_due) else { return line };
    let inherited = tree::gain(channel, &Task {
        id: line.id.clone(),
        parent: line.parent.clone().or_else(|| current.and_then(|task| task.parent.clone())),
        gain: line.gain.or_else(|| current.and_then(|task| task.gain)),
        ..Task::default()
    });
    let recorded = current.filter(|task| task.due == line.due).and_then(|task| task.due_by);
    let from_hands = super::super::hand_out::is_hands(&line.goal.from)
        && current.is_some_and(|task| task.assignee.as_ref() == Some(&line.goal.from)
            && task.goal.state == super::GoalState::Active);
    let origin = if line.owner_due.as_deref().is_some_and(|words| !words.trim().is_empty())
        || recorded == Some(DueBy::Owner)
    {
        DueBy::Owner
    } else if line.due_for_hand_out || from_hands {
        DueBy::HandOut
    } else if inherited == Gain::Owner
        && (due > now_ms.saturating_add(DAY_MS) || recorded == Some(DueBy::AgentAdvisory))
    {
        DueBy::AgentAdvisory
    } else {
        DueBy::Agent
    };
    if inherited == Gain::Owner && origin != DueBy::Owner {
        line.remind = Some(false);
    }
    line.due_by = Some(origin);
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::coordination::channel::GoalLine;

    #[test]
    fn only_a_long_unattributed_wish_date_is_advisory() {
        for (gain, words, now, expected) in [
            (Gain::Owner, None, 0, DueBy::AgentAdvisory),
            (Gain::Owner, Some("  "), 0, DueBy::AgentAdvisory),
            (Gain::Owner, Some("«после 3 января»"), 0, DueBy::Owner),
            (Gain::Owner, None, 2 * DAY_MS, DueBy::Agent),
            (Gain::Upkeep, None, 0, DueBy::Agent),
        ] {
            let line = TaskLine {
                due: Some("1970-01-04".into()), owner_due: words.map(Into::into),
                date_from_goal_set: true, remind: Some(true), gain: Some(gain),
                goal: GoalLine { from: "agent".into(), ..GoalLine::default() }, ..TaskLine::default()
            };
            let got = classify(&Channel::default(), None, line, now);
            assert_eq!(got.due_by, Some(expected));
            assert_eq!(got.remind, Some(gain != Gain::Owner || expected == DueBy::Owner));
        }
    }
}
