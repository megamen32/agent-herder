use super::{PRELUDE, ReplayControls, ReplayInput};
use crate::digest::digest;
use crate::model::StepResult;
use crate::reducer::{Call, ReplayState, finish};
use rquickjs::{CatchResultExt, Context, Runtime, Value as JsValue, function::Func};
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// One replay step: runs `main(args)` against the journal; a missing entry suspends the step.
pub fn run_replay(input: ReplayInput<'_>, controls: ReplayControls) -> StepResult {
    let ReplayInput {
        source,
        journal,
        args,
        key_scheme,
        tool_owners,
    } = input;
    let ReplayControls {
        cancelled,
        cpu,
        native_loader,
        pure_call,
        synchronous_test_gate,
    } = controls;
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
    let state = Arc::new(Mutex::new(ReplayState::new(journal.clone())));
    let host_state = Arc::clone(&state);
    let host_call = Func::from(move |key: String, kind: String, args: String| -> String {
        let parsed_args = serde_json::from_str(&args).unwrap_or(Value::Null);
        // Pure Rust helpers are recomputed from journaled workflow inputs. They
        // have no external effect, so they do not need a separate replay protocol.
        if kind == "rust" {
            let result = parsed_args
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| "workflow_rust_invalid_call".to_owned())
                .and_then(|name| {
                    let input = parsed_args.get("args").unwrap_or(&Value::Null);
                    let handler = pure_call
                        .as_ref()
                        .ok_or_else(|| "workflow_rust_unavailable".to_owned())?;
                    handler(name, input)
                });
            let answer = match result {
                Ok(value) => serde_json::json!({"done": true, "ok": true, "value": value}),
                Err(error) => serde_json::json!({"done": true, "ok": false, "error": error}),
            };
            return serde_json::to_string(&answer).expect("workflow Rust result serializes");
        }
        let mut state = host_state
            .lock()
            .expect("workflow host state is not poisoned");
        let answer = match state.call(key, kind, parsed_args) {
            Call::Answer(answer) => answer,
            Call::ReadReceipt(read) => {
                let loaded = native_loader.as_ref().map(|load| load(&read.saved));
                state.answer_receipt(&read, loaded.as_ref())
            }
        };
        serde_json::to_string(&answer).expect("workflow journal result serializes")
    });
    let lookup_state = Arc::clone(&state);
    let host_lookup = Func::from(move |key: String| -> String {
        let state = lookup_state
            .lock()
            .expect("workflow host state is not poisoned");
        serde_json::to_string(&state.lookup(&key)).expect("workflow journal lookup serializes")
    });

    let result = context.with(|ctx| {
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
            .set("__stableAskKeys", key_scheme.stable_asks)
            .map_err(|error| error.to_string())?;
        ctx.globals()
            .set("__encodedStepNames", key_scheme.encoded_step_names)
            .map_err(|error| error.to_string())?;
        ctx.globals()
            .set("__hash", Func::from(|value: String| digest(value.as_bytes())[..16].to_owned()))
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
            PRELUDE.replace("__TOOL_OWNERS__", &serde_json::json!(tool_owners).to_string()),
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
        .catch(&ctx)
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
        state.lock().expect("workflow host state is not poisoned").pending().to_vec()
    } else { Vec::new() };
    finish(result, pending)
}
