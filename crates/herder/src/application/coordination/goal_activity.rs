//! Read-only activity projection over the canonical personal-goal journal.
use super::{goal_json, Channel, Goal, GoalState};
use crate::application::coordination::channel::parse_due;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

fn goal_thread(mark: Option<&str>, session: Option<&str>) -> Option<String> {
    let source = mark
        .map(|m| ("mark", m))
        .or_else(|| session.filter(|s| !s.is_empty()).map(|s| ("session", s)));
    source.map(|(kind, id)| {
        Sha256::digest(format!("{kind}\0{id}"))
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    })
}

pub(super) fn recent_done(channel: &Channel, now_ms: i64) -> impl Iterator<Item = &Goal> {
    channel.goals.values().filter(move |goal| {
        goal.state == GoalState::Done
            && goal
                .at
                .as_deref()
                .and_then(parse_due)
                .is_some_and(|at| at > now_ms.saturating_sub(DAY_MS) && at <= now_ms)
    })
}

pub(super) fn board_goal_json(topic: &str, channel: &Channel, goal: &Goal) -> Value {
    let mut value = goal_json(topic, goal);
    if let Some(thread) = goal_thread(goal.mark.as_deref(), goal.session.as_deref()) {
        value["thread"] = json!(thread);
    }
    // Only the old handwritten member slot can borrow the member's session.
    // An identified personal goal without a session never links to another chat.
    if goal
        .id
        .as_deref()
        .is_some_and(|id| id.starts_with("legacy:"))
        && goal.session.is_none()
        && let Some(session) = channel
            .members
            .get(&goal.from)
            .and_then(|member| member.session.as_deref())
    {
        value["session"] = json!(session);
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::coordination::channel::fold;

    #[test]
    fn caller_marks_are_stable_across_session_discovery() {
        assert_eq!(
            goal_thread(Some("a"), None),
            goal_thread(Some("a"), Some("s"))
        );
        assert_ne!(goal_thread(Some("a"), None), goal_thread(Some("b"), None));
        assert_ne!(goal_thread(None, Some("a")), goal_thread(Some("a"), None));
        assert_eq!(goal_thread(None, Some("")), None);
    }

    #[test]
    fn board_can_link_legacy_member_without_lending_its_session_to_other_goals() {
        let channel = fold(concat!(
            r#"{"type":"join","from":"dot","session":"codex:s"}"#,
            "\n",
            r#"{"type":"goal","from":"dot","text":"old"}"#,
        ));
        let legacy = &channel.goals["dot"];
        assert_eq!(board_goal_json("t", &channel, legacy)["session"], "codex:s");
        let personal = Goal {
            id: Some("g-other".into()),
            mark: Some("a".into()),
            ..legacy.clone()
        };
        let row = board_goal_json("t", &channel, &personal);
        assert!(row["session"].is_null());
        assert_eq!(row["id"], "g-other");
        assert!(row["mark"].is_null());
        assert_ne!(row["thread"], "a");
    }
}
