#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemState {
    AwaitingAnswer,
    Done,
    Cancelled,
    Blocked,
    Failed,
    Active,
    /// The item goes on, but nobody waits for this chat any more: a repair starts a new one.
    Over,
    NotHandedOut,
}

/// What the item of a chat means for the chat itself. `over`: its ask has an answer or an
/// error, or its run has ended. A blocked item may hold a question about this very chat.
pub fn chat_state(item: Option<ItemState>, over: bool) -> ItemState {
    match (item, over) {
        (None, true) => ItemState::NotHandedOut,
        (None, false) => ItemState::AwaitingAnswer,
        (Some(ItemState::Active | ItemState::Failed), true) => ItemState::Over,
        (Some(state), _) => state,
    }
}

/// A chat that ended with an error rests as well as one that ended well.
pub fn at_rest(status: &Value) -> bool {
    matches!(status.as_str(), Some("idle" | "completed" | "failed" | "interrupted" | "aborted" | "stopped"))
}

/// Whether the listed status says nothing about the chat, so the record of its run decides. A chat without a tab is
/// listed "unknown", and one whose answer was delivered can stay "running" for good (31.12: none of the 311 workflow
/// chats of a day was archived).
pub fn listed_is_stale(status: &Value, answered: bool) -> bool {
    match status.as_str() {
        None | Some("unknown") => true,
        Some("running" | "busy") => answered,
        _ => false,
    }
}

/// A chat opened for one answer has nothing to wait for.
const ONE_ANSWER_MINUTES: u64 = 5;

/// How long a session of this kind stays quiet before it is archived; the setting is for the chats of handed-out items.
pub fn wait_minutes(state: ItemState, after_minutes: u64) -> u64 {
    if state == ItemState::NotHandedOut { after_minutes.min(ONE_ANSWER_MINUTES) } else { after_minutes }
}

/// A run stops its own chat when the ask fails or is dropped, and that reads as a stop. Such a hold
/// keeps every chat but a one-answer chat whose ask is over: nothing will be asked of it again.
pub fn held_stays(held: bool, over: bool, one_answer: bool) -> bool {
    held && !(over && one_answer)
}

/// Nothing more is coming from this chat: its ask got the answer, or it is a spent one-answer chat
/// that its run stopped.
pub fn finished(answered: bool, held: bool, over: bool, one_answer: bool) -> bool {
    answered || (held && over && one_answer)
}

