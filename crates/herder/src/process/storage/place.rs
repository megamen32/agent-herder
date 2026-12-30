//! Which executions still take one of the few places for running commands.

use super::*;

pub(crate) struct PlaceFacts {
    /// Its receipt proves that the whole tree has ended.
    pub(crate) ended: bool,
    /// A command of this machine that was handed to a supervisor.
    pub(crate) started_here: bool,
    pub(crate) past_deadline: bool,
    pub(crate) worker: Option<ProcessObservation>,
    pub(crate) process: Option<ProcessObservation>,
    pub(crate) members: Vec<ProcessObservation>,
    /// None means no recorded scope; Some(false) includes an unreadable scope.
    pub(crate) scope_empty: Option<bool>,
}

/// A supervisor killed by a restart leaves no receipt, ever. The outcome stays
/// unknown, but the place is free once every process it had seen is gone. If it
/// died before it could note the command, the command may run up to its deadline.
pub(crate) fn holds_place(facts: &PlaceFacts) -> bool {
    let gone = |seen: &ProcessObservation| *seen == ProcessObservation::Gone;
    if facts.ended {
        return false;
    }
    if !facts.started_here
        || !facts.worker.iter().chain(&facts.members).all(gone)
        || facts.scope_empty == Some(false)
    {
        return true;
    }
    match (&facts.worker, &facts.process) {
        (Some(_), Some(process)) => !gone(process),
        _ => !facts.past_deadline,
    }
}

/// A cancel without a receipt requires proof for a recorded worker and root.
/// Unlike admission, it cannot fall back to a deadline if either is missing.
pub(crate) fn lost_tree_gone(facts: &PlaceFacts, worker_lock_held: bool) -> bool {
    !worker_lock_held
        && !facts.ended
        && facts.worker.is_some()
        && facts.process.is_some()
        && !holds_place(facts)
}

pub(crate) fn place_facts(record: &ExecutionRecord, now_ms: u64) -> PlaceFacts {
    let started_here = matches!(record.request, ExecutionRequest::Start(_))
        && record.state != ExecutionState::Prepared;
    let look = |process: &ProcessIdentity| platform::observe_process(process);
    PlaceFacts {
        ended: record
            .receipt
            .as_ref()
            .is_some_and(|receipt| receipt.tree_complete && !receipt.process_may_be_running),
        started_here: started_here && record.receipt.is_none(),
        past_deadline: record.request.deadline().is_some_and(|deadline| now_ms > deadline),
        worker: record.worker.as_ref().map(look),
        process: record.process.as_ref().map(look),
        members: record.observed_members.iter().map(look).collect(),
        scope_empty: record.tree_scope.as_ref().map(platform::scope_proven_empty),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ProcessObservation::{Alive, Gone, Unknown};

    #[test]
    fn a_place_is_free_when_nothing_of_the_command_can_run() {
        let lost = || PlaceFacts {
            ended: false,
            started_here: true,
            past_deadline: false,
            worker: Some(Gone),
            process: Some(Gone),
            members: vec![Gone],
            scope_empty: None,
        };
        for (name, facts, holds) in [
            ("everything is gone", lost(), false),
            ("scope proven empty", PlaceFacts { scope_empty: Some(true), ..lost() }, false),
            ("scope occupied or unproven", PlaceFacts { scope_empty: Some(false), ..lost() }, true),
            ("deadline cannot override a scope", PlaceFacts { process: None, scope_empty: Some(false), past_deadline: true, ..lost() }, true),
            ("ended with a receipt", PlaceFacts { ended: true, worker: Some(Alive), ..lost() }, false),
            ("the supervisor lives", PlaceFacts { worker: Some(Alive), ..lost() }, true),
            ("the command lives", PlaceFacts { process: Some(Alive), ..lost() }, true),
            ("the command lives past its deadline", PlaceFacts { process: Some(Alive), past_deadline: true, ..lost() }, true),
            ("a child lives", PlaceFacts { members: vec![Gone, Alive], ..lost() }, true),
            ("nobody can tell", PlaceFacts { process: Some(Unknown), ..lost() }, true),
            ("waits for its start, or runs elsewhere", PlaceFacts { started_here: false, past_deadline: true, ..lost() }, true),
            ("the command was not noted", PlaceFacts { process: None, ..lost() }, true),
            ("not noted, past its deadline", PlaceFacts { process: None, past_deadline: true, ..lost() }, false),
            ("no supervisor noted", PlaceFacts { worker: None, process: None, members: vec![], ..lost() }, true),
            ("no supervisor noted, past its deadline", PlaceFacts { worker: None, process: None, members: vec![], past_deadline: true, ..lost() }, false),
        ] {
            assert_eq!(holds_place(&facts), holds, "{name}");
        }
    }

    #[test]
    fn a_stop_requires_proof_that_the_recorded_tree_is_gone() {
        let gone = || PlaceFacts {
            ended: false,
            started_here: true,
            past_deadline: true,
            worker: Some(Gone),
            process: Some(Gone),
            members: vec![Gone],
            scope_empty: None,
        };
        for (name, facts, locked, expected) in [
            ("no scope and everything gone", gone(), false, true),
            ("owned scope proven empty", PlaceFacts { scope_empty: Some(true), ..gone() }, false, true),
            ("owned scope may still have children", PlaceFacts { scope_empty: Some(false), ..gone() }, false, false),
            ("live observed child", PlaceFacts { members: vec![Alive], ..gone() }, false, false),
            ("no worker identity", PlaceFacts { worker: None, ..gone() }, false, false),
            ("no root identity", PlaceFacts { process: None, ..gone() }, false, false),
            ("worker holds its lock", gone(), true, false),
            ("has a receipt", PlaceFacts { ended: true, ..gone() }, false, false),
        ] {
            assert_eq!(lost_tree_gone(&facts, locked), expected, "{name}");
        }
    }
}
