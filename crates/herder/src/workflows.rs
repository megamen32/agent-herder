//! Deterministic replay of workflow JavaScript.
//!
//! The JavaScript guest only sees synchronous journal lookups wrapped in
//! native promises. A missing lookup leaves that promise unresolved, so the
//! host can discard the runtime and resume from the beginning after a result
//! is recorded.

use rquickjs::{Context, Runtime, Value as JsValue, function::Func};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::{Arc, Mutex}};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum JournalValue {
    Ok { ok: bool, value: Value },
    Err { ok: bool, error: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingCall {
    pub key: String,
    pub kind: String,
    pub args: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StepResult {
    Completed(Value),
    Failed(String),
    Suspended(Vec<PendingCall>),
}

pub type Journal = BTreeMap<String, JournalValue>;

#[derive(Default)]
struct HostState {
    journal: Journal,
    pending: Vec<PendingCall>,
}

const PRELUDE: &str = r#"
const __sequence = { value: 0 };
const __c = (kind, args) => {
  const key = `${__sequence.value++}:${kind}`;
  const raw = JSON.parse(__call(key, kind, JSON.stringify(args)));
  if (raw.done) return raw.ok === false ? Promise.reject(raw.error) : Promise.resolve(raw.value);
  return new Promise(() => {});
};
const agent = (harness, model) => ({ ask: prompt => __c("agent.ask", { harness, model, prompt }) });
const sleep = value => __c("sleep", { value });
const wait = condition => __c("wait", condition);
const mcp = (target, tool, args) => __c("mcp", { target, tool, args });
const deliver = value => __c("deliver", value);
const callback = (sessionId, text) => __c("callback", { sessionId, text });
const now = () => __c("now", {});
const log = value => __c("log", { value });
const phase = value => __c("phase", { value });
const retry = async (count, fn) => {
  let last;
  for (let attempt = 0; attempt < count; attempt++) {
    try { return await fn(attempt); } catch (error) { last = error; }
  }
  throw last;
};
const fallback = async (...fns) => {
  let last;
  for (const fn of fns) {
    try { return await fn(); } catch (error) { last = error; }
  }
  throw last;
};
globalThis.Date = undefined;
globalThis.fetch = undefined;
globalThis.setTimeout = undefined;
globalThis.setInterval = undefined;
globalThis.clearTimeout = undefined;
globalThis.clearInterval = undefined;
Math.random = undefined;
"#;

pub fn run_step(source: &str, journal: &Journal) -> StepResult {
    let runtime = match Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => return StepResult::Failed(error.to_string()),
    };
    runtime.set_max_stack_size(256 * 1024);
    let context = match Context::full(&runtime) {
        Ok(context) => context,
        Err(error) => return StepResult::Failed(error.to_string()),
    };
    let state = Arc::new(Mutex::new(HostState { journal: journal.clone(), pending: Vec::new() }));
    let host_state = Arc::clone(&state);
    let host_call = Func::from(move |key: String, kind: String, args: String| -> String {
        let parsed_args = serde_json::from_str(&args).unwrap_or(Value::Null);
        let mut state = host_state.lock().expect("workflow host state is not poisoned");
        if let Some(result) = state.journal.get(&key) {
            return serde_json::to_string(&match result {
                JournalValue::Ok { value, .. } => json!({"done": true, "ok": true, "value": value}),
                JournalValue::Err { error, .. } => json!({"done": true, "ok": false, "error": error}),
            }).expect("workflow journal result serializes");
        }
        if !state.pending.iter().any(|call| call.key == key) {
            state.pending.push(PendingCall { key, kind, args: parsed_args });
        }
        r#"{"done":false}"#.to_owned()
    });

    let result = context.with(|ctx| {
        ctx.globals().set("__call", host_call).map_err(|error| error.to_string())?;
        ctx.eval::<(), _>(format!("{}\n{}\n{}", PRELUDE, source, r#"
globalThis.__result = undefined;
globalThis.__error = undefined;
(async () => {
  try { globalThis.__result = await main(); }
  catch (error) { globalThis.__error = String(error); }
})();
"#)).map_err(|error| error.to_string())?;
        // `drain_jobs` executes every currently queued promise job. An
        // unresolved facade promise contributes no job, which is exactly the
        // suspended state required by replay.
        ctx.drain_jobs().map_err(|error| error.to_string())?;
        let error: Option<String> = ctx.globals().get("__error").map_err(|error| error.to_string())?;
        let result: Option<JsValue> = ctx.globals().get("__result").map_err(|error| error.to_string())?;
        let json_result = result
            .map(|value| ctx.json_stringify(value))
            .transpose().map_err(|error| error.to_string())?
            .flatten()
            .map(|value| serde_json::from_str::<Value>(&value.to_string().unwrap_or_default()).unwrap_or(Value::Null));
        Ok::<_, String>((error, json_result))
    });

    match result {
        Err(error) => StepResult::Failed(error),
        Ok((Some(error), _)) => StepResult::Failed(error),
        Ok((None, Some(value))) => StepResult::Completed(value),
        Ok((None, None)) => StepResult::Suspended(state.lock().expect("workflow host state is not poisoned").pending.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(journal: &mut Journal, key: &str, value: Value) {
        journal.insert(key.into(), JournalValue::Ok { ok: true, value });
    }

    #[test]
    fn replays_three_sequential_calls_and_parallel_calls() {
        let source = r#"async function main() {
            const a = await now();
            const b = await mcp("target", "one", {});
            const c = await sleep(10);
            const [d, e] = await Promise.all([mcp("target", "two", {}), mcp("target", "three", {})]);
            return [a, b, c, d, e];
        }"#;
        let mut journal = Journal::new();
        assert_eq!(run_step(source, &journal), StepResult::Suspended(vec![
            PendingCall { key: "0:now".into(), kind: "now".into(), args: json!({}) },
        ]));
        add(&mut journal, "0:now", json!(1));
        assert_eq!(run_step(source, &journal), StepResult::Suspended(vec![
            PendingCall { key: "1:mcp".into(), kind: "mcp".into(), args: json!({"target":"target","tool":"one","args":{}}) },
        ]));
        add(&mut journal, "1:mcp", json!(2));
        assert_eq!(run_step(source, &journal), StepResult::Suspended(vec![
            PendingCall { key: "2:sleep".into(), kind: "sleep".into(), args: json!({"value":10}) },
        ]));
        add(&mut journal, "2:sleep", Value::Null);
        assert_eq!(run_step(source, &journal), StepResult::Suspended(vec![
            PendingCall { key: "3:mcp".into(), kind: "mcp".into(), args: json!({"target":"target","tool":"two","args":{}}) },
            PendingCall { key: "4:mcp".into(), kind: "mcp".into(), args: json!({"target":"target","tool":"three","args":{}}) },
        ]));
        add(&mut journal, "3:mcp", json!(4));
        add(&mut journal, "4:mcp", json!(5));
        assert_eq!(run_step(source, &journal), StepResult::Completed(json!([1, 2, null, 4, 5])));
    }

    #[test]
    fn compose_source_concatenates_blocks_and_keeps_user_source_last() {
        let block = BlockDefinition {
            name: "helper".into(),
            signature: "helper(): Promise<void>".into(),
            source: "globalThis.helper = async () => 1;".into(),
        };
        let user = "async function main() { return await helper(); }";
        let composed = compose_source(&[block], user);
        let expected = format!(
            "{}\n{}",
            "globalThis.helper = async () => 1;",
            user
        );
        assert_eq!(composed, expected);
        validate_source(&composed).unwrap();
    }

    #[test]
    fn compose_source_with_no_blocks_returns_user_source_unchanged() {
        let user = "async function main() { return await now(); }";
        assert_eq!(compose_source(&[], user), user);
        validate_source(user).unwrap();
    }

    #[test]
    fn compose_source_preserves_block_order_and_isolates_fragments_with_semicolons() {
        let first = BlockDefinition {
            name: "a".into(),
            signature: "a(): void".into(),
            source: "globalThis.a = 1".into(),
        };
        let second = BlockDefinition {
            name: "b".into(),
            signature: "b(): void".into(),
            source: "globalThis.b = 2".into(),
        };
        let user = "async function main() { return a + b; }";
        let composed = compose_source(&[first, second], user);
        let expected = "globalThis.a = 1\nglobalThis.b = 2\nasync function main() { return a + b; }";
        assert_eq!(composed, expected);
        validate_source(&composed).unwrap();
    }
}
