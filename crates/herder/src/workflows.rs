//! Deterministic replay of workflow JavaScript.
//!
//! The JavaScript guest only sees synchronous journal lookups wrapped in
//! native promises. A missing lookup leaves that promise unresolved, so the
//! host can discard the runtime and resume from the beginning after a result
//! is recorded.

use rquickjs::{Context, Runtime, Value as JsValue, function::Func};
use crate::{auth::identity::{Caller, ConnectionIdentity}, mcp::{catalog, transport::{ApplicationFuture, ApplicationPort}}};
use rmcp::model::CallToolResult;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowDefinition {
    pub name: String,
    pub source: String,
    pub triggers: Option<Vec<crate::mcp::catalog::WorkflowTrigger>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockDefinition {
    pub name: String,
    pub source: String,
    pub signature: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct WorkflowFile {
    workflows: Vec<WorkflowDefinition>,
}

/// Durable workflow source storage. The file is replaced atomically so a
/// restart observes either the previous definition or the complete new one.
#[derive(Debug, Clone)]
pub struct WorkflowRepository {
    path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct BlockRepository {
    path: PathBuf,
}

impl WorkflowRepository {
    pub fn open(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
        Ok(Self { path })
    }

    pub fn save(&self, definition: WorkflowDefinition) -> io::Result<WorkflowDefinition> {
        validate_definition(&definition)?;
        let mut file = self.read()?;
        if let Some(existing) = file.workflows.iter_mut().find(|item| item.name == definition.name) {
            *existing = definition.clone();
        } else {
            file.workflows.push(definition.clone());
        }
        file.workflows.sort_by(|left, right| left.name.cmp(&right.name));
        self.write(&file)?;
        Ok(definition)
    }

    pub fn list(&self) -> io::Result<Vec<WorkflowDefinition>> {
        Ok(self.read()?.workflows)
    }

    pub fn get(&self, name: &str) -> io::Result<Option<WorkflowDefinition>> {
        Ok(self.read()?.workflows.into_iter().find(|item| item.name == name))
    }

    fn read(&self) -> io::Result<WorkflowFile> {
        match fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(WorkflowFile::default()),
            Err(error) => Err(error),
        }
    }

    fn write(&self, file: &WorkflowFile) -> io::Result<()> {
        let temporary = self.path.with_extension("tmp");
        let mut output = OpenOptions::new().create(true).truncate(true).write(true).open(&temporary)?;
        serde_json::to_writer(&mut output, file)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        std::io::Write::flush(&mut output)?;
        output.sync_all()?;
        fs::rename(temporary, &self.path)
    }
}

impl BlockRepository {
    pub fn open(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
        Ok(Self { path })
    }

    pub fn save(&self, block: BlockDefinition) -> io::Result<BlockDefinition> {
        if block.name.is_empty() || block.name.len() > 128 || block.source.is_empty() || block.signature.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid block definition"));
        }
        validate_fragment(&block.source)?;
        let mut blocks = self.read()?;
        if let Some(existing) = blocks.iter_mut().find(|item| item.name == block.name) {
            *existing = block.clone();
        } else {
            blocks.push(block.clone());
        }
        blocks.sort_by(|left, right| left.name.cmp(&right.name));
        self.write(&blocks)?;
        Ok(block)
    }

    pub fn list(&self) -> io::Result<Vec<BlockDefinition>> { self.read() }

    pub fn get(&self, name: &str) -> io::Result<Option<BlockDefinition>> {
        Ok(self.read()?.into_iter().find(|item| item.name == name))
    }

    fn read(&self) -> io::Result<Vec<BlockDefinition>> {
        match fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error),
        }
    }

    fn write(&self, blocks: &[BlockDefinition]) -> io::Result<()> {
        let temporary = self.path.with_extension("tmp");
        let mut output = OpenOptions::new().create(true).truncate(true).write(true).open(&temporary)?;
        serde_json::to_writer(&mut output, blocks)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        std::io::Write::flush(&mut output)?;
        output.sync_all()?;
        fs::rename(temporary, &self.path)
    }
}

fn validate_definition(definition: &WorkflowDefinition) -> io::Result<()> {
    if definition.name.is_empty() || definition.name.len() > 128 || definition.source.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid workflow definition"));
    }
    validate_source(&definition.source)
}

pub fn validate_source(source: &str) -> io::Result<()> {
    match run_step(source, &Journal::new()) {
        StepResult::Failed(error) => Err(io::Error::new(io::ErrorKind::InvalidInput, error)),
        StepResult::Completed(_) | StepResult::Suspended(_) => Ok(()),
    }
}

fn validate_fragment(source: &str) -> io::Result<()> {
    validate_source(&format!("{}\nglobalThis.main = async () => undefined;", source))
}

pub fn compose_source(blocks: &[BlockDefinition], source: &str) -> String {
    let mut composed = blocks.iter().map(|block| block.source.as_str()).collect::<Vec<_>>().join("\n");
    if !composed.is_empty() { composed.push('\n'); }
    composed.push_str(source);
    composed
}

