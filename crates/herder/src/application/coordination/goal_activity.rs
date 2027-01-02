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

pub(super) fn attach_session(base: &str, row: &mut Value, address: &str) {
    use crate::session_link::{named_session_link, opaque_reference};
    if let Some(reference) = opaque_reference(address) {
        row["assigneeSessionRef"] = json!(reference);
    } else if let Some(link) = named_session_link(base, address) {
        row["assigneeLink"] = json!(link);
    }
}

pub(super) fn board_goal_json(topic: &str, channel: &Channel, goal: &Goal, base: &str) -> Value {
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
    if let Some(session) = value["session"].as_str().map(str::to_owned) {
        attach_session(base, &mut value, &session);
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
        let row = board_goal_json("t", &channel, legacy, "https://herder.example");
        assert_eq!(row["session"], "codex:s");
        assert_eq!(row["assigneeLink"], json!({
            "label":"codex/s","url":"https://herder.example/#/session/codex%3As"
        }));
        let personal = Goal {
            id: Some("g-other".into()),
            mark: Some("a".into()),
            ..legacy.clone()
        };
        let row = board_goal_json("t", &channel, &personal, "https://herder.example");
        assert!(row["session"].is_null());
        assert!(row["assigneeLink"].is_null());

        let mut row = json!({"id":"g-other"});
        attach_session("https://herder.example", &mut row, "session:opaque");
        assert_eq!(row["assigneeSessionRef"], "session:opaque");
        assert_eq!(row["id"], "g-other");
        assert!(row["mark"].is_null());
        assert_ne!(row["thread"], "a");
    }
}
