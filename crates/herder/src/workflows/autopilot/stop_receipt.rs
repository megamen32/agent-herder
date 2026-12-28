//! Role reservation until the stop receipt. The CAS that ends a run (`off`, `done`, failure) also
//! records a `StopRun` intent. The effect that cancels the admitted job runs after that save, so
//! the chat keeps its roles while the stop is owed: a crash between the save and the effect must
//! not release roles while the job still runs. The next tick re-issues the owed stop, and the
//! roles are released only by the save that records its confirmation. All functions are pure.
use super::{
    ChatRecord, executor::{self, Step},
    tick::{Effect, Intent},
};

/// The run key of a stop intent that no confirmation has settled yet.
fn owed_stop(intent: &Intent) -> Option<&str> {
    match &intent.effect {
        Effect::StopRun { run_key, .. } if intent.receipt.is_none() => Some(run_key),
        _ => None,
    }
}

/// Pure: whether the record still owes a stop effect.
pub fn stop_owed(chat: &ChatRecord) -> bool {
    chat.runtime.pending.iter().any(|intent| owed_stop(intent).is_some())
}

/// Pure: a save may keep the roles of a record while it has an active run or an owed stop.
pub fn keeps_roles(chat: &ChatRecord) -> bool {
    chat.active.is_some() || stop_owed(chat)
}

/// Pure: the Stop steps the record still owes, in the order they were decided. Each is handed out
/// again on every tick until a receipt settles it.
pub fn owed_steps(pending: &[Intent]) -> Vec<Step> {
    pending
        .iter()
        .filter(|intent| owed_stop(intent).is_some())
        .map(executor::step)
        .collect()
}

/// Pure: settles in `next` the stops of `confirmed` run keys. Their intents are removed and the roles
/// are released once no run is active and no other stop is owed. False when none of them is owed.
pub fn settle(next: &mut ChatRecord, confirmed: &[String]) -> bool {
    let settled = |intent: &Intent| owed_stop(intent).is_some_and(|key| confirmed.iter().any(|done| done == key));
    if !next.runtime.pending.iter().any(settled) {
        return false;
    }
    next.runtime.pending.retain(|intent| !settled(intent));
    if next.active.is_none() && !stop_owed(next) {
        next.roles = None;
    }
    true
}

/// Pure: the record after the stops of `confirmed` run keys took effect, with one version step.
/// `None` when none of the confirmed keys is owed, so a repeated confirmation writes nothing.
pub fn record_stops(chat: &ChatRecord, confirmed: &[String]) -> Option<ChatRecord> {
    let mut next = chat.clone();
    if !settle(&mut next, confirmed) {
        return None;
    }
    next.version += 1;
    Some(next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::autopilot::{Active, Start, roles::Reservation, tick::Runtime};

    fn reservation() -> Reservation {
        Reservation { worker: "w".into(), summarizer: "s".into(), leader: "l".into() }
    }

    fn stop(run_key: &str, receipt: Option<&str>) -> Intent {
        Intent {
            key: format!("{run_key}:stop"),
            effect: Effect::StopRun { run_key: run_key.into(), reason: "done".into() },
            receipt: receipt.map(str::to_owned),
            attempts: 0,
            handed: None,
        }
    }

    fn chat(active: bool, pending: Vec<Intent>) -> ChatRecord {
        let mut record = ChatRecord::new("p", "c");
        record.version = 4;
        record.roles = Some(reservation());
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
        record.runtime = Runtime { pending, ..Runtime::default() };
        record
    }

    #[test]
    fn autopilot_stop_owed_and_keeps_roles_table() {
        let cases = [
            (chat(false, vec![]), false, false),
            (chat(true, vec![]), false, true),
            (chat(false, vec![stop("run-a", None)]), true, true),
            (chat(false, vec![stop("run-a", Some("stopped"))]), false, false),
        ];
        for (record, owed, keeps) in cases {
            assert_eq!(stop_owed(&record), owed, "{:?}", record.runtime.pending);
            assert_eq!(keeps_roles(&record), keeps, "{:?}", record.runtime.pending);
        }
    }

    #[test]
    fn autopilot_stop_owed_steps_are_redriven_until_confirmed() {
        let pending = vec![stop("run-a", None), stop("run-b", Some("stopped"))];
        assert_eq!(
            owed_steps(&pending),
            vec![Step::Stop { run_key: "run-a".into(), reason: "done".into() }],
        );
        assert!(owed_steps(&[]).is_empty());
    }

    #[test]
    fn autopilot_stop_receipt_releases_roles_only_after_confirmation() {
        let owed = chat(false, vec![stop("run-a", None)]);
        let none: Vec<String> = vec![];
        let unrelated = vec!["run-z".to_owned()];
        let confirmed = vec!["run-a".to_owned()];
        assert_eq!(record_stops(&owed, &none), None);
        assert_eq!(record_stops(&owed, &unrelated), None);
        let released = record_stops(&owed, &confirmed).expect("settled");
        assert_eq!(released.roles, None);
        assert!(released.runtime.pending.is_empty());
        assert_eq!(released.version, owed.version + 1);
        assert_eq!(record_stops(&released, &confirmed), None);
    }

    #[test]
    fn autopilot_stop_receipt_keeps_roles_while_another_stop_or_run_remains() {
        let two = chat(false, vec![stop("run-a", None), stop("run-b", None)]);
        let first = record_stops(&two, &["run-a".to_owned()]).expect("settled");
        assert!(first.roles.is_some());
        assert_eq!(owed_steps(&first.runtime.pending).len(), 1);
        let active = chat(true, vec![stop("run-a", None)]);
        let kept = record_stops(&active, &["run-a".to_owned()]).expect("settled");
        assert!(kept.roles.is_some());
    }
}
