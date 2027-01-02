//! The workflow scheduler replays an interrupted chat handle. Discovery only
//! adjusts its executor clock; the chat's start, journal and effect keys stay put.
use super::{chat_run, production_edges::is_run_job, ChatRecord};
use crate::{
    application::automation_jobs::{JobRecord, JobState, WORKFLOW_OWNER_RECOVERY},
    workflows::WorkflowApplication,
};
use std::io;

#[derive(Debug, PartialEq, Eq)]
enum Decision {
    Keep,
    WaitForWorkflow,
    Rebase(u64),
}

/// Pure: only a recovery receipt for the active chat job can reset its clock.
/// An interrupted job is not yet a receipt: wait for normal journal replay.
fn decide(record: &ChatRecord, job: &JobRecord) -> Decision {
    let (Some(active), Some(run)) = (&record.active, &record.runtime.run) else {
        return Decision::Keep;
    };
    if active.run_id.as_deref() != Some(job.id.as_str())
        || run.state.run_key != active.start.manual_key
        || !is_run_job(
            &job.kind,
            &job.request_key,
            chat_run::CHAT_RUN,
            &active.start.manual_key,
        )
    {
        return Decision::Keep;
    }
    match job.state {
        JobState::Interrupted => Decision::WaitForWorkflow,
        JobState::Waiting | JobState::Running => job
            .metadata
            .as_ref()
            .and_then(|meta| meta[WORKFLOW_OWNER_RECOVERY].as_u64())
            .filter(|epoch| {
                record
                    .runtime
                    .owner_recovery_epoch
                    .is_none_or(|seen| *epoch > seen)
            })
            .map_or(Decision::Keep, Decision::Rebase),
        _ => Decision::Keep,
    }
}

/// Pure: rebase once on the first sweep after replay. There is no trustworthy
/// observation of when the executor stopped being watched, so start a fresh
/// inactivity budget rather than count any of the unobserved gap as standstill.
/// Explicit pause deadlines and the deadlines of questions to roles stay put.
fn apply(record: &mut ChatRecord, decision: Decision, at_s: u64) -> bool {
    match decision {
        Decision::Keep => true,
        Decision::WaitForWorkflow => false,
        Decision::Rebase(epoch) => {
            if let Some(run) = &mut record.runtime.run {
                run.state.last_progress_at = run.state.last_progress_at.max(at_s);
                run.state.idle_since = None;
                record.runtime.owner_recovery_epoch = Some(epoch);
            }
            true
        }
    }
}

/// The adjustment is committed by the same CAS as the sweep, before any new
/// effects. A lost CAS loads both the job and chat again; it cannot rebase twice.
pub(super) fn prepare(
    app: &WorkflowApplication,
    record: &mut ChatRecord,
    now_ms: u64,
) -> io::Result<bool> {
    let Some(id) = record
        .active
        .as_ref()
        .and_then(|active| active.run_id.as_deref())
    else {
        return Ok(true);
    };
    let decision = app
        .jobs
        .get(id)?
        .as_ref()
        .map_or(Decision::Keep, |job| decide(record, job));
    Ok(apply(record, decision, now_ms / 1000))
}

#[cfg(test)]
#[path = "restart_clock_tests.rs"]
mod tests;
