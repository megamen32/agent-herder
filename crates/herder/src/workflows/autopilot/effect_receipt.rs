//! Receipts of the effects a run step performed. `live_run` runs the Steps, then records what they
//! confirmed with one CAS: a delivered message gets its id as receipt and joins `own_ids`, a
//! confirmed stop or callback leaves its owed list. A reply without an id is no receipt, so its
//! intent stays pending. Every function is pure.
use super::{
    ChatRecord, executor::{Step, next_send_key, send_key}, stop_receipt,
    tick::{Effect, Intent},
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Confirmed {
    /// Run keys of the stops that took effect.
    pub stops: Vec<String>,
    /// Keys of the callbacks that were delivered.
    pub callbacks: Vec<String>,
    /// (intent key, message id) of each delivery the chat accepted.
    pub deliveries: Vec<(String, String)>,
    /// Keys of the sends that provably reached nothing: their messages go again under the next key.
    pub not_sent: Vec<String>,
}

/// How a step says that its message provably reached nothing.
pub const NOT_SENT: &str = "not sent: ";

/// Pure: a message id is a receipt only when it is not empty.
pub fn receipt_id(id: Option<String>) -> Option<String> {
    id.filter(|id| !id.trim().is_empty())
}

/// Pure: the Steps' outcomes, lined up with the Steps, as the confirmations they carry.
pub fn confirmed(steps: &[Step], outcomes: &[Result<Option<String>, String>]) -> Confirmed {
    let mut confirmed = Confirmed::default();
    for (step, outcome) in steps.iter().zip(outcomes) {
        match (step, outcome) {
            (Step::Stop { run_key, .. }, Ok(_)) => confirmed.stops.push(run_key.clone()),
            (Step::Callback { key, .. } | Step::Open { key, .. }, Ok(_)) => confirmed.callbacks.push(key.clone()),
            (Step::Deliver { key, .. } | Step::Notify { key, .. }, Ok(id)) => {
                if let Some(id) = receipt_id(id.clone()) {
                    confirmed.deliveries.push((key.clone(), id));
                }
            }
            (Step::Deliver { key, .. } | Step::Notify { key, .. } | Step::Callback { key, .. } | Step::Open { key, .. }, Err(error)) if error.starts_with(NOT_SENT) => {
                confirmed.not_sent.push(key.clone());
            }
            _ => {}
        }
    }
    confirmed
}

/// Pure: the callbacks still owed, each handed out again under its own key.
pub fn owed_callbacks(callbacks: &[Intent]) -> Vec<Step> {
    callbacks.iter().map(super::executor::step).collect()
}

fn is_delivery(effect: &Effect) -> bool {
    matches!(effect, Effect::SendCorrection { .. } | Effect::NotifyPaused(_))
}

/// Pure: the record after the confirmations took effect, with one version step. None when they
/// change nothing, so a repeated confirmation writes nothing.
pub fn record(chat: &ChatRecord, confirmed: &Confirmed) -> Option<ChatRecord> {
    let mut next = chat.clone();
    let stopped = stop_receipt::settle(&mut next, &confirmed.stops);
    let delivered = settle_deliveries(&mut next, confirmed);
    let before = next.runtime.callbacks.len();
    next.runtime.callbacks.retain(|intent| !confirmed.callbacks.contains(&intent.key));
    let moved = move_refused_callbacks(&mut next.runtime.callbacks, &confirmed.not_sent);
    if !(stopped || delivered || moved || before != next.runtime.callbacks.len()) {
        return None;
    }
    next.version += 1;
    Some(next)
}

/// Refusals of one callback that give its handout back. They come once a minute, so a parent chat with no
/// free tab is waited for about an hour before the handout limit counts.
const FREE_REFUSALS: u32 = 60;

/// Pure: a callback that provably reached nothing goes out next under a new key, because a refused key is
/// answered with the same refusal. True when a callback moved.
fn move_refused_callbacks(callbacks: &mut [Intent], not_sent: &[String]) -> bool {
    let mut moved = false;
    for intent in callbacks.iter_mut().filter(|intent| not_sent.contains(&intent.key)) {
        let (key, refusals) = next_send_key(&intent.key);
        intent.key = key;
        // A move has already cleared the source run, so its level cannot be inferred again.
        if !matches!(intent.effect, Effect::OpenChat { .. }) {
            intent.handed = None;
        }
        if refusals <= FREE_REFUSALS {
            intent.attempts = intent.attempts.saturating_sub(1);
        }
        moved = true;
    }
    moved
}

fn settle_deliveries(chat: &mut ChatRecord, confirmed: &Confirmed) -> bool {
    let mut changed = false;
    for intent in chat.runtime.pending.iter_mut().filter(|intent| intent.receipt.is_none() && is_delivery(&intent.effect)) {
        let sent_as = send_key(&intent.key, intent.attempts);
        if let Some((_, id)) = confirmed.deliveries.iter().find(|(key, _)| *key == sent_as) {
            intent.receipt = Some(id.clone());
            chat.runtime.own_ids.insert(id.clone());
            changed = true;
        } else if confirmed.not_sent.contains(&sent_as) {
            intent.attempts = intent.attempts.saturating_add(1);
            intent.handed = None;
            changed = true;
        }
    }
    changed
}

/// Pure: the step outcomes after a save that lost every CAS. The effects happened, but their
/// receipts are not recorded, so each such step reports an error and the next tick sorts it out:
/// a stop or callback is handed out again, a delivery is asked about again under its own key.
pub fn unsaved(steps: &[Step], confirmed: &Confirmed, results: &mut [Result<(), String>]) {
    for (step, result) in steps.iter().zip(results.iter_mut()) {
        if result.is_err() {
            continue;
        }
        *result = match step {
            Step::Stop { run_key, .. } if confirmed.stops.contains(run_key) => {
                Err("stop receipt not saved; the next tick confirms it again".into())
            }
            Step::Callback { key, .. } | Step::Open { key, .. } if confirmed.callbacks.contains(key) => {
                Err("callback receipt not saved; the next tick sends it again under the same key".into())
            }
            Step::Deliver { key, .. } | Step::Notify { key, .. } if confirmed.deliveries.iter().any(|(seen, _)| seen == key) => {
                Err("delivery receipt not saved; the next tick reads it under the same key".into())
            }
            _ => continue,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::autopilot::{Active, Start, ask_queue::{Ask, Role}, roles::Reservation, tick::Runtime};

    fn stop(run_key: &str) -> Intent {
        Intent {
            key: format!("{run_key}:stop"),
            effect: Effect::StopRun { run_key: run_key.into(), reason: "done".into() },
            receipt: None,
            attempts: 0,
            handed: None,
        }
    }

    fn correction(key: &str) -> Intent {
        Intent { key: key.into(), effect: Effect::SendCorrection { text: "fix".into(), delivery_key: key.into() }, receipt: None, attempts: 0, handed: None }
    }

    fn callback(key: &str) -> Intent {
        Intent { key: key.into(), effect: Effect::CallbackFinish { run_key: "run-a".into(), thread: "t".into(), text: "end".into() }, receipt: None, attempts: 0, handed: None }
    }

    fn chat(pending: Vec<Intent>, callbacks: Vec<Intent>, active: bool) -> ChatRecord {
        let mut record = ChatRecord::new("p", "c");
        record.version = 4;
        record.roles = Some(Reservation { worker: "w".into(), summarizer: "s".into(), leader: "l".into() });
        if active {
            let start = Start {
                command_id: "a".into(),
                manual_key: "run-b".into(),
                hint: None,
                goal: None,
                preceding: vec![],
                previous_answer: None,
                blocked_reason: None,
                moves: 0,
            };
            record.active = Some(Active { start, off_requested: false, run_id: None });
        }
        record.runtime = Runtime { pending, callbacks, ..Runtime::default() };
        record
    }

    fn confirm(stops: &[&str], callbacks: &[&str], deliveries: &[(&str, &str)]) -> Confirmed {
        Confirmed {
            stops: stops.iter().map(|s| (*s).to_owned()).collect(),
            callbacks: callbacks.iter().map(|s| (*s).to_owned()).collect(),
            deliveries: deliveries.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect(),
            not_sent: vec![],
        }
    }

    #[test]
    fn autopilot_effect_receipt_not_sent_moves_to_the_next_key() {
        let steps = vec![Step::Deliver { key: "d".into(), text: "fix".into(), model: None }, Step::Notify { key: "n".into(), text: "pause".into(), model: None }];
        let outcomes = vec![Err(format!("{NOT_SENT}busy")), Err("outcome unknown".to_owned())];
        let refused = confirmed(&steps, &outcomes);
        assert_eq!(refused, Confirmed { not_sent: vec!["d".into()], ..Confirmed::default() });
        let once = record(&chat(vec![correction("d")], vec![], true), &refused).expect("the refusal is recorded");
        assert_eq!((once.runtime.pending[0].attempts, once.runtime.pending[0].receipt.clone()), (1, None));
        // The same refusal again names a key that is already spent, so it changes nothing.
        assert_eq!(record(&once, &refused), None);
        let sent = record(&once, &confirm(&[], &[], &[("d:attempt:2", "m1")])).expect("the second key was taken");
        assert_eq!(sent.runtime.pending[0].receipt.as_deref(), Some("m1"));
    }

    #[test]
    fn autopilot_effect_receipt_refused_callback_moves_to_the_next_key() {
        let step = Step::Callback { key: "c".into(), thread: "t".into(), text: "end".into() };
        let refused = confirmed(std::slice::from_ref(&step), &[Err(format!("{NOT_SENT}no tab"))]);
        assert_eq!(refused.not_sent, vec!["c".to_owned()]);
        assert_eq!(confirmed(&[step], &[Err("outcome unknown".into())]), Confirmed::default());
        // (key and handouts stored, key and handouts after the refusal of that key)
        let cases = [
            (("c", 1), ("c:attempt:2", 0)),
            (("c:attempt:60", 1), ("c:attempt:61", 0)),
            (("c:attempt:61", 1), ("c:attempt:62", 1)),
        ];
        for ((key, attempts), (next_key, left)) in cases {
            let owed = chat(vec![], vec![Intent { attempts, ..callback(key) }], false);
            let refused = Confirmed { not_sent: vec![key.into()], ..Confirmed::default() };
            let next = record(&owed, &refused).expect("the refusal is recorded");
            assert_eq!((next.runtime.callbacks[0].key.as_str(), next.runtime.callbacks[0].attempts), (next_key, left));
            assert_eq!(record(&next, &refused), None, "a spent key changes nothing");
        }
    }

    #[test]
    fn autopilot_effect_receipt_id_table() {
        let cases = [
            (Some("m1"), Some("m1")),
            (Some("  "), None),
            (Some(""), None),
            (None, None),
        ];
        for (id, expected) in cases {
            assert_eq!(receipt_id(id.map(str::to_owned)), expected.map(str::to_owned), "{id:?}");
        }
    }

    #[test]
    fn autopilot_effect_receipt_confirmed_table() {
        let steps = vec![
            Step::Deliver { key: "d".into(), text: "fix".into(), model: None },
            Step::Deliver { key: "e".into(), text: "fix".into(), model: None },
            Step::Notify { key: "n".into(), text: "pause".into(), model: None },
            Step::Callback { key: "c".into(), thread: "t".into(), text: "end".into() },
            Step::Stop { run_key: "r".into(), reason: "done".into() },
            Step::Enqueue(Ask { key: "a".into(), session: "s".into(), role: Role::Leader, prompt: String::new() }),
        ];
        let outcomes = vec![
            Ok(Some("m1".to_owned())),
            Ok(Some(String::new())),
            Err("refused".to_owned()),
            Ok(None),
            Ok(None),
            Ok(None),
        ];
        assert_eq!(confirmed(&steps, &outcomes), confirm(&["r"], &["c"], &[("d", "m1")]));
        assert_eq!(confirmed(&steps, &[]), Confirmed::default());
    }

    #[test]
    fn autopilot_effect_receipt_owed_callbacks_are_handed_out_by_key() {
        let owed = owed_callbacks(&[callback("run-a:finish")]);
        assert_eq!(owed, vec![Step::Callback { key: "run-a:finish".into(), thread: "t".into(), text: "end".into() }]);
        assert!(owed_callbacks(&[]).is_empty());
    }

    #[test]
    fn autopilot_effect_receipt_record_table() {
        let cases = [
            ("nothing confirmed", chat(vec![correction("k")], vec![], false), confirm(&[], &[], &[]), false),
            ("delivery gets its receipt and joins own ids", chat(vec![correction("k")], vec![], false), confirm(&[], &[], &[("k", "m1")]), true),
            ("unknown delivery key changes nothing", chat(vec![correction("k")], vec![], false), confirm(&[], &[], &[("z", "m1")]), false),
            ("callback leaves the owed list", chat(vec![], vec![callback("run-a:finish")], false), confirm(&[], &["run-a:finish"], &[]), true),
            ("stop releases the roles", chat(vec![stop("run-a")], vec![], false), confirm(&["run-a"], &[], &[]), true),
        ];
        for (name, before, confirmed, changed) in cases {
            let next = record(&before, &confirmed);
            assert_eq!(next.is_some(), changed, "{name}");
            if let Some(next) = next {
                assert_eq!(next.version, before.version + 1, "{name}");
                if name.starts_with("delivery") {
                    assert_eq!(next.runtime.pending[0].receipt.as_deref(), Some("m1"));
                    assert!(next.runtime.own_ids.contains("m1"));
                }
                if name.starts_with("callback") {
                    assert!(next.runtime.callbacks.is_empty());
                }
                if name.starts_with("stop") {
                    assert!(next.roles.is_none() && next.runtime.pending.is_empty());
                }
            }
        }
    }

    #[test]
    fn autopilot_effect_receipt_unsaved_marks_only_confirmed_steps() {
        let steps = vec![
            Step::Stop { run_key: "r".into(), reason: "done".into() },
            Step::Callback { key: "c".into(), thread: "t".into(), text: "end".into() },
            Step::Deliver { key: "d".into(), text: "fix".into(), model: None },
            Step::Deliver { key: "e".into(), text: "fix".into(), model: None },
            Step::Wait { until_ms: 1 },
        ];
        let confirmed = confirm(&["r"], &["c"], &[("d", "m1")]);
        let mut results: Vec<Result<(), String>> = vec![Ok(()), Ok(()), Ok(()), Ok(()), Err("wait".into())];
        unsaved(&steps, &confirmed, &mut results);
        assert!(results[0].as_ref().err().is_some_and(|e| e.starts_with("stop receipt")));
        assert!(results[1].as_ref().err().is_some_and(|e| e.starts_with("callback receipt")));
        assert!(results[2].as_ref().err().is_some_and(|e| e.starts_with("delivery receipt")));
        assert_eq!(results[3], Ok(()));
        assert_eq!(results[4], Err("wait".to_owned()));
    }
}
