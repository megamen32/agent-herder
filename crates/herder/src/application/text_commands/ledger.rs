//! What herder has done with each block, kept under the id of its answer, also over a restart: a block is started once,
//! an unknown outcome is read by its task, never run again, and a result the site refused goes again unchanged.

use serde::{Deserialize, Serialize};

/// The state of one block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Record {
    /// Herder has asked the host to run it; `task` is the durable task when the host named it.
    Started { task: Option<String> },
    /// The result message is formed and waits to be sent.
    Ready { message: String },
    /// Retry only if a fresh read still ends at this answer.
    Unsure { message: String },
    /// The result message is in the chat.
    Sent,
}

/// What herder does next with a block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action<'a> {
    /// Ask the host to run it.
    Start,
    /// Read the outcome: by the task when known, else by the key on the host. It never runs the block again.
    Read { task: Option<&'a str> },
    /// Send this result.
    Send { message: &'a str },
    Nothing,
}

/// Pure: the next action for a block with this record.
pub fn action(record: Option<&Record>) -> Action<'_> {
    match record {
        None => Action::Start,
        Some(Record::Started { task }) => Action::Read { task: task.as_deref() },
        Some(Record::Ready { message } | Record::Unsure { message }) => Action::Send { message },
        Some(Record::Sent) => Action::Nothing,
    }
}

/// How a send ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sent {
    Delivered,
    Unknown,
    /// The site or the runner refused it for now (limit, busy): the same result goes again later.
    Refused,
}

/// Pure: the record after sending `message`.
pub fn after_send(message: &str, sent: Sent) -> Record {
    match sent {
        Sent::Delivered => Record::Sent,
        Sent::Unknown => Record::Unsure { message: message.to_owned() },
        Sent::Refused => Record::Ready { message: message.to_owned() },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uncertain_sends_retry_only_when_the_same_answer_is_still_due() {
        for message in ["[Output of your block]\nexit 0", super::super::output::REMINDER] {
            let record = after_send(message, Sent::Unknown);
            assert!(matches!(&record, Record::Unsure { .. }));
            let bytes = serde_json::to_vec(&record).unwrap();
            let saved = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(action(Some(&saved)), Action::Send { message });
        }
        assert_eq!(serde_json::from_str::<Record>(r#"{"state":"sent"}"#).unwrap(), Record::Sent);
    }

    #[test]
    fn table_each_block_runs_once() {
        let started = Record::Started { task: Some("t1".into()) };
        let lost = Record::Started { task: None };
        let ready = Record::Ready { message: "[Output of your block]".into() };
        for (name, record, expected) in [
            ("new", None, Action::Start),
            ("started", Some(&started), Action::Read { task: Some("t1") }),
            ("started, its answer lost", Some(&lost), Action::Read { task: None }),
            ("ready", Some(&ready), Action::Send { message: "[Output of your block]" }),
            ("sent", Some(&Record::Sent), Action::Nothing),
        ] {
            assert_eq!(action(record), expected, "{name}");
        }
    }

    #[test]
    fn table_a_refused_result_goes_again_unchanged() {
        for (sent, expected) in [(Sent::Delivered, Record::Sent), (Sent::Refused, Record::Ready { message: "m".into() })] {
            assert_eq!(after_send("m", sent), expected, "{sent:?}");
        }
        let json = serde_json::to_string(&Record::Started { task: Some("t".into()) }).unwrap();
        assert_eq!(json, r#"{"state":"started","task":"t"}"#);
        assert_eq!(serde_json::from_str::<Record>(&json).unwrap(), Record::Started { task: Some("t".into()) });
    }
}
