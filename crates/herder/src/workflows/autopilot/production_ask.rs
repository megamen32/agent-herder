//! Edge for `Edges::enqueue` and for the answers fed back to the tick. The admission and the
//! reading of ask runs use the existing `WorkflowApplication` paths; the decisions are in
//! `ask_run.rs`. Nothing here creates a browser tab.
use super::{
    ask_delivery,
    ask_queue::Ask,
    ask_run::{self, Admit, RunView},
    tick::Receipt,
};
use crate::{application::automation_jobs::{JobRecord, JobState}, workflows::WorkflowApplication};
use serde_json::{Value, json};

/// Pure: what the ask decisions see of one job.
fn view_of(job: &JobRecord) -> RunView {
    RunView {
        kind: job.kind.clone(),
        request_key: job.request_key.clone(),
        phase: ask_run::phase(&job.state),
        args: job.metadata.as_ref().map_or(serde_json::Value::Null, |metadata| metadata["args"].clone()),
        result: job.result.clone().unwrap_or(serde_json::Value::Null),
        dispatches: job.result.as_ref().map_or_else(Vec::new, ask_delivery::dispatches_of),
        updated_ms: job.updated_at_ms,
    }
}

/// Effect: the runs the pure decisions of an ask look at: every attempt of every ask, and the chat
/// runs whose question is still open. Not the whole history: this runs with every tick.
pub fn run_views(app: &WorkflowApplication) -> Result<Vec<RunView>, String> {
    let prefix = ask_run::request_prefix();
    let asks = app.jobs.list_keyed(|key| key.starts_with(&prefix)).map_err(|error| error.to_string())?;
    let mut views: Vec<RunView> = asks.iter().filter(|job| job.kind == "workflow").map(view_of).collect();
    for key in ask_run::asking_runs(&views) {
        views.extend(app.jobs.find("workflow", &key).map_err(|error| error.to_string())?.as_ref().map(view_of));
    }
    Ok(views)
}

/// Effect: admit the ask as a standalone `agent.ask` run when it heads its session. The run of
/// each attempt is keyed by the ask key and the attempt, so a retry after a crash returns the
/// admitted run and never repeats it. Only a known not-sent attempt gets the next attempt
/// (`ask_run::next_attempt`); an ask behind its session head is reported as an error and not admitted.
pub fn admit_ask(app: &WorkflowApplication, ask: &Ask) -> Result<(), String> {
    let runs = run_views(app)?;
    let open = ask_run::open_queue(&runs);
    match ask_run::admit(&open, ask).map_err(str::to_owned)? {
        Admit::Behind => Err(ask_run::BEHIND.into()),
        Admit::Now => match ask_run::next_attempt(&runs, &ask.key) {
            None => Ok(()),
            Some(attempt) => app
                .start_run_with_request_key(
                    ask_run::ASK_WORKFLOW.into(),
                    ask_run::ASK_SOURCE.into(),
                    ask_run::ask_args(ask, attempt),
                    None,
                    Some(ask_run::run_key(&ask.key, attempt)),
                )
                .map(|_| ())
                .map_err(str::to_owned),
        },
    }
}

/// Effect: read a role session after an unknown delivery. The original job is completed from a
/// visible answer, otherwise its bounded look state is saved. Only the pure recovery decision may
/// mark the old ask ready; admission then uses the normal queue and the shared attempt counter.
pub async fn reconcile_ask(
    app: &WorkflowApplication,
    port: &dyn crate::mcp::transport::ApplicationPort,
    identity: &crate::auth::identity::ConnectionIdentity,
    ask: &Ask,
    now_ms: u64,
) -> Result<(), String> {
    let (status, messages) = super::session_edge::read_session(port, identity, &ask.session, &[], now_ms).await;
    let page = messages["page"].as_object().map_or(&messages, |_| &messages["page"]);
    let state = if status["code"].is_string() || messages["code"].is_string() {
        super::unknown_ask::ChatState::Unavailable
    } else {
        super::unknown_ask::chat_state(page, &ask.prompt)
    };
    let prefix = ask_run::request_prefix();
    let jobs = app.jobs.list_keyed(|key| key.starts_with(&prefix)).map_err(|error| error.to_string())?;
    let Some((job, view)) = jobs
        .into_iter()
        .filter(|job| job.kind == "workflow")
        .filter_map(|job| {
            let view = view_of(&job);
            (ask_run::ask_of_run(&view).is_some_and(|candidate| candidate.key == ask.key)).then_some((job, view))
        })
        .max_by_key(|(_, view)| ask_run::attempt_of(view))
    else {
        return Ok(());
    };

    let answer = super::unknown_ask::answer(page, &status, &ask.prompt);
    let prior = super::unknown_ask::look_state(&view.result);
    let decision = super::unknown_ask::decide(
        ask_run::attempt_of(&view),
        prior.0,
        prior.1.max(view.updated_ms),
        prior.2,
        now_ms,
    );
    let mut next_result = if let Some(answer) = answer.as_ref() {
        Value::String(answer.clone())
    } else {
        super::unknown_ask::observed(&view.result, state, now_ms)
    };
    if answer.is_none() && state == super::unknown_ask::ChatState::Absent {
        if decision == super::unknown_ask::Decision::AskAgain {
            next_result["autopilot_unknown_recovery"]["state"] = json!("retry_ready");
        } else if decision == super::unknown_ask::Decision::GiveUp {
            next_result["autopilot_unknown_recovery"]["state"] = json!("gave_up");
        }
    }

    app.jobs
        .update(&job.id, |saved| {
            if let Some(answer) = answer.as_ref() {
                saved.state = JobState::Completed;
                saved.result = Some(Value::String(answer.clone()));
            } else {
                saved.result = Some(next_result.clone());
            }
        })
        .map_err(|error| error.to_string())?;

    if decision == super::unknown_ask::Decision::AskAgain {
        admit_ask(app, ask)?;
    }
    if matches!(state, super::unknown_ask::ChatState::Unavailable)
        || decision == super::unknown_ask::Decision::GiveUp
    {
        return Err(format!("{} could not be asked: {}", ask_run::role_name(&ask.role), super::unknown_ask::RECORDED_UNKNOWN));
    }
    Ok(())
}

