//! The filer hears once when a hand-out can no longer reconcile its original send.
use super::{is_hands, GoalState, Task};

pub(crate) const EXHAUSTED: &str =
    "delivery outcome unknown: worker session did not confirm delivery after retries";

/// The guest preserves the host error text (and may add an Error prefix).
pub(crate) fn exhausted(note: &str) -> bool {
    note.strip_prefix("Error: ")
        .unwrap_or(note)
        .strip_prefix(EXHAUSTED)
        .is_some_and(|session| session.starts_with(": "))
}

pub(crate) fn filer<'a>(before: Option<&'a Task>, after: &Task, by: &str) -> Option<&'a str> {
    let before = before?;
    let filer = before.goal.from.as_str();
    (is_hands(by)
        && by != filer
        && before.assignee.as_deref() == Some(by)
        && before.goal.state == GoalState::Active
        && after.goal.state == GoalState::Blocked
        && after.assignee.as_deref() == Some(filer)
        && after.goal.note.as_deref().is_some_and(exhausted))
    .then_some(filer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::coordination::channel;

    #[test]
    fn only_a_current_holder_being_returned_for_exhausted_readback_wakes_its_filer() {
        let hands = "herder-hands-run-1";
        let folded = channel::fold(&format!(
            r#"{{"type":"task","id":"one","from":"filer","text":"do it","state":"active","assignee":"{hands}"}}"#
        ));
        let before = &folded.tasks["one"];
        let mut after = before.clone();
        after.goal.state = GoalState::Blocked;
        after.assignee = Some("filer".into());
        after.goal.note = Some(format!("Error: {EXHAUSTED}: session:worker"));
        assert!(exhausted(&format!("{EXHAUSTED}: session:worker")));
        assert!(!exhausted(
            "delivery outcome unknown: receipt deadline elapsed"
        ));
        assert_eq!(filer(Some(before), &after, hands), Some("filer"));
        assert_eq!(filer(Some(before), &after, "other"), None);
        assert_eq!(
            filer(Some(&after), &after, hands),
            None,
            "already returned, no second letter"
        );
        after.goal.note = Some("ordinary hand-back".into());
        assert_eq!(filer(Some(before), &after, hands), None);
    }
}
