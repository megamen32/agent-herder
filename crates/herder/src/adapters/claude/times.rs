//! When the messages of a claude.ai session were said.
use serde_json::{Value, json};

/// Pure: when an event happened, by its own word or else by the server's.
pub(super) fn said_at(event: &Value) -> Option<String> {
    [&event["payload"]["timestamp"], &event["created_at"]].into_iter().find_map(Value::as_str).map(str::to_owned)
}

pub(super) fn timed(mut message: Value, time: Option<String>) -> Value {
    if let Some(time) = time {
        message["timestamp"] = json!(time);
    }
    message
}

/// Pure: the newest-first walk meets the event that ends a turn before the last words of that turn. `pending` holds
/// how the turn ended (true: with an error) until those words are met; what the user said belongs to another turn.
pub(super) fn ended(pending: &mut Option<bool>, mut message: Value) -> Value {
    if message["role"] == "user" {
        *pending = None;
    } else if let Some(failed) = pending.take() {
        message["endTurn"] = json!(true);
        message["completionStatus"] = json!(if failed { "failed" } else { "finished_successfully" });
    }
    message
}

/// Pure: a transcript whose every message has its time says so.
pub(super) fn time_coverage(messages: &[Value]) -> &'static str {
    let timed = messages.iter().filter(|message| message["timestamp"].is_string()).count();
    if timed == 0 {
        "none"
    } else if timed < messages.len() {
        "partial"
    } else {
        "native"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_the_events_own_time_wins_over_the_servers() {
        for (event, expected) in [
            (json!({"payload":{"timestamp":"own"},"created_at":"server"}), Some("own")),
            (json!({"payload":{},"created_at":"server"}), Some("server")),
            (json!({"payload":{"timestamp":5},"created_at":"server"}), Some("server")),
            (json!({"payload":{}}), None),
        ] {
            assert_eq!(said_at(&event).as_deref(), expected, "{event}");
        }
    }

    #[test]
    fn a_message_without_a_time_stays_as_it_is() {
        assert_eq!(timed(json!({"id":"a"}), Some("t".into())), json!({"id":"a","timestamp":"t"}));
        assert_eq!(timed(json!({"id":"a"}), None), json!({"id":"a"}));
    }

    #[test]
    fn table_coverage_is_what_the_messages_have() {
        let (with, without) = (json!({"timestamp":"t"}), json!({"id":"a"}));
        for (messages, expected) in [
            (vec![], "none"),
            (vec![without.clone()], "none"),
            (vec![with.clone(), without], "partial"),
            (vec![with.clone(), with], "native"),
        ] {
            assert_eq!(time_coverage(&messages), expected, "{messages:?}");
        }
    }
}
