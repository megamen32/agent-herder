use super::super::*;
use super::prelude::PRELUDE;
use rquickjs::{Context, Runtime, Value as JsValue, function::Func};
#[cfg(test)]
#[path = "quickjs_tests.rs"]
mod tests;

#[derive(Default)]
struct HostState {
    journal: Journal,
    pending: Vec<PendingCall>,
}

/// One replay step: `args` is what `main` receives; a missing journal entry suspends the step.
pub fn run_step(source: &str, journal: &Journal, args: &Value) -> StepResult {
    run_step_with_ask_keys(source, journal, args, true)
}

pub(in crate::workflows) fn run_step_with_ask_keys(
    source: &str,
    journal: &Journal,
    args: &Value,
    stable_ask_keys: bool,
) -> StepResult {
    run_step_interruptible(
        source,
        journal,
        args,
        stable_ask_keys,
        Arc::new(AtomicBool::new(false)),
        None,
        None,
        #[cfg(test)]
        None,
    )
}
pub(in crate::workflows) fn run_step_interruptible(
    source: &str,
    journal: &Journal,
    args: &Value,
    stable_ask_keys: bool,
    cancelled: Arc<AtomicBool>,
    cpu: Option<(u64, Arc<AtomicU64>)>,
    native_loader: Option<native_exec::ReplayLoader>,
    #[cfg(test)] synchronous_test_gate: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
) -> StepResult {
    run_replay(ReplayInput { source, journal, args, stable_ask_keys }, ReplayControls { cancelled, cpu, native_loader, #[cfg(test)] synchronous_test_gate })
}
struct ReplayInput<'a> { source: &'a str, journal: &'a Journal, args: &'a Value, stable_ask_keys: bool }
struct ReplayControls { cancelled: Arc<AtomicBool>, cpu: Option<(u64, Arc<AtomicU64>)>, native_loader: Option<native_exec::ReplayLoader>, #[cfg(test)] synchronous_test_gate: Option<Arc<dyn Fn() -> bool + Send + Sync>> }
fn run_replay(input: ReplayInput<'_>, controls: ReplayControls) -> StepResult {
    let ReplayInput { source, journal, args, stable_ask_keys } = input;
    let ReplayControls { cancelled, cpu, native_loader, #[cfg(test)] synchronous_test_gate } = controls;
    let runtime = match Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => return StepResult::Failed(error.to_string()),
    };
    let started = Instant::now();
    let exceeded = Arc::new(AtomicBool::new(false));
    let hit = Arc::clone(&exceeded);
    let handler_cpu = cpu.clone();
    runtime.set_interrupt_handler(Some(Box::new(move || {
        let over = handler_cpu.as_ref().is_some_and(|(used, limit)| {
            let limit = limit.load(Ordering::Relaxed);
            limit != u64::MAX
                && u128::from(*used) + started.elapsed().as_millis() >= u128::from(limit)
        });
        if over {
            hit.store(true, Ordering::Relaxed);
        }
        cancelled.load(Ordering::Relaxed) || over
    })));
    runtime.set_max_stack_size(256 * 1024);
    let context = match Context::full(&runtime) {
        Ok(context) => context,
        Err(error) => return StepResult::Failed(error.to_string()),
    };
    let state = Arc::new(Mutex::new(HostState {
        journal: journal.clone(),
        pending: Vec::new(),
    }));
    let host_state = Arc::clone(&state);
    let host_call = Func::from(move |key: String, kind: String, args: String| -> String {
        let parsed_args = serde_json::from_str(&args).unwrap_or(Value::Null);
        let mut state = host_state
            .lock()
            .expect("workflow host state is not poisoned");
        if let Some(result) = state.journal.get(&key) {
            return serde_json::to_string(&journal_response(
                result,
                &parsed_args,
                native_loader.as_ref(),
            ))
            .expect("workflow journal result serializes");
        }
        if !state.pending.iter().any(|call| call.key == key) {
            let issued_rev = journal_revision(&state.journal);
            state.pending.push(PendingCall {
                key,
                kind,
                args: parsed_args,
                issued_rev,
            });
        }
        r#"{"done":false}"#.to_owned()
    });
    let lookup_state = Arc::clone(&state);
    let host_lookup = Func::from(move |key: String| -> String {
        let state = lookup_state
            .lock()
            .expect("workflow host state is not poisoned");
        serde_json::to_string(&match state.journal.get(&key) {
            Some(value) => journal_response(value, &Value::Null, None),
            None => json!({"done": false}),
        })
        .expect("workflow journal lookup serializes")
    });

    let result = context.with(|ctx| {
        #[cfg(test)]
        if let Some(gate) = synchronous_test_gate {
            ctx.globals()
                .set("__testGate", Func::from(move || gate()))
                .map_err(|error| error.to_string())?;
        }
        ctx.globals()
            .set("__call", host_call)
            .map_err(|error| error.to_string())?;
        ctx.globals()
            .set("__lookup", host_lookup)
            .map_err(|error| error.to_string())?;
        ctx.globals()
            .set("__stableAskKeys", stable_ask_keys)
            .map_err(|error| error.to_string())?;
        ctx.globals()
            .set("__hash", Func::from(|value: String| digest(value.as_bytes())[..16].to_owned()))
            .map_err(|error| error.to_string())?;
        use crate::application::claude_web_parent::limit_handoff;
        ctx.globals().set("__limitHandoffDeadline", Func::from(|reset: f64, now: f64| limit_handoff::deadline(reset as u64, now as u64) as f64))
            .map_err(|error| error.to_string())?;
        ctx.globals().set("__limitHandoffRetryDelay", Func::from(|deadline: f64, now: f64| limit_handoff::retry_delay(deadline as u64, now as u64) as f64))
            .map_err(|error| error.to_string())?;
        ctx.globals().set("__limitHandoffRetryCreate", Func::from(|effect: String| limit_handoff::retry_create(&effect)))
            .map_err(|error| error.to_string())?;
        ctx.globals().set("__limitHandoffRetryError", Func::from(|error: String| limit_handoff::retry_relay_error(&error)))
            .map_err(|error| error.to_string())?;
        let source_cpu = cpu.clone();
        ctx.globals().set("__setCpuLimit", Func::from(move |value: u64| {
            if let Some((_, limit)) = &source_cpu {
                let _ = limit.compare_exchange(u64::MAX, value, Ordering::Relaxed, Ordering::Relaxed);
            }
        })).map_err(|error| error.to_string())?;
        // The arguments travel as a JSON string literal, so no script text is ever interpolated.
        let args_literal = if args.is_null() {
            "undefined".to_owned()
        } else {
            format!(
                "JSON.parse({})",
                serde_json::to_string(&args.to_string()).expect("JSON text serializes")
            )
        };
        ctx.eval::<(), _>(format!(
            "{}\n{{\n{}\nglobalThis.__args = {args_literal};\n{}\n}}",
            PRELUDE.replace("__TOOL_OWNERS__", &serde_json::json!(crate::adapters::profiles::TOOL_OWNERS).to_string()),
            source,
            r#"
globalThis.__result = undefined;
globalThis.__error = undefined;
if (typeof limits !== "undefined" && limits && Number.isSafeInteger(limits.cpuMs) && limits.cpuMs >= 0) __setCpuLimit(limits.cpuMs);
(async () => {
  try { globalThis.__result = await main(globalThis.__args); }
  catch (error) { globalThis.__error = String(error); }
})();
"#
        ))
        .map_err(|error| error.to_string())?;
        // `drain_jobs` executes every currently queued promise job. An
        // unresolved facade promise contributes no job, which is exactly the
        // suspended state required by replay.
        ctx.drain_jobs().map_err(|error| error.to_string())?;
        // New native-enabled runs save the completion order of every helper.
        // Drain continuations between settlements so mixed and nested branches
        // allocate the same later journal positions after a restart. Legacy
        // unsequenced journals retain their existing promise behavior.
        while ctx.eval::<bool, _>("globalThis.__resolveNextSettlement()")
            .map_err(|error| error.to_string())? {
            ctx.drain_jobs().map_err(|error| error.to_string())?;
        }
        let error: Option<String> = ctx
            .globals()
            .get("__error")
            .map_err(|error| error.to_string())?;
        let result: Option<JsValue> = ctx
            .globals()
            .get("__result")
            .map_err(|error| error.to_string())?;
        let json_result = result
            .map(|value| ctx.json_stringify(value))
            .transpose()
            .map_err(|error| error.to_string())?
            .flatten()
            .map(|value| {
                serde_json::from_str::<Value>(&value.to_string().unwrap_or_default())
                    .unwrap_or(Value::Null)
            });
        Ok::<_, String>((error, json_result))
    });

    if exceeded.load(Ordering::Relaxed) {
        let limit = cpu
            .as_ref()
            .map(|(_, limit)| limit.load(Ordering::Relaxed))
            .unwrap_or(0);
        return StepResult::Failed(format!("cpu_budget_exceeded: {limit}"));
    }
    let pending = if matches!(result, Ok((None, None))) {
        state.lock().expect("workflow host state is not poisoned").pending.clone()
    } else { Vec::new() };
    replay_result(result, pending)
}
fn replay_result(result: Result<(Option<String>, Option<Value>), String>, pending: Vec<PendingCall>) -> StepResult {
    match result {
        Err(error) => StepResult::Failed(error),
        Ok((Some(error), _)) => StepResult::Failed(error),
        Ok((None, Some(value))) => StepResult::Completed(value),
        // No result and nothing pending means main returned undefined: the run is complete.
        Ok((None, None)) => {
            if pending.is_empty() {
                StepResult::Completed(Value::Null)
            } else {
                StepResult::Suspended(pending)
            }
        }
    }
}