pub fn github_wait_ci() -> BlockDefinition {
    BlockDefinition {
        name: "github.waitCI".into(),
        signature: "github.waitCI(owner: string, repo: string, runId: number): Promise<object>".into(),
        source: r#"globalThis.github = globalThis.github || {};
github.waitCI = async (owner, repo, runId) => {
  const result = await mcp("github", "checks.get", { owner, repo, runId });
  if (result && (result.status === "completed" || result.conclusion)) return result;
  await wait({ kind: "timer", delayMs: 30000 });
  return github.waitCI(owner, repo, runId);
};"#.into(),
    }
}

pub struct WorkflowApplication {
    workflows: WorkflowRepository,
    blocks: BlockRepository,
}

impl WorkflowApplication {
    pub fn open(database: &Path) -> io::Result<Self> {
        let workflows = WorkflowRepository::open(database.with_extension("workflows.json"))?;
        let blocks = BlockRepository::open(database.with_extension("blocks.json"))?;
        if blocks.get("github.waitCI")?.is_none() {
            blocks.save(github_wait_ci())?;
        }
        Ok(Self { workflows, blocks })
    }

    fn error(code: &str) -> CallToolResult {
        CallToolResult::structured_error(json!({"code": code, "effect": "none"}))
    }
}

impl ApplicationPort for WorkflowApplication {
    fn call<'a>(&'a self, identity: &'a ConnectionIdentity, request: catalog::Request) -> ApplicationFuture<'a> {
        Box::pin(async move {
            if !matches!(identity.caller(), Caller::Principal(_)) {
                return Some(Self::error("unauthorized"));
            }
            match request {
                catalog::Request::Workflow(catalog::Workflow::Save { name, source, triggers }) => {
                    let blocks = match self.blocks.list() { Ok(blocks) => blocks, Err(_) => return Some(Self::error("workflow_store_unavailable")) };
                    let composed = compose_source(&blocks, &source);
                    if let Err(_) = validate_source(&composed) { return Some(Self::error("workflow_compile_failed")); }
                    match self.workflows.save(WorkflowDefinition { name, source, triggers }) {
                        Ok(definition) => Some(CallToolResult::structured(json!({"workflow": definition}))),
                        Err(_) => Some(Self::error("workflow_store_unavailable")),
                    }
                }
                catalog::Request::Workflow(catalog::Workflow::List {}) => self.workflows.list().ok().map(|workflows| CallToolResult::structured(json!({"workflows": workflows}))).or(Some(Self::error("workflow_store_unavailable"))),
                catalog::Request::Workflow(catalog::Workflow::Get { name }) => self.workflows.get(&name).ok().flatten().map(|workflow| CallToolResult::structured(json!({"workflow": workflow}))).or(Some(Self::error("workflow_not_found"))),
                catalog::Request::Block(catalog::Block::Save { name, source, signature }) => match self.blocks.save(BlockDefinition { name, source, signature }) { Ok(block) => Some(CallToolResult::structured(json!({"block": block}))), Err(_) => Some(Self::error("block_compile_failed")) },
                catalog::Request::Block(catalog::Block::List {}) => self.blocks.list().ok().map(|blocks| CallToolResult::structured(json!({"blocks": blocks}))).or(Some(Self::error("block_store_unavailable"))),
                catalog::Request::Block(catalog::Block::Get { name }) => self.blocks.get(&name).ok().flatten().map(|block| CallToolResult::structured(json!({"block": block}))).or(Some(Self::error("block_not_found"))),
                catalog::Request::Workflow(catalog::Workflow::Run { .. } | catalog::Workflow::Status { .. } | catalog::Workflow::Cancel { .. } | catalog::Workflow::Trigger { .. }) => Some(Self::error("workflow_runtime_not_connected")),
                catalog::Request::Wait(_) => Some(Self::error("wait_runtime_not_connected")),
                _ => None,
            }
        })
    }
}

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
    fn repository_replaces_definitions_atomically_and_reopens() {
        let directory = tempfile::tempdir().unwrap();
        let repository = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
        let definition = WorkflowDefinition {
            name: "pong".into(),
            source: "async function main() { return await now(); }".into(),
            triggers: None,
        };
        repository.save(definition.clone()).unwrap();
        assert_eq!(repository.get("pong").unwrap(), Some(definition.clone()));
        let reopened = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
        assert_eq!(reopened.list().unwrap(), vec![definition]);
    }

    #[test]
    fn repository_rejects_javascript_parse_errors_before_persisting() {
        let directory = tempfile::tempdir().unwrap();
        let repository = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
        let result = repository.save(WorkflowDefinition {
            name: "broken".into(),
            source: "async function main( {".into(),
            triggers: None,
        });
        assert!(result.is_err());
        assert!(repository.list().unwrap().is_empty());
    }

    #[test]
    fn block_repository_lists_typed_blocks_and_composes_github_wait_ci() {
        let directory = tempfile::tempdir().unwrap();
        let repository = BlockRepository::open(directory.path().join("blocks.json")).unwrap();
        let github = github_wait_ci();
        repository.save(github.clone()).unwrap();
        assert_eq!(repository.get("github.waitCI").unwrap(), Some(github.clone()));
        assert!(repository.list().unwrap()[0].signature.contains("Promise"));
        let source = compose_source(&[github], "globalThis.main = async function main() { return github.waitCI('o', 'r', 1); }");
        validate_source(&source).unwrap();
    }
}
