//! `wait_await`: hold one tool call until a session's turn or a
//! workflow run ends, then return its outcome in the same call.
//!
//! A tasks-capable MCP client (MCP 2026-07-28, `io.modelcontextprotocol/tasks`)
//! or a proxy such as the GPT Admin hub turns this blocking call into a
//! background task and wakes the caller with the result. That gives a wake
//! path to callers herder cannot write into, for example Claude Code.
//!
//! Everything here is pure: the probe to read, and the verdict over one read.
//! The polling loop with its clock and sleeps lives in the transport.
use crate::mcp::catalog::{self, AwaitKind};
use serde_json::{Value, json};

/// Default and upper bound of one held call. The hub keeps a task for three
/// hours by default, so a longer hold could never be collected.
pub const DEFAULT_TIMEOUT_MS: u64 = 55_000;
pub const MAX_TIMEOUT_MS: u64 = 3 * 60 * 60 * 1000;
pub const POLL_INTERVAL_MS: u64 = 3_000;
/// A session that reads as finished but never showed activity after the call
/// began may simply not have started the delivered turn yet.
pub const START_GRACE_MS: u64 = 30_000;

const SESSION_ENDED: &[&str] = &[
    "completed",
    "idle",
    "failed",
    "errored",
    "error",
    "interrupted",
    "cancelled",
];
const RUN_ENDED: &[&str] = &["completed", "failed", "cancelled"];

/// What the loop has seen so far: pure state threaded through each read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub started_ms: u64,
    pub saw_running: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// Keep holding the call; carries the updated progress.
    Pending(Progress),
    /// The awaited thing ended (or the read failed for good); return this.
    Done(Value),
}

pub fn timeout_ms(requested: Option<u64>) -> u64 {
    requested
        .unwrap_or(DEFAULT_TIMEOUT_MS)
        .clamp(1, MAX_TIMEOUT_MS)
}

/// The read the loop repeats for this kind.
pub fn probe(kind: &AwaitKind) -> catalog::Request {
    match kind {
        AwaitKind::Session { session_ref } => catalog::Request::Session(catalog::Session::Status {
            include_limit: None,
            session_ref: session_ref.clone(),
        }),
        AwaitKind::WorkflowRun {
            run_id,
            instance_ref,
        } => catalog::Request::Workflow(catalog::Workflow::Status {
            instance_ref: instance_ref.clone(),
            run_id: run_id.clone(),
        }),
    }
}

/// Decide over one read. `read` is the structured content of the probe and
/// `is_error` its error flag.
pub fn verdict(
    kind: &AwaitKind,
    progress: Progress,
    read: &Value,
    is_error: bool,
    now_ms: u64,
) -> Verdict {
    if is_error {
        return Verdict::Done(json!({"status":"unavailable", "error": read}));
    }
    match kind {
        AwaitKind::Session { session_ref } => session_verdict(session_ref, progress, read, now_ms),
        AwaitKind::WorkflowRun { run_id, .. } => run_verdict(run_id, progress, read),
    }
}

fn session_verdict(session_ref: &str, progress: Progress, read: &Value, now_ms: u64) -> Verdict {
    let status = read["status"].as_str().unwrap_or("");
    if status == "running" {
        return Verdict::Pending(Progress {
            saw_running: true,
            ..progress
        });
    }
    let active_since_start = read["lastActivityAt"]
        .as_u64()
        .is_some_and(|at| at >= progress.started_ms);
    let grace_over = now_ms.saturating_sub(progress.started_ms) >= START_GRACE_MS;
    let ended = SESSION_ENDED.contains(&status);
    if ended && (progress.saw_running || active_since_start || grace_over) {
        return Verdict::Done(json!({
            "status": "ended",
            "session_ref": session_ref,
            "session_status": status,
            "assistant": read["assistant"],
            "failure": read["failure"],
            "finishedAt": read["finishedAt"],
        }));
    }
    Verdict::Pending(progress)
}

fn run_verdict(run_id: &str, progress: Progress, read: &Value) -> Verdict {
    let run = &read["run"];
    let state = run["state"].as_str().unwrap_or("");
    if RUN_ENDED.contains(&state) {
        return Verdict::Done(json!({
            "status": "ended",
            "run_id": run_id,
            "run_state": state,
            "run": run,
        }));
    }
    Verdict::Pending(Progress {
        saw_running: true,
        ..progress
    })
}

/// The few fields a caller needs from the last read; the full status carries
/// quota tables that only cost tokens here.
fn brief(last: &Value) -> Value {
    let run = &last["run"];
    if run.is_object() {
        return json!({"state": run["state"]});
    }
    json!({
        "status": last["status"],
        "lastActivityAt": last["lastActivityAt"],
        "assistant": last["assistant"],
    })
}

/// LLM clients and stale cached schemas send nested objects as JSON text.
/// Accept `target` given as a JSON string; anything else passes unchanged.
pub fn normalize_arguments(tool: &str, mut input: Value) -> Value {
    if matches!(tool, "wait" | "wait_await")
        && let Some(text) = input.get("target").and_then(Value::as_str)
        && let Ok(parsed @ Value::Object(_)) = serde_json::from_str::<Value>(text)
    {
        input["target"] = parsed;
    }
    input
}

