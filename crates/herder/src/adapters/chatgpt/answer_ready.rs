use serde_json::Value;

pub const SCRIPT_NAME: &str = "herder-chatgpt-answer-ready";
pub const EVENT_NAME: &str = "answer-ready";
/// The script, with the selectors of the page put in (`dom_selectors`).
pub static SCRIPT_SOURCE: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| super::dom_selectors::fill(include_str!("answer-ready.js")));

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

// Optional observations must fit before native lease renewal. The transport is
// bounded at 30s per call; reserve three calls plus the native 60s renewal window.
pub fn owned_hint_allowed(created: bool, remaining_ms: u64) -> bool {
    created && remaining_ms > 180_000
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HintPhase {
    Empty,
    Pending,
    Finished { available: bool, matched: bool },
    Unavailable,
    Unresolved,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HintAction {
    Start,
    Keep,
    Stop,
    Consume { recheck: bool, disable: bool },
    FallBack,
    Retain,
}

pub fn hint_transport_allowed(chatgpt: bool, parallel_calls: bool) -> bool {
    chatgpt && parallel_calls
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HintRetryAction {
    Retain,
    Pause,
    Inspect,
}

/// A completed unknown attempt arms a pause. A later normal read may start
/// one inspection; explicit shutdown keeps its existing bounded settle path.
pub fn hint_retry_action<T: Ord>(
    phase: HintPhase,
    worker_active: bool,
    completed: bool,
    background: bool,
    now: T,
    not_before: Option<T>,
) -> HintRetryAction {
    if phase != HintPhase::Unresolved || worker_active {
        HintRetryAction::Retain
    } else if completed {
        HintRetryAction::Pause
    } else if background && not_before.is_none_or(|deadline| now >= deadline) {
        HintRetryAction::Inspect
    } else {
        HintRetryAction::Retain
    }
}

pub fn hint_lifecycle(
    phase: HintPhase,
    eligible: bool,
    busy: bool,
    same_binding: bool,
) -> HintAction {
    match phase {
        HintPhase::Unresolved => HintAction::Retain,
        HintPhase::Pending if eligible && busy && same_binding => HintAction::Keep,
        HintPhase::Pending => HintAction::Stop,
        HintPhase::Finished { available, matched } => HintAction::Consume {
            recheck: available && matched && eligible && busy && same_binding,
            disable: !available && same_binding,
        },
        HintPhase::Empty if eligible && busy => HintAction::Start,
        HintPhase::Unavailable if eligible && busy && !same_binding => HintAction::Start,
        HintPhase::Empty | HintPhase::Unavailable => HintAction::FallBack,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProbeAdmission {
    pub document: String,
    pub deadline_ms: u64,
}

/// Browser time is observation data; the caller supplies the finite budget.
pub(crate) fn probe_admission(
    observed: &Value,
    conversation: &str,
    budget_ms: u64,
) -> Option<ProbeAdmission> {
    let deadline_ms = observed["clockMs"]
        .as_u64()?
        .checked_add(budget_ms)
        .filter(|deadline| *deadline <= 9_007_199_254_740_991)?;
    let document = observed["documentId"].as_str().filter(|document| !document.is_empty())?;
    if observed["origin"] != "https://chatgpt.com"
        || observed["route"].as_str() != Some(conversation)
    {
        return None;
    }
    Some(ProbeAdmission { document: document.to_owned(), deadline_ms })
}

/// Only a complete, browser-bound inventory can establish exact tab absence.
/// A failed transport, a malformed row or a partial list remains unknown.
pub(crate) fn confirmed_target_absence(
    observed: Option<&Value>,
    browser: &str,
    target: u64,
) -> bool {
    let Some(observed) = observed else { return false; };
    if observed["browserId"].as_str() != Some(browser)
        || !matches!(observed["hasMore"], Value::Null | Value::Bool(false))
        || !matches!(observed["truncated"], Value::Null | Value::Bool(false))
        || !matches!(observed["partial"], Value::Null | Value::Bool(false))
        || !matches!(observed["complete"], Value::Null | Value::Bool(true))
        || !observed["nextCursor"].is_null()
    {
        return false;
    }
    let Some(tabs) = observed["tabs"].as_array() else { return false; };
    tabs.iter().all(|tab| {
        let id = tab["tabId"].as_u64().or_else(|| tab["id"].as_u64());
        id.is_some_and(|id| id != target)
            && (tab["browserId"].is_null() || tab["browserId"] == browser)
            && (tab["tabId"].is_null() || tab["id"].is_null() || tab["tabId"] == tab["id"])
    })
}

#[cfg(test)]
mod lifecycle_tests {
    use super::{HintAction, HintPhase, hint_lifecycle, owned_hint_allowed};

    #[test]
    fn hint_transport_requires_an_independent_foreground_path() {
        for (chatgpt, parallel_calls, expected) in [
            (false, false, false), (false, true, false),
            (true, false, false), (true, true, true),
        ] {
            assert_eq!(super::hint_transport_allowed(chatgpt, parallel_calls), expected);
        }
    }

    #[test]
    fn unresolved_retry_is_read_only_singleflight_and_rate_limited() {
        use super::{HintRetryAction::*, hint_retry_action};
        for (phase, worker, completed, background, now, next, expected) in [
            (HintPhase::Unresolved, false, false, true, 0_u64, None, Inspect),
            (HintPhase::Unresolved, true, false, true, 2000, Some(1000), Retain),
            (HintPhase::Unresolved, false, true, true, 2000, None, Pause),
            (HintPhase::Unresolved, false, true, false, 2000, None, Pause),
            (HintPhase::Unresolved, false, false, true, 999, Some(1000), Retain),
            (HintPhase::Unresolved, false, false, true, 1000, Some(1000), Inspect),
            (HintPhase::Unresolved, false, false, false, 1000, Some(1000), Retain),
            (HintPhase::Pending, false, false, true, 1000, None, Retain),
            (HintPhase::Empty, false, false, true, 1000, None, Retain),
            (HintPhase::Unavailable, false, false, true, 1000, None, Retain),
            (HintPhase::Finished { available: false, matched: false }, false, true, true, 1000, None, Retain),
        ] {
            assert_eq!(hint_retry_action(phase, worker, completed, background, now, next), expected);
        }
    }

    #[test]
    fn owned_hint_requires_created_target_and_lease_reserve() {
        for (created, remaining, allowed) in [
            (false, u64::MAX, false),
            (true, 0, false),
            (true, 179_999, false),
            (true, 180_000, false),
            (true, 180_001, true),
        ] {
            assert_eq!(owned_hint_allowed(created, remaining), allowed);
        }
    }

    #[test]
    fn hint_lifecycle_table() {
        use HintAction::{Consume, FallBack, Keep, Retain, Start, Stop};
        use HintPhase::{Empty, Finished, Pending, Unavailable, Unresolved};
        for (name, phase, eligible, busy, same, expected) in [
            ("start", Empty, true, true, false, Start),
            ("unowned", Empty, false, true, false, FallBack),
            ("native idle", Empty, true, false, false, FallBack),
            ("pending", Pending, true, true, true, Keep),
            ("changed binding", Pending, true, true, false, Stop),
            ("lease unavailable", Pending, false, true, true, Stop),
            ("native completed", Pending, true, false, true, Stop),
            (
                "matching hint",
                Finished {
                    available: true,
                    matched: true,
                },
                true,
                true,
                true,
                Consume {
                    recheck: true,
                    disable: false,
                },
            ),
            (
                "empty poll",
                Finished {
                    available: true,
                    matched: false,
                },
                true,
                true,
                true,
                Consume {
                    recheck: false,
                    disable: false,
                },
            ),
            (
                "stale hint",
                Finished {
                    available: true,
                    matched: true,
                },
                true,
                true,
                false,
                Consume {
                    recheck: false,
                    disable: false,
                },
            ),
            (
                "hint does not override idle",
                Finished {
                    available: true,
                    matched: true,
                },
                true,
                false,
                true,
                Consume {
                    recheck: false,
                    disable: false,
                },
            ),
            (
                "unavailable",
                Finished {
                    available: false,
                    matched: false,
                },
                true,
                true,
                true,
                Consume {
                    recheck: false,
                    disable: true,
                },
            ),
            (
                "old unavailable",
                Finished {
                    available: false,
                    matched: false,
                },
                true,
                true,
                false,
                Consume {
                    recheck: false,
                    disable: false,
                },
            ),
            (
                "cached unavailable",
                Unavailable,
                true,
                true,
                true,
                FallBack,
            ),
            ("new binding retries", Unavailable, true, true, false, Start),
            ("new but unowned", Unavailable, false, true, false, FallBack),
            (
                "unknown cannot restart",
                Unresolved,
                true,
                true,
                true,
                Retain,
            ),
            (
                "unknown keeps old ownership",
                Unresolved,
                true,
                true,
                false,
                Retain,
            ),
            (
                "unknown not released by idle or lost lease",
                Unresolved,
                false,
                false,
                false,
                Retain,
            ),
        ] {
            assert_eq!(
                hint_lifecycle(phase, eligible, busy, same),
                expected,
                "{name}"
            );
        }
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

#[cfg(test)]
mod admission_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn probe_admission_checks_clock_document_origin_and_route_without_io() {
        const LIMIT: u64 = 9_007_199_254_740_991;
        let original = json!({"clockMs":100,"documentId":"doc","origin":"https://chatgpt.com","route":"c1"});
        assert_eq!(probe_admission(&original,"c1",15_000),Some(ProbeAdmission {document:"doc".into(),deadline_ms:15_100}));
        for (field, value, allowed) in [
            ("clockMs",json!(LIMIT-15_000),true),
            ("clockMs",json!(LIMIT-14_999),false),
            ("clockMs",json!(u64::MAX),false),
            ("clockMs",Value::Null,false),
            ("clockMs",json!(-1),false),
            ("documentId",json!(""),false),
            ("documentId",Value::Null,false),
            ("origin",json!("https://other.invalid"),false),
            ("route",json!("c2"),false),
        ] {
            let mut observed=original.clone();observed[field]=value;
            assert_eq!(probe_admission(&observed,"c1",15_000).is_some(),allowed);
        }
        assert!(probe_admission(&original,"c2",15_000).is_none());
        assert!(probe_admission(&original,"c1",u64::MAX).is_none());
    }

    #[test]
    fn only_a_complete_matching_browser_inventory_proves_target_absent() {
        assert!(!confirmed_target_absence(None,"b",7));
        for (observed, absent) in [
            (json!({"browserId":"b","tabs":[]}),true),
            (json!({"browserId":"b","tabs":[{"tabId":8}]}),true),
            (json!({"browserId":"b","tabs":[{"id":8}]}),true),
            (json!({"browserId":"b","tabs":[{"tabId":7}]}),false),
            (json!({"browserId":"other","tabs":[]}),false),
            (json!({"tabs":[]}),false),
            (json!({"browserId":"b"}),false),
            (json!({"browserId":"b","tabs":[{}]}),false),
            (json!({"browserId":"b","tabs":[{"tabId":8,"id":7}]}),false),
            (json!({"browserId":"b","tabs":[{"tabId":8,"browserId":"other"}]}),false),
            (json!({"browserId":"b","tabs":[],"hasMore":true}),false),
            (json!({"browserId":"b","tabs":[],"truncated":true}),false),
            (json!({"browserId":"b","tabs":[],"partial":true}),false),
            (json!({"browserId":"b","tabs":[],"complete":false}),false),
            (json!({"browserId":"b","tabs":[],"nextCursor":"next"}),false),
        ] {
            assert_eq!(confirmed_target_absence(Some(&observed),"b",7),absent);
        }
    }
}
