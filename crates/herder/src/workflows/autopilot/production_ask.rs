//! Edge for `Edges::enqueue` and for the answers fed back to the tick. The admission and the
//! reading of ask runs use the existing `WorkflowApplication` paths; the decisions are in
//! `ask_run.rs`. Nothing here creates a browser tab.
use super::{
    ask_queue::Ask,
    ask_run::{self, Admit, RunView},
    tick::Receipt,
};
use crate::workflows::WorkflowApplication;

/// Effect: the open workflow runs as views for the pure decisions.
pub fn run_views(app: &WorkflowApplication) -> Result<Vec<RunView>, String> {
    let jobs = app.jobs.list().map_err(|error| error.to_string())?;
    Ok(jobs
        .iter()
        .filter(|job| job.kind == "workflow")
        .map(|job| RunView {
            kind: job.kind.clone(),
            request_key: job.request_key.clone(),
            phase: ask_run::phase(&job.state),
            args: job.metadata.as_ref().map_or(serde_json::Value::Null, |metadata| metadata["args"].clone()),
            result: job.result.clone().unwrap_or(serde_json::Value::Null),
        })
        .collect())
}

/// Effect: admit the ask as a standalone `agent.ask` run when it heads its session. The run is
/// keyed by the ask key, so a retry after a crash returns the admitted run and never repeats it.
/// An ask behind its session head is reported as an error and not admitted.
pub fn admit_ask(app: &WorkflowApplication, ask: &Ask) -> Result<(), String> {
    let open = ask_run::open_queue(&run_views(app)?);
    match ask_run::admit(&open, ask).map_err(str::to_owned)? {
        Admit::Behind => Err(ask_run::BEHIND.into()),
        Admit::Now => app
            .start_run_with_request_key(
                ask_run::ASK_WORKFLOW.into(),
                ask_run::ASK_SOURCE.into(),
                ask_run::ask_args(ask),
                None,
                Some(ask.key.clone()),
            )
            .map(|_| ())
            .map_err(str::to_owned),
    }
}

/// Effect: the receipt of a completed ask, to be passed to the tick as an observation receipt.
pub fn ask_receipt(app: &WorkflowApplication, key: &str) -> Result<Option<Receipt>, String> {
    Ok(ask_run::receipt_for(&run_views(app)?, key))
}
