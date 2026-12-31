//! Thread identity and the recent personal-goal projection for the progress board.
use super::{goal_json, Channel, Goal, GoalLine, GoalState};
use crate::application::coordination::channel::{goal_key, parse_due};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub(super) const DAY_MS: i64 = 24 * 60 * 60 * 1000;

pub(super) fn goal_thread(mark: Option<&str>, session: Option<&str>) -> Option<String> {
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

/// Only callers without a mark fall back to a unique exact session match.
/// A marked thread cannot take over an older goal or another marked thread.
pub(super) fn personal_line(channel: &Channel, mut line: GoalLine, marked: bool) -> GoalLine {
    if marked
        || channel
            .goals
            .contains_key(&goal_key(&line.from, line.thread.as_deref()))
    {
        return line;
    }
    if let Some(session) = line.session.as_deref().filter(|s| !s.is_empty()) {
        let mut matches = channel
            .goals
            .values()
            .filter(|goal| goal.from == line.from && goal.session.as_deref() == Some(session));
        if let Some(goal) = matches.next().filter(|_| matches.next().is_none()) {
            line.thread.clone_from(&goal.thread);
        }
    }
    line
}

pub(super) fn collision_hint(channel: &Channel, line: &GoalLine) -> Option<&'static str> {
    if line.thread.is_some() || line.session.as_deref().is_some_and(|s| !s.is_empty()) {
        return None;
    }
    let previous = channel.goals.get(&line.from)?;
    (previous.state.open() && line.text.as_ref().is_some_and(|text| *text != previous.text))
        .then_some("Replaced a running goal with the same me and no caller information. Use your own session ref or a distinct me in each thread.")
}

pub(super) fn recent_done(
    channel: &Channel,
    all: bool,
    now_ms: i64,
) -> impl Iterator<Item = &Goal> {
    channel
        .finished_goals
        .iter()
        .chain(channel.goals.values().filter(move |_| !all))
        .filter(move |goal| {
            goal.state == GoalState::Done
                && goal
                    .at
                    .as_deref()
                    .and_then(parse_due)
                    .is_some_and(|at| at > now_ms.saturating_sub(DAY_MS) && at <= now_ms)
        })
}

pub(super) fn board_goal_json(topic: &str, channel: &Channel, goal: &Goal, board: bool) -> Value {
    let mut value = goal_json(topic, goal);
    if board
        && goal.thread.is_none()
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
    fn only_unmarked_calls_can_reuse_a_legacy_session() {
        let channel = fold(r#"{"type":"goal","from":"dot","text":"old","session":"codex:s"}"#);
        let line = GoalLine {
            from: "dot".into(),
            thread: goal_thread(Some("a"), None),
            ..Default::default()
        };
        assert_eq!(personal_line(&channel, line.clone(), true), line);
        let line = GoalLine {
            session: Some("codex:s".into()),
            ..line
        };
        assert_eq!(personal_line(&channel, line.clone(), true), line);
        assert_eq!(personal_line(&channel, line, false).thread, None);
    }

    #[test]
    fn unidentifiable_replacement_warns_without_blocking() {
        let channel = fold(r#"{"type":"goal","from":"dot","text":"old"}"#);
        let line = GoalLine {
            from: "dot".into(),
            text: Some("next".into()),
            ..Default::default()
        };
        assert!(collision_hint(&channel, &line).is_some());
        assert!(collision_hint(&channel, &GoalLine { text: None, ..line }).is_none());
    }

    #[test]
    fn board_can_link_a_legacy_member_without_lending_its_session_to_other_threads() {
        let channel = fold(concat!(
            r#"{"type":"join","from":"dot","session":"codex:s"}"#,
            "\n",
            r#"{"type":"goal","from":"dot","text":"old"}"#,
        ));
        let legacy = &channel.goals["dot"];
        assert_eq!(
            board_goal_json("t", &channel, legacy, true)["session"],
            "codex:s"
        );
        assert!(board_goal_json("t", &channel, legacy, false)["session"].is_null());
        let thread = Goal {
            thread: goal_thread(Some("a"), None),
            ..legacy.clone()
        };
        assert!(board_goal_json("t", &channel, &thread, true)["session"].is_null());
    }
}