/// The answer when the hold ran out before the end.
pub fn timed_out(kind: &AwaitKind, waited_ms: u64, last: &Value) -> Value {
    let target = match kind {
        AwaitKind::Session { session_ref } => json!({"session_ref": session_ref}),
        AwaitKind::WorkflowRun { run_id, .. } => json!({"run_id": run_id}),
    };
    json!({
        "status": "timeout",
        "target": target,
        "waited_ms": waited_ms,
        "last": brief(last),
        "hint": "not finished yet: call wait_await again, or use wait_register to be woken",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> AwaitKind {
        AwaitKind::Session {
            session_ref: "session:a".into(),
        }
    }
    const START: Progress = Progress {
        started_ms: 1_000_000,
        saw_running: false,
    };

    #[test]
    fn running_session_keeps_waiting_and_remembers_it() {
        let v = verdict(
            &session(),
            START,
            &json!({"status":"running"}),
            false,
            START.started_ms + 5,
        );
        assert_eq!(
            v,
            Verdict::Pending(Progress {
                saw_running: true,
                ..START
            })
        );
    }

    #[test]
    fn finished_before_the_call_is_not_the_awaited_turn_until_grace() {
        let read = json!({"status":"completed","lastActivityAt": START.started_ms - 10});
        assert_eq!(
            verdict(&session(), START, &read, false, START.started_ms + 1_000),
            Verdict::Pending(START)
        );
        assert!(matches!(
            verdict(
                &session(),
                START,
                &read,
                false,
                START.started_ms + START_GRACE_MS
            ),
            Verdict::Done(_)
        ));
    }

    #[test]
    fn ended_after_running_returns_the_answer() {
        let seen = Progress {
            saw_running: true,
            ..START
        };
        let read = json!({"status":"completed","assistant":"done","failure":null});
        let Verdict::Done(out) = verdict(&session(), seen, &read, false, START.started_ms + 9)
        else {
            panic!("should end");
        };
        assert_eq!(out["assistant"], "done");
        assert_eq!(out["session_status"], "completed");
    }

    #[test]
    fn activity_after_start_counts_as_the_awaited_turn() {
        let read = json!({"status":"completed","lastActivityAt": START.started_ms + 1});
        assert!(matches!(
            verdict(&session(), START, &read, false, START.started_ms + 2),
            Verdict::Done(_)
        ));
    }

    #[test]
    fn workflow_run_ends_on_terminal_state_only() {
        let kind = AwaitKind::WorkflowRun {
            run_id: "r1".into(),
            instance_ref: None,
        };
        let running = json!({"run":{"state":"running"}});
        assert!(matches!(
            verdict(&kind, START, &running, false, 0),
            Verdict::Pending(_)
        ));
        let interrupted = json!({"run":{"state":"interrupted"}});
        assert!(matches!(
            verdict(&kind, START, &interrupted, false, 0),
            Verdict::Pending(_)
        ));
        let done = json!({"run":{"state":"completed","result":42}});
        let Verdict::Done(out) = verdict(&kind, START, &done, false, 0) else {
            panic!("should end");
        };
        assert_eq!(out["run"]["result"], 42);
    }

    #[test]
    fn a_failed_read_ends_the_hold() {
        assert!(matches!(
            verdict(&session(), START, &json!({"code":"unauthorized"}), true, 0),
            Verdict::Done(_)
        ));
    }

    #[test]
    fn target_given_as_json_text_is_accepted() {
        let input =
            json!({"action":"await","target":"{\"kind\":\"session\",\"session_ref\":\"s\"}"});
        let out = normalize_arguments("wait", input);
        assert_eq!(out["target"]["kind"], "session");
        let other = json!({"target":"plain"});
        assert_eq!(normalize_arguments("wait", other.clone()), other);
    }

    #[test]
    fn timeout_reports_only_the_useful_fields() {
        let last = json!({"status":"running","assistant":"a","interfaceQuota":{"big":1}});
        let out = timed_out(&session(), 5, &last);
        assert!(out["last"].get("interfaceQuota").is_none());
        assert_eq!(out["last"]["status"], "running");
    }

    #[test]
    fn timeout_is_bounded() {
        assert_eq!(timeout_ms(None), DEFAULT_TIMEOUT_MS);
        assert_eq!(timeout_ms(Some(u64::MAX)), MAX_TIMEOUT_MS);
    }
}

#[cfg(test)]
mod client_spelling_tests {
    use super::*;

    /// The exact arguments the GPT Admin hub forwarded from a Claude client.
    #[test]
    fn hub_forwarded_arguments_dispatch() {
        let input = json!({"target":"{\"kind\":\"session\",\"session_ref\":\"session:x\"}","timeout_ms":"1"});
        let input = normalize_arguments("wait_await", input);
        let parsed = catalog::dispatch("wait_await", input);
        assert!(parsed.is_ok(), "{parsed:?}");
    }
}