/// Effect: the receipt of a completed ask, to be passed to the tick as an observation receipt.
pub fn ask_receipt(app: &WorkflowApplication, key: &str) -> Result<Option<Receipt>, String> {
    Ok(ask_run::receipt_for(&run_views(app)?, key))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::workflows::autopilot::{ask_queue::Role, chat_run, production_edges::run_request_key};
    use serde_json::{Value, json};
    use std::{fs, path::Path};

    #[test]
    fn a_job_is_seen_with_its_args_answer_and_deliveries() {
        let job = |state: &str, metadata: Value, result: Value| -> JobRecord {
            serde_json::from_value(json!({
                "id": "job-1", "kind": "workflow", "request_key": "k", "state": state, "created_at_ms": 1, "updated_at_ms": 9,
                "owner_session_id": null, "progress": 0, "status_message": null, "result": result, "metadata": metadata, "error": null,
            })).unwrap()
        };
        let refused = json!({"code": "adapter_refused", "effect": "none"});
        for (name, job, phase, args, result, dispatches) in [
            ("nothing recorded", job("waiting", Value::Null, Value::Null), ask_run::Phase::Open, Value::Null, Value::Null, vec![]),
            ("no args", job("failed", json!({"cpu_ms": 1}), Value::Null), ask_run::Phase::Ended, Value::Null, Value::Null, vec![]),
            ("answered", job("completed", json!({"args": {"a": 1}}), json!("да")), ask_run::Phase::Completed, json!({"a": 1}), json!("да"), vec![]),
            ("refused", job("failed", Value::Null, json!({"dispatch": {"0": refused}})), ask_run::Phase::Ended, Value::Null, json!({"dispatch": {"0": refused}}), vec![refused.clone()]),
        ] {
            let expected = RunView { kind: "workflow".into(), request_key: "k".into(), phase, args, result, dispatches, updated_ms: 9 };
            assert_eq!(view_of(&job), expected, "{name}");
        }
    }

    /// What this thread has read from files, in bytes.
    fn bytes_read() -> u64 {
        let io = fs::read_to_string("/proc/thread-self/io").unwrap();
        io.lines().find_map(|line| line.strip_prefix("rchar: ")).unwrap().parse().unwrap()
    }

    fn ask(key: &str) -> Ask {
        Ask { key: key.into(), session: "session:leader".into(), role: Role::Leader, prompt: "Дальше?".into() }
    }

    fn ended(app: &WorkflowApplication, request_key: &str, state: &str, args: Value, result: Value) -> Value {
        let mut job = serde_json::to_value(app.jobs.start("workflow", request_key, None).unwrap()).unwrap();
        for (field, value) in [("state", json!(state)), ("metadata", json!({"args": args})), ("result", result), ("updated_at_ms", json!(7))] {
            job[field] = value;
        }
        job
    }

    /// The history as production has it: thousands of finished runs of every kind, 100 MB on 26.12.2026.
    fn history(database: &Path) {
        let scratch = tempfile::tempdir().unwrap();
        let app = WorkflowApplication::open(&scratch.path().join("state.db")).unwrap();
        let cron = |n: u32| ended(&app, &format!("hand-out:cron:{n}"), "completed", Value::Null, json!("x".repeat(20_000)));
        let mut jobs: Vec<Value> = (0..100).map(cron).collect();
        let answered = ask("autopilot:a:1:0");
        jobs.push(ended(&app, &run_request_key(ask_run::ASK_WORKFLOW, &answered.key), "completed", ask_run::ask_args(&answered, 1), json!("ГОТОВО")));
        jobs.push(ended(&app, &chat_run::request_key("autopilot:over"), "cancelled", Value::Null, json!("y".repeat(20_000))));
        let lines: String = jobs.iter().map(|job| format!("{job}\n")).collect();
        fs::write(WorkflowApplication::workflow_jobs_path(database).with_extension("history.jsonl"), lines).unwrap();
    }

    #[test]
    fn a_tick_does_not_read_every_finished_run_again() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("state.db");
        history(&database);
        let app = WorkflowApplication::open(&database).unwrap();
        // A question of a run that is over, and one of a run without a job.
        for key in ["autopilot:over:1:0", "autopilot:new:1:0"] {
            app.jobs.admit("workflow", run_request_key(ask_run::ASK_WORKFLOW, key), None, Some(json!({"args": ask_run::ask_args(&ask(key), 1)})), |_| false).unwrap();
        }
        let first = run_views(&app).unwrap();
        let before = bytes_read();
        let second = run_views(&app).unwrap();
        let read = bytes_read() - before;
        assert!(read < 200_000, "one tick reads {read} bytes");
        assert_eq!(second, first);
        assert_eq!(ask_run::receipt_for(&second, "autopilot:a:1:0").unwrap().body, "ГОТОВО");
        let queue = ask_run::open_queue(&second);
        assert_eq!(ask_run::admit(&queue, &ask("autopilot:new:1:0")), Ok(Admit::Now), "the question of the ended run holds nobody back");
    }
}
