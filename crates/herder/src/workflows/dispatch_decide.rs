use super::{JournalValue, StepResult};
use crate::application::coordination::hand_out::quota::workflow_decision;
use serde_json::Value;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Dispatch {
    Now,
    Decide,
    Event,
    Step,
    Artifact,
    External,
    Immediate,
    Timer,
    Ignore,
}

pub(super) fn dispatch(kind: &str, args: &Value) -> Dispatch {
    match kind {
        "now" => Dispatch::Now,
        "decide" => Dispatch::Decide,
        "log" | "phase" | "report" => Dispatch::Event,
        "step" => Dispatch::Step,
        "artifact" => Dispatch::Artifact,
        "mcp" | "deliver" | "callback" | "git" | "herder" | "autopilot.tick" => Dispatch::External,
        // `autopilot.run` only reads the chat record. What becomes of a cut external call: `cut_call`.
        "http" | "browser" | "autopilot.run" | "state.get" | "state.list" | "state.set" | "state.delete" => {
            Dispatch::Immediate
        }
        "sleep" => Dispatch::Timer,
        "wait" if args["kind"] == "timer" => Dispatch::Timer,
        _ => Dispatch::Ignore,
    }
}

pub(super) fn decision_entry(args: &Value) -> JournalValue {
    match workflow_decision(args["name"].as_str().unwrap_or_default(), &args["args"]) {
        Ok(value) => JournalValue::Ok { ok: true, value, rev: 0, issued_rev: 0 },
        Err(error) => JournalValue::Err { ok: false, error, rev: 0, issued_rev: 0 },
    }
}

pub(super) fn timer_due(kind: &str, args: &Value, now: u64) -> u64 {
    let field = if kind == "sleep" { "value" } else { "delayMs" };
    now.saturating_add(args[field].as_u64().unwrap_or(0))
}

pub(super) fn guarded(kind: &str) -> bool {
    matches!(kind, "http" | "browser" | "state.set" | "state.delete")
}

pub(super) fn checkpoint(kind: &str, stable: bool, before: usize, after: usize) -> bool {
    dispatch(kind, &Value::Null) == Dispatch::External || stable && before != after
}

pub(super) fn retry_limit_reached(retries: usize, limit: usize) -> bool {
    retries >= limit
}

/// What a step's task left: its result and milliseconds, or `(cancelled, error)`.
/// `None` means nothing to save. Only the stop of the runtime cancels a step, so the run stays
/// `running` in the store and the next start of herder continues it from its saved journal.
pub(super) fn ended_step(task: Result<(StepResult, u64), (bool, String)>) -> Option<(StepResult, u64)> {
    match task {
        Ok(done) => Some(done),
        Err((true, _)) => None,
        Err((false, error)) => Some((StepResult::Failed(format!("workflow step failed: {error}")), 0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_cancelled_step_leaves_nothing_to_save() {
        let done = (StepResult::Completed(json!(42)), 7);
        assert_eq!(ended_step(Ok(done.clone())), Some(done));
        assert_eq!(ended_step(Err((true, "task 5 was cancelled".into()))), None);
        assert_eq!(
            ended_step(Err((false, "task 5 panicked".into()))),
            Some((StepResult::Failed("workflow step failed: task 5 panicked".into()), 0))
        );
    }

    #[test]
    fn dispatch_table() {
        for (kind, args, expected) in [
            ("now", json!({}), Dispatch::Now),
            ("decide", json!({}), Dispatch::Decide),
            ("log", json!({}), Dispatch::Event),
            ("phase", json!({}), Dispatch::Event),
            ("report", json!({}), Dispatch::Event),
            ("step", json!({}), Dispatch::Step),
            ("artifact", json!({}), Dispatch::Artifact),
            ("mcp", json!({}), Dispatch::External),
            ("deliver", json!({}), Dispatch::External),
            ("callback", json!({}), Dispatch::External),
            ("git", json!({}), Dispatch::External),
            ("herder", json!({}), Dispatch::External),
            ("autopilot.tick", json!({}), Dispatch::External),
            ("autopilot.run", json!({}), Dispatch::Immediate),
            ("http", json!({}), Dispatch::Immediate),
            ("browser", json!({}), Dispatch::Immediate),
            ("state.get", json!({}), Dispatch::Immediate),
            ("state.list", json!({}), Dispatch::Immediate),
            ("state.set", json!({}), Dispatch::Immediate),
            ("state.delete", json!({}), Dispatch::Immediate),
            ("sleep", json!({}), Dispatch::Timer),
            ("wait", json!({"kind":"timer"}), Dispatch::Timer),
            ("wait", json!({"kind":"mcpResource"}), Dispatch::Ignore),
            ("unknown", json!({}), Dispatch::Ignore),
        ] {
            assert_eq!(dispatch(kind, &args), expected, "{kind}");
        }
    }

    #[test]
    fn timer_table() {
        for (kind, args, now, expected) in [
            ("sleep", json!({"value":5}), 10, 15),
            ("wait", json!({"delayMs":5}), 10, 15),
            ("sleep", json!({"value":-1}), 10, 10),
            ("wait", json!({}), 10, 10),
            ("sleep", json!({"value":5}), u64::MAX, u64::MAX),
        ] {
            assert_eq!(timer_due(kind, &args, now), expected);
        }
    }

    #[test]
    fn guarded_table() {
        for (kind, expected) in [
            ("http", true),
            ("browser", true),
            ("state.set", true),
            ("state.delete", true),
            ("state.get", false),
            ("state.list", false),
            ("autopilot.run", false),
        ] {
            assert_eq!(guarded(kind), expected);
        }
    }

    #[test]
    fn checkpoint_table() {
        for (kind, stable, before, after, expected) in [
            ("mcp", false, 1, 1, true),
            ("now", true, 1, 2, true),
            ("now", true, 1, 1, false),
            ("now", false, 1, 2, false),
        ] {
            assert_eq!(checkpoint(kind, stable, before, after), expected);
        }
    }

    #[test]
    fn retry_table() {
        for (retries, limit, expected) in [
            (0, 50, false),
            (49, 50, false),
            (50, 50, true),
            (51, 50, true),
        ] {
            assert_eq!(retry_limit_reached(retries, limit), expected);
        }
    }
}
