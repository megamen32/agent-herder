//! Turn start of an admitted synchronous input, decided from one `readSessionEvents` page.
//! Port of the event pass of TS `waitForTurnStart`: only an event whose payload names the exact
//! input decides; `turn.started` and `turn.completed` start it, `turn.failed` fails it.
use serde_json::Value;

/// What the events decide for one admitted input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnStart {
    /// The turn started (or completed); the native turn id when the event carries one.
    Started(Option<String>),
    /// The turn failed after the admission. The input must not be sent again.
    Failed,
    /// No decisive event yet.
    Pending,
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.trim().is_empty())
}

/// The first decisive event for `input`, in page order, as TS scans them.
pub fn decide(events: &[Value], input: &str) -> TurnStart {
    for event in events {
        let payload = &event["payload"];
        if text(&payload["inputId"]) != Some(input) {
            continue;
        }
        match event["type"].as_str() {
            Some("turn.started" | "turn.completed") => {
                let turn = text(&event["turnId"]).or_else(|| text(&payload["turnId"]));
                return TurnStart::Started(turn.map(str::to_owned));
            }
            Some("turn.failed") => return TurnStart::Failed,
            _ => {}
        }
    }
    TurnStart::Pending
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(kind: &str, input: &str, turn: Option<&str>) -> Value {
        json!({"type": kind, "turnId": turn, "payload": {"inputId": input}})
    }

    #[test]
    fn only_an_event_for_the_exact_input_decides() {
        let page = [event("turn.started", "other", Some("t0")), event("turn.started", "i1", Some("t1"))];
        assert_eq!(decide(&page, "i1"), TurnStart::Started(Some("t1".into())));
        assert_eq!(decide(&[event("turn.started", "other", None)], "i1"), TurnStart::Pending);
        assert_eq!(decide(&[], "i1"), TurnStart::Pending);
    }

    #[test]
    fn started_completed_and_failed_decide_and_other_types_wait() {
        assert_eq!(decide(&[event("turn.completed", "i1", None)], "i1"), TurnStart::Started(None));
        assert_eq!(decide(&[event("turn.failed", "i1", None)], "i1"), TurnStart::Failed);
        assert_eq!(decide(&[event("turn.steerQueued", "i1", None)], "i1"), TurnStart::Pending);
    }
}
