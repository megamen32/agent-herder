//! Every turn of an OpenCode child that its parent may still wait for. Reading
//! only the newest turn lost a turn that ended just before the next one began
//! (live 29.12: one of two quick turns was never reported). The outbox key of
//! a turn makes each report happen once, however often the turn is read.
use herder::{
    adapters::opencode::read::OpenCodeMessage,
    application::scoped_stop::NativeTurn,
};

/// Pure: turns oldest first. Earlier turns that ended at `since_ms` or later,
/// all of them, as a turn left out here would never be reported;
/// then the newest turn as `opencode_native_turn` sees it (also while it runs).
pub(super) fn opencode_recent_turns(
    messages: &[OpenCodeMessage],
    busy: bool,
    since_ms: u64,
) -> Vec<NativeTurn> {
    let mut users: Vec<_> = messages.iter().filter(|message| message.role == "user").collect();
    users.sort_by(|a, b| a.created.total_cmp(&b.created).then_with(|| a.id.cmp(&b.id)));
    let Some((newest, earlier)) = users.split_last() else {
        return Vec::new();
    };
    let since = since_ms as f64;
    let mut turns: Vec<_> = earlier
        .iter()
        .filter(|user| ended_at(messages, user).is_some_and(|ended| ended >= since))
        .filter_map(|user| super::opencode_native_turn(messages, false, Some(&user.id)))
        .filter(|turn| turn.status.terminal())
        .collect();
    turns.push(super::opencode_native_turn(messages, busy, Some(&newest.id)).unwrap_or(
        NativeTurn {
            turn_id: newest.id.clone(),
            status: herder::application::scoped_stop::NativeTurnStatus::Running,
            last_assistant: None,
            failure: None,
        },
    ));
    turns
}

/// Pure: when the turn of `user` ended, by its latest finished reply.
fn ended_at(messages: &[OpenCodeMessage], user: &OpenCodeMessage) -> Option<f64> {
    let next_user = messages
        .iter()
        .filter(|message| message.role == "user" && message.created > user.created)
        .map(|message| message.created)
        .min_by(f64::total_cmp);
    messages
        .iter()
        .filter(|message| message.role == "assistant" && message.created >= user.created)
        .filter(|message| match message.parent_id.as_deref() {
            Some(parent) => parent == user.id,
            None => next_user.is_none_or(|next| message.created < next),
        })
        .filter_map(|message| message.completed)
        .max_by(f64::total_cmp)
}

/// Pure: a reply broken off by a person or a restart, not refused by a provider.
pub(super) fn aborted(error: &serde_json::Value) -> bool {
    error["type"] == "aborted"
}

#[cfg(test)]
mod tests {
    use super::*;
    use herder::application::scoped_stop::NativeTurnStatus;
    use serde_json::json;

    fn user(id: &str, created: f64) -> OpenCodeMessage {
        OpenCodeMessage {
            id: id.into(), parent_id: None, input_message_ids: None, execution_turn_id: None, model: None, role: "user".into(), text: "work".into(), created,
            completed: None, partial: None, phase: None, running_tool: false, activity: created, error: None,
        }
    }

    fn reply(id: &str, parent: &str, created: f64, completed: Option<f64>) -> OpenCodeMessage {
        OpenCodeMessage {
            id: id.into(), parent_id: Some(parent.into()), input_message_ids: None, execution_turn_id: None, model: None, role: "assistant".into(), text: format!("answer {id}"),
            created, completed, partial: completed.map(|_| false), phase: completed.map(|_| "stop"),
            running_tool: false, activity: completed.unwrap_or(created), error: None,
        }
    }

    fn ids(turns: &[NativeTurn]) -> Vec<(String, NativeTurnStatus)> {
        turns.iter().map(|turn| (turn.turn_id.clone(), turn.status.clone())).collect()
    }

    #[test]
    fn table_two_quick_turns_are_both_read_and_an_old_one_is_not_replayed() {
        use NativeTurnStatus::{Completed, Running};
        let first_ended = vec![user("u1", 1_000.0), reply("a1", "u1", 1_100.0, Some(1_500.0))];
        let second_running = [first_ended.clone(), vec![user("u2", 1_600.0), reply("a2", "u2", 1_700.0, None)]].concat();
        let second_ended = [first_ended.clone(), vec![user("u2", 1_600.0), reply("a2", "u2", 1_700.0, Some(1_900.0))]].concat();
        for (label, messages, busy, since, expected) in [
            ("one ended turn", first_ended.clone(), false, 0, vec![("u1", Completed)]),
            ("the next one runs already", second_running.clone(), true, 0, vec![("u1", Completed), ("u2", Running)]),
            ("both ended before the read", second_ended.clone(), false, 0, vec![("u1", Completed), ("u2", Completed)]),
            ("the first ended before the window", second_ended.clone(), false, 1_501, vec![("u2", Completed)]),
            ("the first ended just in the window", second_ended, false, 1_500, vec![("u1", Completed), ("u2", Completed)]),
            ("nothing yet", vec![user("u1", 1_000.0)], false, 0, vec![("u1", Running)]),
        ] {
            let expected: Vec<_> = expected.into_iter().map(|(id, status)| (id.to_owned(), status)).collect();
            assert_eq!(ids(&opencode_recent_turns(&messages, busy, since)), expected, "{label}");
        }
    }

    #[test]
    fn earlier_turns_are_not_dropped() {
        let mut messages = Vec::new();
        for index in 0..20u32 {
            let at = f64::from(index) * 100.0 + 1_000.0;
            messages.push(user(&format!("u{index:02}"), at));
            messages.push(reply(&format!("a{index:02}"), &format!("u{index:02}"), at + 10.0, Some(at + 50.0)));
        }
        let turns = opencode_recent_turns(&messages, false, 0);
        assert_eq!(turns.len(), 20);
        assert_eq!(turns.last().unwrap().turn_id, "u19");
        assert_eq!(turns[0].turn_id, "u00");
    }

    #[test]
    fn an_unfinished_newest_turn_stays_open_when_busy_flag_lags() {
        let turns = opencode_recent_turns(&[user("u1", 1_000.0)], false, 0);
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].status, NativeTurnStatus::Running);
    }

    #[test]
    fn table_a_stopped_reply_is_a_stop_not_a_failure() {
        for (error, aborted_reply) in [
            (json!({"type": "aborted", "message": "Step interrupted"}), true),
            (json!({"type": "unrecognized_provider", "message": "no"}), false),
            (json!({"statusCode": 401}), false),
        ] {
            assert_eq!(aborted(&error), aborted_reply, "{error}");
            let mut answer = reply("a1", "u1", 1_100.0, Some(1_200.0));
            answer.phase = None;
            answer.error = Some(error);
            let turn = super::super::opencode_native_turn(&[user("u1", 1_000.0), answer], false, None).unwrap();
            if aborted_reply {
                assert_eq!(turn.status, NativeTurnStatus::Interrupted);
                assert_eq!(turn.failure, None, "a stop is reported as stopped, not as a provider failure");
            } else {
                assert_eq!(turn.status, NativeTurnStatus::Failed);
            }
        }
    }
}
