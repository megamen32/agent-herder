use super::super::channel::{Channel, GoalLine, GoalState, Task, TaskLine};
use super::super::{hand_out, lessons};

/// The answer of a started worker, as a change of its item. Only while the
/// worker holds it: a repeated answer must not raise the size twice.
pub(super) fn answered(channel: &Channel, line: TaskLine, answer: Option<&hand_out::Answer>, expected: Option<&str>, now_ms: i64) -> TaskLine {
    let mine = |task: &&Task| task.assignee.as_deref() == Some(line.goal.from.as_str());
    let task = channel.tasks.get(&line.id.trim().to_lowercase()).filter(mine);
    let Some((task, answer)) = task.zip(answer) else { return line };
    let without_gpt = answer.gpt_refused.then_some(true).or(line.without_gpt);
    let worker_lost = answer.outcome == hand_out::Ended::Lost;
    // The edit can also land after the worker replied (for example during PR checks).
    // Compare under the topic lock; never save the old answer or count it as a failed try.
    if expected.is_some_and(|version| {
        version != hand_out::brief_revision(&task.goal.text, task.goal.check.as_deref())
    }) {
        if task.goal.state != GoalState::Active {
            return line;
        }
        // A lost worker may still be running on the old brief. Ask the author to
        // check before handing it out again rather than dropping the hold silently.
        let (state, note, assignee) = if worker_lost {
            (GoalState::Blocked, Some("The worker did not answer and may still be at it; check before starting it again.".into()), task.goal.from.clone())
        } else {
            (GoalState::Open, task.goal.note.clone(), String::new())
        };
        let goal = GoalLine { state: Some(state), note, ..line.goal };
        return TaskLine { goal, assignee: Some(assignee), without_gpt, ..line };
    }
    // A planner's answer on a branch or an item put off `until` is a decision,
    // not proof of work. A lost planner (no brief revision) keeps its normal retry.
    if (!worker_lost || expected.is_none()) && (super::super::channel::tree::branch(channel, task) || task.until.is_some()) {
        let mut goal = line.goal;
        if task.goal.state == super::super::channel::GoalState::Active {
            goal.state = Some(super::super::channel::GoalState::Open);
            if task.needs_owner || task.due.as_deref().and_then(super::super::channel::parse_due).is_some_and(|due| due > now_ms) {
                goal.note = task.goal.note.clone();
            } else {
                goal.note = Some(answer.result.clone());
            }
        }
        return TaskLine { goal, assignee: Some(String::new()), without_gpt, ..line };
    }
    use super::super::channel::{delivery_review, pull_wait::{self, Stage}};
    let mut pull_wait = None;
    let mut change = hand_out::change(task, answer, now_ms);
    if answer.outcome == hand_out::Ended::Done {
        let accepting = task.pull_wait.as_ref().filter(|w| matches!(w.stage, Stage::Live | Stage::Acceptance | Stage::Proved));
        pull_wait = accepting.is_none().then(|| pull_wait::delivery(&answer.result)).flatten();
        let missing_pr = accepting.is_none()
            && match answer.checked {
                Some(checked) => checked != hand_out::Checked::NoCode,
                None => hand_out::pr_ask(answer.outcome, None, &answer.result).is_some(),
            };
        if pull_wait.is_some() {
            // The common path ends its turn at the pushed PR; CI and rollout
            // are read in the existing mailbox pass, not in this worker.
            change.state = GoalState::Open;
            change.assignee = Some(String::new());
            change.due = Some(String::new());
        } else if missing_pr || !delivery_review::proved(super::super::channel::tree::gain(channel, task), accepting, &answer.result) {
            // A code report without a PR, or an unproved live report, is not done.
            let why = if missing_pr {
                "No PR was reported: find the existing branch and open its PR, or report no repository changes with checked: no_code."
            } else {
                "Live acceptance not yet proved."
            };
            change.state = GoalState::Open;
            change.assignee = Some(String::new());
            change.due = chrono::DateTime::from_timestamp_millis(now_ms.saturating_add(60 * 60 * 1000)).map(|at| at.to_rfc3339());
            change.note = format!("{why}\n{}\n{}", change.note, task.goal.note.as_deref().unwrap_or(""));
            change.note.truncate(change.note.floor_char_boundary(super::super::channel::MAX_TEXT_BYTES));
        } else if let Some(wait) = accepting {
            // Keep the worker's original delivery report for the scope review.
            change.note = format!("{}\n{}", answer.result, task.goal.note.as_deref().unwrap_or(""));
            change.note.truncate(change.note.floor_char_boundary(super::super::channel::MAX_TEXT_BYTES));
            pull_wait = Some(wait.clone());
        }
    }
    let trial = task.trial.as_ref().map(|trial| lessons::end(trial, hand_out::tried(answer, &change), answer.again, now_ms));
    let goal = GoalLine { state: Some(change.state), note: Some(change.note), ..line.goal };
    // The unchecked draft is herder's own recheck timer. A lost worker's
    // safety pause or a provider's quota hold is not a check wait.
    let due_for_hand_out = if change.due.is_some() {
        answer.outcome == hand_out::Ended::Unchecked
    } else {
        line.due_for_hand_out
    };
    let due = change.due.or(line.due);
    TaskLine { size: change.size, assignee: change.assignee, due, due_for_hand_out, trial, tries: change.tries, without_gpt, pull_wait, goal, ..line }
}
