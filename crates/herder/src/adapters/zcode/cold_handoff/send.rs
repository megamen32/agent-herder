//! Native send of the cold Queue handoff, inside the journal fence. `write_serve` opens the
//! fence under the request's envelope key, and `run` sends on the lease that `prepare` proved
//! and closes it on every path. The lease is the only residency authority; nothing here
//! reads the journal lock. The decisions are pure (`gate`, `settle`, `settle_fence`,
//! `repeats`); this file only sequences the calls.
use super::plan::Verdict;
use super::Prepared;
use crate::adapters::external_registry::Backend;
use crate::adapters::zcode::cold_send::{self, Sent};
use crate::adapters::zcode::connection::queue::delivery::{Authority, Writer, hash};
use crate::adapters::zcode::write_route;
use crate::application::adapter_lease::Phase;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tokio::runtime::Runtime;

/// Text of an admission-unknown verdict after the lifecycle boundary.
const UNKNOWN_SEND: &str =
    "ZCode Queue send admission is unknown: the native command may have been accepted; do not retry this input.";
/// The fence ran the send but did not settle the journal: the outcome is not provable.
const UNSETTLED: &str =
    "ZCode Queue send was not recorded in the adapter journal: the outcome is unknown; do not retry this input.";

/// Whether the closed journal lets a cold send start. Each refusal names its reason; a refusal
/// here crosses no lifecycle boundary.
pub fn gate(
    owner: Backend,
    journal_generation: u64,
    phase: Phase,
    pending: Option<&str>,
    generation: u64,
) -> Result<(), String> {
    if !write_route::writable(owner, journal_generation, generation) {
        return Err(format!(
            "ZCode журнал принадлежит другому владельцу или поколению (журнал {owner:?}, поколение {journal_generation}; процесс {generation}): команда не отправлена."
        ));
    }
    if phase != Phase::Active {
        return Err(format!("ZCode журнал в фазе {phase:?}, а не Active: команда не отправлена."));
    }
    match pending {
        Some(_) => Err("В журнале ZCode есть неподтверждённая отправка другого входа: команда не отправлена.".to_owned()),
        None => Ok(()),
    }
}

/// Sends `options` on the proven lease: the queued write is staged and its native command run
/// through the Writer's own steps, then the lease is closed. A failed or unclean send is
/// admission-unknown and stays pending in the journal.
pub fn run(
    writer: &Writer<'_>,
    rt: &Runtime,
    journal: &crate::application::adapter_lease::Journal,
    mut prepared: Prepared,
    options: &Value,
) -> Result<Value, Verdict> {
    let input = options["inputId"].as_str().unwrap_or_default();
    let reply = writer
        .stage(rt, journal, &mut prepared.subscription, Authority::Prepared(&prepared.before), false, None, options)
        .ok()
        .and_then(|staged| writer.native(rt, &mut prepared.subscription, &staged).ok())
        .map(|(_, reply, _)| reply);
    rt.block_on(prepared.close());
    settle(reply, input)
}

/// The verdict of the native send. Only an accepted receipt (`ok: true`, not refused) is
/// kept, and a proven native refusal is a refusal with its reason; a missing reply or any
/// other reply is admission-unknown.
pub fn settle(reply: Option<Value>, input: &str) -> Result<Value, Verdict> {
    match reply {
        Some(reply) if reply["rejected"].is_string() => {
            Err(Verdict::Refused(reply["rejected"].as_str().unwrap_or_default().to_owned()))
        }
        Some(reply) if cold_send::after_send(reply["ok"] == true, false) == Sent::Keep => Ok(reply),
        _ => Err(Verdict::Unknown(format!("{UNKNOWN_SEND} inputId: {input}"))),
    }
}

/// What the journal fence settled for a cold send.
#[derive(Debug)]
pub enum Settled {
    /// Accepted natively and recorded: the reply is the Writer's.
    Accepted(Value),
    /// Refused before the lifecycle boundary, or refused by the native server without a turn:
    /// nothing ran, so the mark is cleared.
    Absent(String),
    /// Unknown after the boundary, or not provably recorded: the input stays pending.
    Pending(Verdict),
    /// The fence did not run the send (the journal changed under the lock): nothing crossed.
    Unfenced,
}

/// Pure settlement of one fenced cold send. `stored` says whether `Store::send` recorded the
/// fence; `outcome` is what the effect produced, `None` when the effect never ran.
pub fn settle_fence(stored: bool, outcome: Option<Result<Value, Verdict>>) -> Settled {
    match (stored, outcome) {
        (true, Some(Ok(reply))) => Settled::Accepted(reply),
        (false, Some(Err(Verdict::Refused(reason)))) => Settled::Absent(reason),
        (_, Some(Err(verdict))) => Settled::Pending(verdict),
        (_, Some(Ok(_))) => Settled::Pending(Verdict::Unknown(UNSETTLED.to_owned())),
        (_, None) => Settled::Unfenced,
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
    fn a_native_refusal_keeps_its_reason() {
        let refused = settle(Some(json!({"ok": false, "rejected": "modelUnavailable"})), "i1");
        assert!(matches!(refused, Err(Verdict::Refused(reason)) if reason == "modelUnavailable"));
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

    #[test]
    fn a_closed_journal_names_its_reason_before_any_lifecycle_call() {
        let owned = |owner, generation, phase, pending| gate(owner, generation, phase, pending, 1);
        assert!(owned(Backend::Rust, 1, Phase::Active, None).is_ok());
        let cases = [
            (owned(Backend::Ts, 1, Phase::Active, None), "владельцу или поколению"),
            (owned(Backend::Rust, 2, Phase::Active, None), "владельцу или поколению"),
            (owned(Backend::Rust, 1, Phase::Draining, None), "Draining"),
            (owned(Backend::Rust, 1, Phase::Active, Some("send:x")), "неподтверждённая отправка"),
        ];
        for (outcome, expected) in cases {
            let reason = outcome.expect_err("a closed journal refuses");
            assert!(reason.contains(expected), "{reason}");
            assert!(reason.ends_with("команда не отправлена."), "{reason}");
        }
    }

    #[test]
    fn a_fence_settles_by_what_crossed_and_what_was_recorded() {
        let accepted = json!({"ok": true, "admitted": true});
        assert!(matches!(settle_fence(true, Some(Ok(accepted))), Settled::Accepted(_)));
        let refused = Verdict::Refused("held".into());
        assert!(matches!(settle_fence(false, Some(Err(refused))), Settled::Absent(r) if r == "held"));
        let unknown = || Verdict::Unknown("late".into());
        assert!(matches!(settle_fence(false, Some(Err(unknown()))), Settled::Pending(_)));
        assert!(matches!(settle_fence(true, Some(Err(unknown()))), Settled::Pending(_)));
        assert!(matches!(settle_fence(false, Some(Ok(json!({"ok": true})))), Settled::Pending(_)));
        assert!(matches!(settle_fence(false, None), Settled::Unfenced));
    }
}
