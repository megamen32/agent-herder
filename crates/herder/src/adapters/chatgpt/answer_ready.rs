use serde_json::Value;

pub const SCRIPT_NAME: &str = "herder-chatgpt-answer-ready";
pub const EVENT_NAME: &str = "answer-ready";
pub const SCRIPT_SOURCE: &str = include_str!("answer-ready.js");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnswerReady {
    pub seq: u64,
    pub conversation_id: String,
    pub message_id: Option<String>,
    pub ts: u64,
}

pub fn parse_events(value: &Value) -> (Vec<AnswerReady>, Option<u64>) {
    let events = value
        .get("events")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|event| {
            if event.get("name")?.as_str()? != EVENT_NAME
                || event.get("script")?.as_str()? != SCRIPT_NAME
            {
                return None;
            }
            let data = event.get("data")?;
            Some(AnswerReady {
                seq: event.get("seq")?.as_u64()?,
                conversation_id: data.get("conversationId")?.as_str()?.to_owned(),
                message_id: data
                    .get("messageId")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                ts: data.get("ts")?.as_u64()?,
            })
        })
        .collect();
    (events, value.get("next").and_then(Value::as_u64))
}

pub fn completion_for<'a>(
    events: &'a [AnswerReady],
    conversation_id: &str,
    after_seq: u64,
) -> Option<&'a AnswerReady> {
    events
        .iter()
        .find(|event| event.conversation_id == conversation_id && event.seq > after_seq)
}

pub fn advance_cursor(current: u64, next: Option<u64>, events: &[AnswerReady]) -> u64 {
    events
        .iter()
        .map(|event| event.seq)
        .chain(next)
        .fold(current, u64::max)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitDecision {
    Completed { seq: u64 },
    KeepWaiting,
    FallBack,
}

pub fn decide(
    events: &[AnswerReady],
    conversation_id: &str,
    cursor: u64,
    script_available: bool,
    elapsed_ms: u64,
    budget_ms: u64,
) -> WaitDecision {
    if !script_available {
        WaitDecision::FallBack
    } else if let Some(event) = completion_for(events, conversation_id, cursor) {
        WaitDecision::Completed { seq: event.seq }
    } else if elapsed_ms >= budget_ms {
        WaitDecision::FallBack
    } else {
        WaitDecision::KeepWaiting
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(seq: u64, conversation: &str) -> AnswerReady {
        AnswerReady {
            seq,
            conversation_id: conversation.into(),
            message_id: None,
            ts: 10,
        }
    }

    #[test]
    fn parse_events_tolerates_garbage_and_filters_scripts_and_names() {
        assert_eq!(parse_events(&json!(null)), (vec![], None));
        let input = json!({"next": 12, "events": [
            null, {},
            {"seq": 1, "name": "answer-ready", "script": "other", "data": {"conversationId": "a", "ts": 2}},
            {"seq": 2, "name": "other", "script": SCRIPT_NAME, "data": {"conversationId": "a", "ts": 2}},
            {"seq": -1, "name": EVENT_NAME, "script": SCRIPT_NAME, "data": {"conversationId": "a", "ts": 2}},
            {"seq": 3, "name": EVENT_NAME, "script": SCRIPT_NAME, "data": {"conversationId": "a", "messageId": "m", "ts": 9}},
            {"seq": 4, "name": EVENT_NAME, "script": SCRIPT_NAME, "data": {"conversationId": "b", "ts": 10}}
        ]});
        assert_eq!(
            parse_events(&input),
            (
                vec![
                    AnswerReady {
                        seq: 3,
                        conversation_id: "a".into(),
                        message_id: Some("m".into()),
                        ts: 9
                    },
                    event(4, "b")
                ],
                Some(12)
            )
        );
        assert_eq!(
            parse_events(&json!({"events": "bad", "next": -1})),
            (vec![], None)
        );
    }

    #[test]
    fn completion_ignores_other_conversations_and_old_sequences() {
        let events = [event(2, "a"), event(5, "b"), event(6, "a"), event(7, "a")];
        assert_eq!(completion_for(&events, "a", 2), Some(&events[2]));
        assert_eq!(completion_for(&events, "a", 7), None);
    }

    #[test]
    fn cursor_never_regresses() {
        let events = [event(12, "a"), event(9, "b")];
        assert_eq!(advance_cursor(15, Some(4), &events), 15);
        assert_eq!(advance_cursor(2, Some(4), &events), 12);
        assert_eq!(advance_cursor(2, Some(20), &events), 20);
        assert_eq!(advance_cursor(2, None, &[]), 2);
    }

    #[test]
    fn decisions_cover_unavailable_completion_timeout_and_waiting() {
        let events = [event(5, "a")];
        assert_eq!(
            decide(&events, "a", 0, false, 0, 10),
            WaitDecision::FallBack
        );
        assert_eq!(
            decide(&events, "a", 0, true, 10, 10),
            WaitDecision::Completed { seq: 5 }
        );
        assert_eq!(
            decide(&events, "a", 5, true, 10, 10),
            WaitDecision::FallBack
        );
        assert_eq!(
            decide(&events, "b", 0, true, 9, 10),
            WaitDecision::KeepWaiting
        );
    }
}
