//! Native send of the cold Queue handoff. The subscription `prepare` proved is the residency
//! lease; the queued write runs on it through the Writer's own path (`Writer::mutate`), so
//! the envelope, the fence and the receipt are the ones of the loaded Queue. The lease is
//! closed on every path. An unknown outcome is never repeated: the journal keeps the send
//! pending, and a repeat of the same input id is refused before the lifecycle boundary.
//! The decisions are pure (`settle`, `repeats`); this file only sequences the calls.
use super::plan::Verdict;
use super::Prepared;
use crate::adapters::zcode::cold_send::{self, Sent};
use crate::adapters::zcode::connection::queue::delivery::{Writer, hash};
use crate::application::adapter_lease::Journal;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tokio::runtime::Runtime;

/// Text of an admission-unknown verdict after the lifecycle boundary.
const UNKNOWN_SEND: &str =
    "ZCode Queue send admission is unknown: the native command may have been accepted; do not retry this input.";

/// Sends `options` on the proven subscription through the Writer's queue path, then closes the
/// subscription. A failed or unclean send is admission-unknown and stays pending in the journal.
pub fn run(
    writer: &Writer<'_>,
    rt: &Runtime,
    journal: &Journal,
    mut prepared: Prepared,
    options: &Value,
) -> Result<Value, Verdict> {
    let input = options["inputId"].as_str().unwrap_or_default();
    let sent = writer.mutate(rt, journal, &mut prepared.subscription, None, false, None, options);
    rt.block_on(prepared.close());
    settle(sent.ok(), input)
}

/// The verdict of the native send. Only an accepted receipt (`ok: true`, not refused) is
/// kept; a missing reply or any other reply is admission-unknown.
pub fn settle(reply: Option<Value>, input: &str) -> Result<Value, Verdict> {
    match reply {
        Some(reply) if cold_send::after_send(reply["ok"] == true, false) == Sent::Keep => Ok(reply),
        _ => Err(Verdict::Unknown(format!("{UNKNOWN_SEND} inputId: {input}"))),
    }
}

/// True when the journal already holds a send for this input id, whatever its outcome was.
/// The keys are `send:<hash of input>:<commitment>`, so the input id is matched by hash.
pub fn repeats(sessions: &BTreeMap<String, String>, input: &str) -> bool {
    let prefix = format!("send:{}:", hash(json!(input)));
    sessions.keys().any(|key| key.starts_with(&prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_accepted_receipt_is_kept() {
        let accepted = json!({"ok": true, "admitted": true, "inputId": "i1"});
        let cases: Vec<(Option<Value>, bool)> = vec![
            (Some(accepted), true),
            (Some(json!({"ok": false, "held": true})), false),
            (Some(json!({"admitted": true})), false),
            (Some(json!({"ok": "true"})), false),
            (None, false),
        ];
        for (reply, kept) in cases {
            assert_eq!(settle(reply.clone(), "i1").is_ok(), kept, "{reply:?}");
        }
    }

    #[test]
    fn an_unclean_send_names_the_input_and_is_unknown_not_refused() {
        let verdict = settle(None, "i9").unwrap_err();
        match verdict {
            Verdict::Unknown(reason) => {
                assert!(reason.contains("do not retry"), "{reason}");
                assert!(reason.ends_with("inputId: i9"), "{reason}");
            }
            other => panic!("expected unknown, got {other:?}"),
        }
    }

    #[test]
    fn a_repeat_is_recognised_by_the_input_hash_only() {
        let key = |input: &str| format!("send:{}:{}", hash(json!(input)), "commitment");
        let journal: BTreeMap<String, String> = [(key("i1"), "s1".to_owned())].into_iter().collect();
        let cases = [("i1", true), ("i2", false), ("", false)];
        for (input, repeated) in cases {
            assert_eq!(repeats(&journal, input), repeated, "{input:?}");
        }
        let other_kind: BTreeMap<String, String> =
            [("create:i1".to_owned(), "s1".to_owned())].into_iter().collect();
        assert!(!repeats(&other_kind, "i1"));
        assert!(!repeats(&BTreeMap::new(), "i1"));
    }
}
