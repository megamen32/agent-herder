//! Recovery after an ambiguous role delivery. The chat record, not the terminal ask
//! job, owns these observations; the next send still uses the normal ask attempt key.

use super::{
    ask_queue::{Ask, Role},
    ask_run::{self, Phase, RunView},
    session_source,
};
use crate::workflows::{ask_accepted::reconcile::LATEST_LIMITATION, digest};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg(test)]
pub const RECORDED_UNKNOWN: &str = "delivery outcome unknown: receipt deadline elapsed";
pub const MAX_ATTEMPT: u32 = 4;
const PAUSES_MS: [u64; 3] = [60_000, 180_000, 480_000];
const ROLE_TIMEOUT_MS: u64 = 30 * 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Look {
    Absent,
    Present,
    Unreadable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Failure {
    CouldNotAsk,
    DidNotAnswer,
}

impl Failure {
    pub fn reason(self, role: Role) -> &'static str {
        match (self, role) {
            (Self::CouldNotAsk, Role::Leader) => "the leader could not be asked",
            (Self::CouldNotAsk, Role::Summarizer) => "the summarizer could not be asked",
            (Self::DidNotAnswer, Role::Leader) => "the leader did not answer",
            (Self::DidNotAnswer, Role::Summarizer) => "the summarizer did not answer",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Review {
    #[default]
    Normal,
    Pending,
    Failed(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Wait,
    Look,
    AskAgain,
    GiveUp(Failure),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reading {
    Look(Look),
    Answer(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recovery {
    pub key: String,
    attempt: u32,
    started_ms: u64,
    checked_ms: u64,
    absent: usize,
    seen_question: bool,
    pub answer: Option<String>,
    pub failure: Option<Failure>,
}

impl Recovery {
    pub fn for_attempt(saved: Option<&Self>, key: &str, run: &RunView) -> Option<Self> {
        if run.phase != Phase::Ended {
            return None;
        }
        let dispatch = run.dispatches.iter().find(|row| {
            row["last_error"]
                .as_str()
                .is_some_and(|text| text.starts_with("delivery outcome unknown:"))
        })?;
        let attempt = ask_run::attempt_of(run);
        if let Some(saved) = saved.filter(|saved| saved.key == key && saved.attempt == attempt) {
            return Some(saved.clone());
        }
        let started_ms = dispatch["failed_at"].as_u64().unwrap_or(run.updated_ms);
        Some(Self {
            key: key.into(),
            attempt,
            started_ms,
            checked_ms: started_ms,
            absent: 0,
            seen_question: false,
            answer: None,
            failure: None,
        })
    }

    /// The next look is due after the scheduled pause or when the role's own clock runs out.
    pub fn due(&self, now: u64) -> Decision {
        let delay = PAUSES_MS[self.absent.min(2)];
        if self.answer.is_some()
            || self.failure.is_some()
            || (now < self.checked_ms.saturating_add(delay) && !self.expired(now))
        {
            Decision::Wait
        } else {
            Decision::Look
        }
    }

    fn expired(&self, now: u64) -> bool {
        now.saturating_sub(self.started_ms) >= ROLE_TIMEOUT_MS
    }

    /// A due look decides against the current history, not a stale absence. An unreadable
    /// history cannot authorize a duplicate. A visible question is never asked again.
    pub fn observed(mut self, reading: Reading, now: u64) -> (Self, Decision) {
        let expired = self.expired(now);
        let decision = match reading {
            Reading::Answer(answer) => {
                self.answer = Some(answer);
                Decision::Wait
            }
            Reading::Look(look) => {
                let decision = match look {
                    _ if self.seen_question && expired => Decision::GiveUp(Failure::DidNotAnswer),
                    _ if self.seen_question => Decision::Wait,
                    Look::Absent if self.absent >= 2 && self.attempt < MAX_ATTEMPT => {
                        Decision::AskAgain
                    }
                    Look::Absent if self.absent >= 2 || expired => {
                        Decision::GiveUp(Failure::CouldNotAsk)
                    }
                    Look::Unreadable if expired => Decision::GiveUp(Failure::CouldNotAsk),
                    Look::Present if expired => Decision::GiveUp(Failure::DidNotAnswer),
                    _ => Decision::Wait,
                };
                match look {
                    Look::Absent => self.absent = (self.absent + 1).min(2),
                    Look::Present => {
                        self.absent = 0;
                        self.seen_question = true;
                    }
                    Look::Unreadable => {}
                }
                decision
            }
        };
        if let Decision::GiveUp(reason) = decision {
            self.failure = Some(reason);
        }
        self.checked_ms = now;
        (self, decision)
    }
}

/// Read the exact question from this run's window and use the same finished-turn
/// marks as the ordinary session tick. A newer user message ends the turn.
pub fn read_chat(
    page: &Value,
    status: &Value,
    ask: &Ask,
    since_ms: u64,
    sent_digest: Option<&str>,
) -> Reading {
    if !status["status"].is_string()
        || status["code"].is_string()
        || page["code"].is_string()
        || status["isError"] == true
        || page["isError"] == true
        || page["omitted"] == true
        || page["gap"] == true
        || page["truncated"] == true
    {
        return Reading::Look(Look::Unreadable);
    }
    let Some(rows) = page["messages"].as_array() else {
        return Reading::Look(Look::Unreadable);
    };
    let snapshot = session_source::translate(&ask.session, page, status).snapshot;
    let messages = &snapshot.messages;
    let in_window = |message: &super::NormalizedMessage| {
        message
            .create_time
            .is_some_and(|s| s >= since_ms as f64 / 1000.0)
    };
    let matches_prompt = |text: &str| {
        sent_digest.map_or_else(
            || text == ask.prompt,
            |wanted| digest(text.trim().as_bytes()) == wanted,
        )
    };
    if let Some(index) = messages.iter().rposition(|message| {
        message.role == super::Role::User && matches_prompt(&message.text) && in_window(message)
    }) {
        return messages[index + 1..]
            .iter()
            .take_while(|message| message.role != super::Role::User)
            .filter_map(|message| {
                let text = message.text.trim();
                let finished = message.end_turn == Some(true)
                    && message.completion_status.as_deref() == Some("finished_successfully");
                let indexed = !session_source::is_running(status)
                    && page["ended_message_ids"]
                        .as_array()
                        .is_some_and(|ids| ids.iter().any(|id| id == &message.id));
                // A native completed stop can be empty. An indexed browser
                // row without text may simply be missing its visible body.
                (message.role == super::Role::Assistant
                    && (finished || (indexed && !text.is_empty())))
                    .then(|| Reading::Answer(text.to_owned()))
            })
            .last()
            .unwrap_or(Reading::Look(Look::Present));
    }
    // The browser's public page is a latest window, not complete history. It can
    // prove absence only when it reaches back before this question could have landed.
    let covered = page["next_cursor"].is_null()
        && page["backwards_cursor"].is_null()
        && page["limitations"]
            .as_array()
            .and_then(|limits| limits.first())
            .and_then(Value::as_str)
            == Some(LATEST_LIMITATION)
        && messages.first().is_some_and(|message| !in_window(message));
    let uncertain = snapshot.omitted == Some(true) && !covered
        || rows.iter().any(|row| {
            row["role"] == "user"
                && row["text"].as_str().is_some_and(matches_prompt)
                && session_source::row_time_ms(row).is_none()
        });
    Reading::Look(if uncertain {
        Look::Unreadable
    } else {
        Look::Absent
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn start(attempt: u32) -> Recovery {
        let ask = Ask {
            key: "k".into(),
            role: Role::Leader,
            session: "s".into(),
            prompt: "p".into(),
        };
        let run = RunView {
            kind: "workflow".into(),
            request_key: String::new(),
            phase: Phase::Ended,
            args: ask_run::ask_args(&ask, attempt),
            result: Value::Null,
            dispatches: vec![json!({"last_error": RECORDED_UNKNOWN})],
            updated_ms: 0,
        };
        Recovery::for_attempt(None, "k", &run).unwrap()
    }

    #[test]
    fn unknown_role_ask_decision_table() {
        let initial = start(1);
        let (one, _) = initial
            .clone()
            .observed(Reading::Look(Look::Absent), 60_000);
        let (two, _) = one.clone().observed(Reading::Look(Look::Absent), 240_000);
        let cases = [
            (&initial, 59_999, Decision::Wait),
            (&initial, 60_000, Decision::Look),
            (&one, 239_999, Decision::Wait),
            (&one, 240_000, Decision::Look),
            (&two, 719_999, Decision::Wait),
            (&two, 720_000, Decision::Look),
        ];
        for (saved, at, expected) in cases {
            assert_eq!(saved.due(at), expected, "{saved:?} at {at}");
        }
        let capped = Recovery {
            attempt: MAX_ATTEMPT,
            ..two.clone()
        };
        let cases = [
            (&one, Look::Absent, 240_000, Decision::Wait, 2),
            (&two, Look::Absent, 720_000, Decision::AskAgain, 2),
            (&two, Look::Present, 720_000, Decision::Wait, 0),
            (&two, Look::Unreadable, 720_000, Decision::Wait, 2),
            (
                &capped,
                Look::Absent,
                720_000,
                Decision::GiveUp(Failure::CouldNotAsk),
                2,
            ),
            (
                &initial,
                Look::Unreadable,
                ROLE_TIMEOUT_MS,
                Decision::GiveUp(Failure::CouldNotAsk),
                0,
            ),
            (
                &initial,
                Look::Present,
                ROLE_TIMEOUT_MS,
                Decision::GiveUp(Failure::DidNotAnswer),
                0,
            ),
        ];
        for (saved, look, at, expected, absent) in cases {
            let (next, action) = saved.clone().observed(Reading::Look(look), at);
            assert_eq!(
                (action, next.absent),
                (expected, absent),
                "{look:?} at {at}"
            );
        }
        let (answered, action) = two.observed(Reading::Answer("verdict".into()), ROLE_TIMEOUT_MS);
        assert_eq!(action, Decision::Wait);
        assert_eq!(answered.answer.as_deref(), Some("verdict"));
        assert_eq!(answered.due(ROLE_TIMEOUT_MS + 1), Decision::Wait);
        assert_eq!(
            Failure::CouldNotAsk.reason(Role::Leader),
            "the leader could not be asked"
        );
        assert_eq!(
            Failure::DidNotAnswer.reason(Role::Summarizer),
            "the summarizer did not answer"
        );
    }

    #[test]
    fn unknown_role_ask_reads_only_its_finished_turn() {
        let ask = Ask {
            key: "k".into(),
            role: Role::Leader,
            session: "s".into(),
            prompt: "question".into(),
        };
        let user = json!({"role":"user","created":2.0,"text":"question"});
        let partial = json!({"role":"assistant","created":3.0,"text":"verdict","partial":true,"completed":3.0,"phase":"stop"});
        let answer = json!({"role":"assistant","created":4.0,"text":"verdict","completed":4.0,"phase":"stop"});
        let newer = json!({"role":"user","created":3.5,"text":"different question"});
        let cases = [
            (
                "finished",
                json!({"messages":[answer,user]}),
                "idle",
                2,
                Reading::Answer("verdict".into()),
            ),
            (
                "finished with empty text",
                json!({"messages":[user,{"role":"assistant","created":4.0,"text":"","completed":4.0,"phase":"stop"}]}),
                "idle",
                2,
                Reading::Answer(String::new()),
            ),
            (
                "indexed browser row with missing text",
                json!({"messages":[user,{"role":"assistant","id":"a","created":4.0}],"ended_message_ids":["a"]}),
                "idle",
                2,
                Reading::Look(Look::Present),
            ),
            (
                "partial",
                json!({"messages":[user,partial]}),
                "idle",
                2,
                Reading::Look(Look::Present),
            ),
            (
                "unrelated with identical text",
                json!({"messages":[user,partial,newer,answer]}),
                "idle",
                2,
                Reading::Look(Look::Present),
            ),
            (
                "still running",
                json!({"messages":[user,answer]}),
                "running",
                2,
                Reading::Look(Look::Present),
            ),
            (
                "old question",
                json!({"messages":[user,answer]}),
                "idle",
                3,
                Reading::Look(Look::Absent),
            ),
            (
                "indexed browser reply",
                json!({"messages":[user,{"role":"assistant","id":"a","created":4.0,"text":"verdict"}],"ended_message_ids":["a"]}),
                "idle",
                2,
                Reading::Answer("verdict".into()),
            ),
            (
                "legacy latest window covers delivery",
                json!({"messages":[user],"complete":false,"limitations":[LATEST_LIMITATION]}),
                "idle",
                3,
                Reading::Look(Look::Absent),
            ),
            (
                "legacy latest window does not cover delivery",
                json!({"messages":[],"complete":false,"limitations":[LATEST_LIMITATION]}),
                "idle",
                2,
                Reading::Look(Look::Unreadable),
            ),
            (
                "clipped",
                json!({"messages":[],"next_cursor":"older"}),
                "idle",
                2,
                Reading::Look(Look::Unreadable),
            ),
            (
                "failed read",
                json!({"code":"owner_read_timeout"}),
                "idle",
                2,
                Reading::Look(Look::Unreadable),
            ),
        ];
        let sent = digest("wire question".as_bytes());
        assert_eq!(
            read_chat(
                &json!({"messages":[{"role":"user","created":2.0,"text":"wire question"}]}),
                &json!({"status":"idle"}),
                &ask,
                2,
                Some(&sent)
            ),
            Reading::Look(Look::Present)
        );
        for (name, page, status, since, expected) in cases {
            assert_eq!(
                read_chat(&page, &json!({"status":status}), &ask, since, None),
                expected,
                "{name}"
            );
        }
    }
}