/// Archive only a quiet, idle workflow-owned session after its configured grace period.
pub fn should_archive(
    state: ItemState,
    last_movement_ms: u64,
    busy: bool,
    owner_wrote_after_answer: bool,
    now_ms: u64,
    after_minutes: u64,
) -> bool {
    after_minutes > 0
        && !busy
        && !owner_wrote_after_answer
        && matches!(state, ItemState::Done | ItemState::Cancelled | ItemState::Over | ItemState::NotHandedOut)
        && now_ms.saturating_sub(last_movement_ms) >= wait_minutes(state, after_minutes).saturating_mul(60_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hold_keeps_all_but_a_spent_one_answer_chat() {
        for (held, over, one_answer, stays) in [
            (true, true, true, false),
            (true, false, true, true),
            (true, true, false, true),
            (false, true, true, false),
        ] {
            assert_eq!(held_stays(held, over, one_answer), stays, "{held} {over} {one_answer}");
        }
    }

    #[test]
    fn a_chat_is_finished_when_answered_or_stopped_and_spent() {
        for (answered, held, over, one_answer, expected) in [
            (true, false, false, false, true),
            (false, true, true, true, true),
            (false, false, true, true, false),
            (false, true, false, true, false),
            (false, true, true, false, false),
        ] {
            assert_eq!(finished(answered, held, over, one_answer), expected, "{answered} {held} {over} {one_answer}");
        }
    }

    #[test]
    fn archive_policy_table() {
        let after = 60;
        let now = 3_700_000;
        for (state, movement, busy, owner, minutes, expected) in [
            (ItemState::Done, 100_000, false, false, after, true),
            (ItemState::Cancelled, 100_000, false, false, after, true),
            (ItemState::AwaitingAnswer, 100_000, false, false, after, false),
            (ItemState::NotHandedOut, 100_000, false, false, after, true),
            (ItemState::NotHandedOut, 3_400_000, false, false, after, true),
            (ItemState::NotHandedOut, 3_400_001, false, false, after, false),
            (ItemState::NotHandedOut, 100_000, false, false, 0, false),
            (ItemState::Done, 3_400_000, false, false, after, false),
            (ItemState::Blocked, 100_000, false, false, after, false),
            (ItemState::Failed, 100_000, false, false, after, false),
            (ItemState::Active, 100_000, false, false, after, false),
            (ItemState::Over, 100_000, false, false, after, true),
            (ItemState::Over, 3_400_000, false, false, after, false),
            (ItemState::Done, 3_650_001, false, false, after, false),
            (ItemState::Done, 100_000, true, false, after, false),
            (ItemState::Done, 100_000, false, true, after, false),
            (ItemState::Done, 100_000, false, false, 0, false),
        ] {
            assert_eq!(
                should_archive(state, movement, busy, owner, now, minutes),
                expected,
                "{state:?}, {movement}, busy={busy}, owner={owner}, minutes={minutes}"
            );
        }
    }

    #[test]
    fn a_listed_status_gives_way_to_the_record_only_where_it_says_nothing() {
        for (status, answered, stale) in [
            (serde_json::json!("unknown"), false, true),
            (Value::Null, true, true),
            (serde_json::json!("running"), true, true),
            (serde_json::json!("busy"), true, true),
            (serde_json::json!("running"), false, false),
            (serde_json::json!("idle"), true, false),
            (serde_json::json!("waiting"), true, false),
        ] {
            assert_eq!(listed_is_stale(&status, answered), stale, "{status}, answered={answered}");
        }
    }

    #[test]
    fn a_chat_nobody_waits_for_is_over_while_its_item_goes_on() {
        use ItemState::*;
        for (item, over, expected) in [
            (Some(Active), true, Over),
            (Some(Active), false, Active),
            (Some(Failed), true, Over),
            (Some(Failed), false, Failed),
            (Some(Blocked), true, Blocked),
            (Some(Done), false, Done),
            (None, true, NotHandedOut),
            (None, false, AwaitingAnswer),
        ] {
            assert_eq!(chat_state(item, over), expected, "{item:?} {over}");
        }
    }

    /// Server-100, 29.12: chats whose turn failed (401 of an account) stayed for days.
    #[test]
    fn a_failed_chat_rests_and_a_working_or_unknown_one_does_not() {
        for (status, expected) in [("idle", true), ("failed", true), ("completed", true), ("running", false), ("busy", false), ("unknown", false)] {
            assert_eq!(at_rest(&serde_json::json!(status)), expected, "{status}");
        }
        assert!(!at_rest(&Value::Null));
    }

    #[test]
    fn a_repair_receipt_distinguishes_delivery_from_owner_input() {
        let branch = "d: you decide the next step of this one branch of the shared list \"plan\"\nGrow";
        assert_eq!(item(branch), Some(("plan", "d")));
        assert!(super::super::child_title("hand-out", None, branch).contains("plan/d"));
        assert_eq!(
            item("one: you do this one item of the shared list \"plan\".\n\nwork"),
            Some(("plan", "one"))
        );
        assert_eq!(item("work"), None);
        let messages = serde_json::json!([
            {"role":"user","id":"prompt","created":1},
            {"role":"assistant","id":"answer","created":2},
            {"role":"user","id":"repair","created":3}
        ]);
        let rows = messages.as_array().unwrap();
        assert!(owner_wrote(rows, Some("answer"), &[]));
        assert!(!owner_wrote(rows, Some("answer"), &["repair".into()]));
        assert!(!owner_wrote(rows, None, &["prompt".into(), "repair".into()]));
    }
}
use serde_json::Value;

/// The first line produced by coordination::hand_out::prompt. Ownership is checked separately.
pub fn item(prompt: &str) -> Option<(&str, &str)> {
    let first = prompt.lines().next()?;
    if let Some((id, topic)) = first.split_once(": you decide the next step of this one branch of the shared list \"") {
        return Some((topic.strip_suffix('"')?, id));
    }
    let (id, topic) = first.split_once(": you do this one item of the shared list \"")?;
    Some((topic.strip_suffix("\".")?, id))
}

/// The role the hand-out actually asked for, not a title or a model name.
pub(crate) fn work_role(prompt: &str) -> Option<crate::application::coordination::model_results::WorkRole> {
    use crate::application::coordination::model_results::WorkRole;
    let (topic, _) = item(prompt)?;
    if prompt.lines().next()?.contains(": you decide the next step of this one branch") {
        return Some(WorkRole::Planner);
    }
    let first_text = prompt.lines().nth(2).unwrap_or_default();
    if (topic == "ci-repair" && first_text.starts_with("This pull request is finished but cannot be merged: https://github.com/"))
        || prompt.contains("\n\nThe previous try did not finish it: ")
        || prompt.lines().any(|line| matches!(line, "PR conflict:" | "Failed checks:"))
    {
        return Some(WorkRole::Repairer);
    }
    Some(WorkRole::Worker)
}

pub fn owner_wrote(messages: &[Value], answer: Option<&str>, delivered: &[String]) -> bool {
    let boundary = answer
        .and_then(|id| messages.iter().find(|m| m["id"] == id && m["role"] == "assistant"))
        .and_then(super::autopilot::row_time_ms);
    messages.iter().any(|m| {
        m["role"] == "user"
            && !delivered.iter().any(|id| m["id"] == id.as_str())
            && super::autopilot::row_time_ms(m)
                .zip(boundary)
                .is_none_or(|(at, end)| at >= end)
    })
}
