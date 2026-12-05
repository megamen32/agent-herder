//! Deterministic replay of workflow JavaScript.
//!
//! The JavaScript guest only sees synchronous journal lookups wrapped in
//! native promises. A missing lookup leaves that promise unresolved, so the
//! host can discard the runtime and resume from the beginning after a result
//! is recorded.

use crate::{
    application::automation_jobs::{JobRecord, JobRegistry, JobState},
    auth::identity::{Caller, ConnectionIdentity},
    mcp::{
        catalog,
        transport::{ApplicationFuture, ApplicationPort},
    },
};
use rmcp::model::CallToolResult;
use rquickjs::{function::Func, Context, Runtime, Value as JsValue};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
};

/// Verify a GitHub webhook signature without retaining the webhook secret.
/// The comparison is constant-time and accepts only the documented sha256
/// prefix.
pub fn verify_github_signature(secret: &[u8], body: &[u8], header: &str) -> bool {
    let Some(encoded) = header.strip_prefix("sha256=") else {
        return false;
    };
    let expected = hmac_sha256(secret, body);
    let Ok(actual) = hex_bytes(encoded) else {
        return false;
    };
    actual.len() == expected.len()
        && actual
            .iter()
            .zip(expected.iter())
            .fold(0u8, |difference, (left, right)| difference | (left ^ right))
            == 0
}

fn hmac_sha256(secret: &[u8], body: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};

    let mut key = [0u8; 64];
    if secret.len() > key.len() {
        key[..32].copy_from_slice(&Sha256::digest(secret));
    } else {
        key[..secret.len()].copy_from_slice(secret);
    }
    let mut inner = [0u8; 64];
    let mut outer = [0u8; 64];
    for index in 0..64 {
        inner[index] = key[index] ^ 0x36;
        outer[index] = key[index] ^ 0x5c;
    }
    let mut digest = Sha256::new();
    digest.update(inner);
    digest.update(body);
    let inner_digest = digest.finalize();
    let mut digest = Sha256::new();
    digest.update(outer);
    digest.update(inner_digest);
    digest.finalize().into()
}

fn hex_bytes(value: &str) -> Result<Vec<u8>, ()> {
    if value.len() % 2 != 0 {
        return Err(());
    }
    (0..value.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&value[index..index + 2], 16).map_err(|_| ()))
        .collect()
}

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
        if let Some(existing) = file
            .workflows
            .iter_mut()
            .find(|item| item.name == definition.name)
        {
            *existing = definition.clone();
        } else {
            file.workflows.push(definition.clone());
        }
        file.workflows
            .sort_by(|left, right| left.name.cmp(&right.name));
        self.write(&file)?;
        Ok(definition)
    }

    pub fn list(&self) -> io::Result<Vec<WorkflowDefinition>> {
        Ok(self.read()?.workflows)
    }

    pub fn get(&self, name: &str) -> io::Result<Option<WorkflowDefinition>> {
        Ok(self
            .read()?
            .workflows
            .into_iter()
            .find(|item| item.name == name))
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
        let mut output = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&temporary)?;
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
        if block.name.is_empty()
            || block.name.len() > 128
            || block.source.is_empty()
            || block.signature.is_empty()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid block definition",
            ));
        }
        let declaration = block_declaration(&block.signature).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "invalid block signature")
        })?;
        validate_fragment(&declaration, &block.source)?;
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

    pub fn list(&self) -> io::Result<Vec<BlockDefinition>> {
        let mut blocks = self.read()?;
        let builtin = github_wait_ci();
        if !blocks.iter().any(|block| block.name == builtin.name) {
            blocks.push(builtin);
            blocks.sort_by(|left, right| left.name.cmp(&right.name));
        }
        Ok(blocks)
    }

    pub fn get(&self, name: &str) -> io::Result<Option<BlockDefinition>> {
        Ok(self.list()?.into_iter().find(|block| block.name == name))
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
        let mut output = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&temporary)?;
        serde_json::to_writer(&mut output, blocks)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        std::io::Write::flush(&mut output)?;
        output.sync_all()?;
        fs::rename(temporary, &self.path)
    }
}

fn validate_definition(definition: &WorkflowDefinition) -> io::Result<()> {
    if definition.name.is_empty() || definition.name.len() > 128 || definition.source.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid workflow definition",
        ));
    }
    validate_source(&definition.source)
}

fn workflow_triggers_from_source(source: &str) -> Option<Vec<catalog::WorkflowTrigger>> {
    let marker = "export const on";
    let start = source.find(marker)?.checked_add(marker.len())?;
    let equals = source[start..].find('=')?.checked_add(start)?;
    let object_start = source[equals + 1..].find('{')?.checked_add(equals + 1)?;
    let mut depth = 0usize;
    let mut quote = None;
    let mut object_end = None;
    for (offset, character) in source[object_start..].char_indices() {
        match (quote, character) {
            (Some(current), value) if value == current => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(character),
            (None, '{') => depth += 1,
            (None, '}') if depth == 1 => {
                object_end = Some(object_start + offset + 1);
                break;
            }
            (None, '}') if depth > 0 => depth -= 1,
            _ => {}
        }
    }
    let object = source.get(object_start..object_end?)?;
    let mut json_object = String::with_capacity(object.len());
    let mut chars = object.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '\'' {
            json_object.push('"');
            for value in chars.by_ref() {
                if value == '\'' {
                    break;
                }
                json_object.push(value);
            }
            json_object.push('"');
        } else {
            json_object.push(character);
        }
    }
    let mut normalized = String::with_capacity(json_object.len());
    let mut chars = json_object.chars().peekable();
    while let Some(character) = chars.next() {
        if character.is_ascii_alphabetic() || character == '_' {
            let mut identifier = character.to_string();
            while let Some(next) = chars.peek().copied()
                && (next.is_ascii_alphanumeric() || next == '_')
            {
                identifier.push(next);
                chars.next();
            }
            if chars.peek() == Some(&':') {
                normalized.push('"');
                normalized.push_str(&identifier);
                normalized.push('"');
            } else {
                normalized.push_str(&identifier);
            }
        } else {
            normalized.push(character);
        }
    }
    let value: Value = serde_json::from_str(&normalized.replace(",}", "}")).ok()?;
    let object = value.as_object()?;
    let webhook = object.get("webhook").cloned();
    let cron = object.get("cron").and_then(Value::as_str).map(str::to_owned);
    (webhook.is_some() || cron.is_some()).then_some(vec![catalog::WorkflowTrigger {
        webhook,
        cron,
    }])
}

pub fn validate_source(source: &str) -> io::Result<()> {
    let compiled = compile_workflow(source)?;
    match run_step(&compiled, &Journal::new()) {
        StepResult::Failed(error) => Err(io::Error::new(io::ErrorKind::InvalidInput, error)),
        StepResult::Completed(_) | StepResult::Suspended(_) => Ok(()),
    }
}

const FACADE_DTS: &str = r#"
declare var globalThis: any;
declare var workflowGlobal: any;
declare function agent(harness: string, model?: string): { ask<T = string>(prompt: string): Promise<T> };
declare function sleep(value: number): Promise<null>;
declare function wait(condition: unknown): Promise<unknown>;
declare function mcp(target: string, tool: string, args: unknown): Promise<any>;
declare function deliver(value: unknown): Promise<null>;
declare function callback(sessionId: string, text: string): Promise<null>;
declare function now(): Promise<number>;
declare function log(value: unknown): Promise<null>;
declare function phase(value: string): Promise<null>;
declare function retry<T>(count: number, fn: (attempt: number) => Promise<T>): Promise<T>;
declare function fallback<T>(...fns: Array<() => Promise<T>>): Promise<T>;
"#;

const TYPESCRIPT_DRIVER: &str = r#"
const fs = require('fs');
const ts = require(process.argv[1]);
const sourcePath = process.argv[2];
const facadePath = process.argv[3];
const source = fs.readFileSync(sourcePath, 'utf8');
const typecheckSource = source.replace(/\bglobalThis\./g, 'workflowGlobal.');
fs.writeFileSync(sourcePath + '.typecheck.ts', typecheckSource);
const options = {
  strict: true,
  target: ts.ScriptTarget.ES2020,
  module: ts.ModuleKind.ESNext,
  lib: ['lib.es2020.d.ts'],
  noEmit: true,
  skipLibCheck: true,
};
const typecheckPath = sourcePath + '.typecheck.ts';
const program = ts.createProgram([typecheckPath, facadePath], options);
const diagnostics = ts.getPreEmitDiagnostics(program).filter(d => !d.file || d.file.fileName === typecheckPath);
if (diagnostics.length) {
  const host = { getCanonicalFileName: f => f, getCurrentDirectory: () => process.cwd(), getNewLine: () => '\n' };
  process.stderr.write(ts.formatDiagnosticsWithColorAndContext(diagnostics, host));
  process.exit(2);
}
const runnable = source
  .replace(/export\s+default\s+/g, 'globalThis.main = ')
  .replace(/export\s+(?=(const|let|var|function|class)\b)/g, '');
process.stdout.write(ts.transpileModule(runnable, {
  compilerOptions: { target: ts.ScriptTarget.ES2020, module: ts.ModuleKind.None },
}).outputText);
"#;

fn typescript_module() -> Option<PathBuf> {
    let configured = std::env::var_os("AGENT_HERDER_TYPESCRIPT_MODULE").map(PathBuf::from);
    let discovered = std::env::current_dir().ok().into_iter().flat_map(|dir| {
        dir.ancestors()
            .map(|ancestor| ancestor.join("node_modules/typescript/lib/typescript.js"))
            .collect::<Vec<_>>()
    });
    configured
        .into_iter()
        .chain(discovered)
        .find(|path| path.is_file())
}

pub fn compile_workflow(source: &str) -> io::Result<String> {
    for (needle, message) in [
        (
            "Date.now",
            "Date.now is unavailable in workflows; use now()",
        ),
        ("Math.random", "Math.random is unavailable in workflows"),
        (
            "setTimeout",
            "timers are unavailable in workflows; use sleep()",
        ),
        (
            "setInterval",
            "timers are unavailable in workflows; use sleep()",
        ),
    ] {
        if source.contains(needle) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
        }
    }
    let module = typescript_module().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "TypeScript compiler is unavailable",
        )
    })?;
    let directory = tempfile::tempdir()?;
    let source_path = directory.path().join("workflow.ts");
    let facade_path = directory.path().join("workflow-facade.d.ts");
    fs::write(&source_path, source)?;
    fs::write(&facade_path, FACADE_DTS)?;
    let output = Command::new("node")
        .arg("-e")
        .arg(TYPESCRIPT_DRIVER)
        .arg(&module)
        .arg(&source_path)
        .arg(&facade_path)
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            if detail.is_empty() {
                "workflow typecheck failed".into()
            } else {
                detail
            },
        ));
    }
    String::from_utf8(output.stdout)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn validate_fragment(declaration: &str, source: &str) -> io::Result<()> {
    validate_source(&format!(
        "{}\n{}\nglobalThis.main = async () => undefined;",
        declaration, source
    ))
}

pub fn compose_source(blocks: &[BlockDefinition], source: &str) -> String {
    let declarations = blocks
        .iter()
        .filter_map(|block| block_declaration(&block.signature))
        .collect::<Vec<_>>()
        .join("\n");
    let mut composed = blocks
        .iter()
        .map(|block| block.source.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let mut prefix = declarations;
    if !prefix.is_empty() {
        prefix.push('\n');
    }
    prefix.push_str(&composed);
    composed = prefix;
    if !composed.is_empty() {
        composed.push('\n');
    }
    composed.push_str(source);
    composed
}

fn block_declaration(signature: &str) -> Option<String> {
    let signature = signature.trim().trim_end_matches(';').trim();
    let (path, tail) = if let Some(open) = signature.find('(') {
        (&signature[..open], &signature[open..])
    } else {
        signature
            .split_once(':')
            .map(|(path, _)| (path, &signature[path.len()..]))?
    };
    let mut names = path.trim().split('.').collect::<Vec<_>>();
    let member = names.pop()?.trim();
    if names.is_empty()
        || member.is_empty()
        || names
            .iter()
            .any(|name| name.is_empty() || !is_identifier(name))
        || !is_identifier(member)
    {
        return None;
    }
    let namespace = names.join(".");
    if tail.starts_with('(') {
        let function_type = tail.replacen("):", ") =>", 1);
        Some(format!(
            "declare var {namespace}: {{ {member}: {function_type}; }}"
        ))
    } else {
        let ty = tail.strip_prefix(':')?.trim();
        if ty.is_empty() {
            return None;
        }
        Some(format!("declare var {namespace}: {{ {member}: {ty}; }}"))
    }
}

fn is_identifier(value: &str) -> bool {
    value.chars().enumerate().all(|(index, ch)| {
        if index == 0 {
            ch == '_' || ch == '$' || ch.is_ascii_alphabetic()
        } else {
            ch == '_' || ch == '$' || ch.is_ascii_alphanumeric()
        }
    })
}

pub fn github_wait_ci() -> BlockDefinition {
    BlockDefinition {
        name: "github.waitCI".into(),
        signature: "github.waitCI(owner: string, repo: string, runId: number): Promise<object>"
            .into(),
        source: r#"globalThis.github = globalThis.github || {};
github.waitCI = async (owner: string, repo: string, runId: number) => {
  const result = await mcp("github", "checks.get", { owner, repo, runId });
  if (result && (result.status === "completed" || result.conclusion)) return result;
  await wait({ kind: "timer", delayMs: 30000 });
  return github.waitCI(owner, repo, runId);
};"#
        .into(),
    }
}

pub struct WorkflowApplication {
    workflows: WorkflowRepository,
    blocks: BlockRepository,
    jobs: Arc<JobRegistry>,
    host: Option<Arc<WorkflowHost>>,
    inflight: Arc<Mutex<BTreeMap<String, String>>>,
}

pub trait WorkflowCompletionReader: Send + Sync {
    fn completion(&self, native_session_id: &str) -> Result<Option<String>, String>;
}

pub trait WorkflowCallback: Send + Sync {
    fn send(&self, session_id: &str, text: &str, input_id: &str) -> Result<Value, String>;
}

pub struct CloudWorkflowCallback;

impl WorkflowCallback for CloudWorkflowCallback {
    fn send(&self, session_id: &str, text: &str, input_id: &str) -> Result<Value, String> {
        use crate::application::claude_web_parent::{CloudSessionSender, ClaudeCliCloudSessionSender};

        ClaudeCliCloudSessionSender::default()
            .send_message(session_id, text, input_id)
            .map_err(|error| error.message)
    }
}

pub trait WorkflowCreateResolver: Send + Sync {
    fn resolve_create<'a>(&'a self, task_id: &'a str) -> ApplicationFuture<'a>;
}

pub struct WorkflowHost {
    pub identity: ConnectionIdentity,
    pub create: Arc<dyn ApplicationPort>,
    pub create_resolver: Option<Arc<dyn WorkflowCreateResolver>>,
    pub deliver: Arc<dyn ApplicationPort>,
    pub mcp: Option<Arc<crate::application::fleet::relay::Relay>>,
    pub callback: Option<Arc<dyn WorkflowCallback>>,
    pub reader: Arc<dyn WorkflowCompletionReader>,
    pub instance_ref: String,
    pub cwd: String,
}

impl WorkflowApplication {
    pub fn open(database: &Path) -> io::Result<Self> {
        let workflows = WorkflowRepository::open(database.with_extension("workflows.json"))?;
        let blocks = BlockRepository::open(database.with_extension("blocks.json"))?;
        let jobs = Arc::new(JobRegistry::open(
            database.with_extension("workflow-jobs.json"),
        )?);
        Ok(Self {
            workflows,
            blocks,
            jobs,
            host: None,
            inflight: Arc::new(Mutex::new(BTreeMap::new())),
        })
    }

    pub fn with_host(mut self, host: WorkflowHost) -> Self {
        self.host = Some(Arc::new(host));
        self
    }

    pub fn start_tick(self: &Arc<Self>) {
        let application = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                application.tick();
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        });
    }

    fn clone_for_task(&self) -> Arc<Self> {
        Arc::new(Self {
            workflows: self.workflows.clone(),
            blocks: self.blocks.clone(),
            jobs: Arc::clone(&self.jobs),
            host: self.host.clone(),
            inflight: Arc::clone(&self.inflight),
        })
    }

    fn start_run(
        &self,
        name: String,
        source: String,
        args: Value,
    ) -> Result<JobRecord, &'static str> {
        let request_key = format!(
            "{}:{}",
            name,
            serde_json::to_string(&args).unwrap_or_default()
        );
        let job = self
            .jobs
            .start("workflow", request_key, None)
            .map_err(|_| "workflow_store_unavailable")?;
        let blocks = self
            .blocks
            .list()
            .map_err(|_| "workflow_store_unavailable")?;
        let source = compile_workflow(&compose_source(&blocks, &source))
            .map_err(|_| "workflow_compile_failed")?;
        let application = self.clone_for_task();
        let job_id = job.id.clone();
        tokio::spawn(async move {
            application.advance(job_id, source, Journal::new()).await;
        });
        Ok(job)
    }

    fn trigger_event(&self, event: &Value) -> Result<Vec<JobRecord>, &'static str> {
        self.workflows
            .list()
            .map_err(|_| "workflow_store_unavailable")?
            .into_iter()
            .try_fold(Vec::new(), |mut runs, workflow| {
                let matched = workflow.triggers.as_ref().is_some_and(|triggers| {
                    triggers.iter().any(|trigger| {
                        trigger
                            .webhook
                            .as_ref()
                            .is_some_and(|webhook| webhook_matches(webhook, event))
                    })
                });
                if matched {
                    runs.push(self.start_run(workflow.name, workflow.source, event.clone())?);
                }
                Ok(runs)
            })
    }

    fn tick(&self) {
        let jobs = match self.jobs.list() {
            Ok(jobs) => jobs,
            Err(_) => return,
        };
        for job in jobs {
            if !matches!(job.state, JobState::Waiting | JobState::Interrupted) {
                continue;
            }
            if job.state == JobState::Interrupted && self.jobs.resume_interrupted(&job.id).is_err()
            {
                eprintln!("[workflow {}] failed to resume interrupted job", job.id);
                continue;
            }
            let Some(result) = job.result.as_ref() else {
                continue;
            };
            let Some(source) = result["source"].as_str() else {
                continue;
            };
            let journal: Journal = match serde_json::from_value(result["journal"].clone()) {
                Ok(journal) => journal,
                Err(_) => continue,
            };
            let pending: Vec<PendingCall> =
                serde_json::from_value(result["pending"].clone()).unwrap_or_default();
            for call in pending.iter().filter(|call| call.kind == "agent.ask") {
                if result["dispatch"][&call.key]["dispatched"] == json!(true) {
                    let Some(native_session_id) =
                        result["dispatch"][&call.key]["native_session_id"].as_str()
                    else {
                        continue;
                    };
                    if let Some(host) = &self.host {
                        match host.reader.completion(native_session_id) {
                            Ok(Some(answer)) => {
                                let mut completed = journal.clone();
                                let value =
                                    serde_json::from_str(&answer).unwrap_or(Value::String(answer));
                                completed
                                    .insert(call.key.clone(), JournalValue::Ok { ok: true, value });
                                let application = self.clone_for_task();
                                let id = job.id.clone();
                                let source = source.to_owned();
                                tokio::spawn(async move {
                                    application.advance(id, source, completed).await;
                                });
                            }
                            Err(error) => {
                                let mut failed = journal.clone();
                                failed.insert(
                                    call.key.clone(),
                                    JournalValue::Err { ok: false, error },
                                );
                                let application = self.clone_for_task();
                                let id = job.id.clone();
                                let source = source.to_owned();
                                tokio::spawn(async move {
                                    application.advance(id, source, failed).await;
                                });
                            }
                            Ok(None) => {}
                        }
                    }
                } else if let Some(host) = &self.host {
                    if result["dispatch"][&call.key]["attempts"]
                        .as_u64()
                        .unwrap_or(0)
                        >= 5
                    {
                        let mut failed = journal.clone();
                        let error = result["dispatch"][&call.key]["last_error"]
                            .as_str()
                            .unwrap_or("agent dispatch failed")
                            .to_owned();
                        failed.insert(call.key.clone(), JournalValue::Err { ok: false, error });
                        let application = self.clone_for_task();
                        let id = job.id.clone();
                        let source = source.to_owned();
                        tokio::spawn(async move {
                            application.advance(id, source, failed).await;
                        });
                        continue;
                    }
                    let inflight_key = format!("{}:{}", job.id, call.key);
                    let mut inflight = self
                        .inflight
                        .lock()
                        .expect("workflow dispatch state is not poisoned");
                    if !inflight.contains_key(&inflight_key) {
                        if !self.record_dispatch_attempt(&job.id, &call.key) {
                            continue;
                        }
                        inflight.insert(inflight_key.clone(), job.id.clone());
                        let application = self.clone_for_task();
                        let source = source.to_owned();
                        let journal = journal.clone();
                        let pending = pending.clone();
                        let call = call.clone();
                        let host = Arc::clone(host);
                        let job_id = job.id.clone();
                        tokio::spawn(async move {
                            application
                                .dispatch_agent(job_id, source, journal, pending, call, host)
                                .await;
                            application
                                .inflight
                                .lock()
                                .expect("workflow dispatch state is not poisoned")
                                .remove(&inflight_key);
                        });
                    }
                }
            }
            let due_at = result["due_at"].as_u64();
            if due_at.is_some_and(|due| due <= unix_ms()) {
                let mut next = journal;
                for call in pending.iter().filter(|call| {
                    call.kind == "sleep"
                        || (call.kind == "wait" && call.args["kind"] == "timer")
                }) {
                    next.insert(
                        call.key.clone(),
                        JournalValue::Ok {
                            ok: true,
                            value: Value::Null,
                        },
                    );
                }
                let application = self.clone_for_task();
                let id = job.id.clone();
                let source = source.to_owned();
                tokio::spawn(async move {
                    application.advance(id, source, next).await;
                });
            }
        }
    }

    async fn advance(&self, id: String, source: String, mut journal: Journal) {
        let mut events = self
            .jobs
            .get(&id)
            .ok()
            .flatten()
            .and_then(|job| job.metadata)
            .and_then(|metadata| metadata.get("events").cloned())
            .and_then(|value| value.as_array().cloned())
            .unwrap_or_default();
        loop {
            match run_step(&source, &journal) {
                StepResult::Completed(value) => {
                    let _ = self.jobs.update(&id, |job| {
                        let dispatch = job
                            .result
                            .as_ref()
                            .and_then(|result| result.get("dispatch"))
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        job.state = JobState::Completed;
                        job.progress = 100;
                        job.error = None;
                        job.status_message = Some("workflow completed".into());
                        job.result = Some(value.clone());
                        job.metadata = Some(json!({
                            "source": source.clone(),
                            "journal": journal.clone(),
                            "dispatch": dispatch,
                            "events": events.clone(),
                        }));
                    });
                    return;
                }
                StepResult::Failed(error) => {
                    let _ = self.jobs.update(&id, |job| {
                        let dispatch = job
                            .result
                            .as_ref()
                            .and_then(|result| result.get("dispatch"))
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        job.state = JobState::Failed;
                        job.error = Some(error.clone());
                        job.metadata = Some(json!({
                            "source": source.clone(),
                            "journal": journal.clone(),
                            "dispatch": dispatch,
                            "events": events.clone(),
                        }));
                    });
                    return;
                }
                StepResult::Suspended(pending) => {
                    let mut due_at = None;
                    let mut changed = false;
                    for call in &pending {
                        match call.kind.as_str() {
                            "now" => {
                                journal.insert(
                                    call.key.clone(),
                                    JournalValue::Ok {
                                        ok: true,
                                        value: json!(unix_ms()),
                                    },
                                );
                                changed = true;
                            }
                            "log" | "phase" => {
                                events.push(json!({
                                    "key": call.key,
                                    "kind": call.kind,
                                    "value": call.args.get("value").cloned().unwrap_or(Value::Null),
                                }));
                                journal.insert(
                                    call.key.clone(),
                                    JournalValue::Ok {
                                        ok: true,
                                        value: Value::Null,
                                    },
                                );
                                changed = true;
                            }
                            "mcp" | "deliver" | "callback" => {
                                let outcome = self.execute_immediate(call).await;
                                let value = match outcome {
                                    Ok(value) => JournalValue::Ok { ok: true, value },
                                    Err(error) => JournalValue::Err { ok: false, error },
                                };
                                journal.insert(call.key.clone(), value);
                                changed = true;
                            }
                            "sleep" => {
                                let delay = call.args["value"].as_u64().unwrap_or(0);
                                due_at = Some(unix_ms().saturating_add(delay));
                            }
                            "wait" if call.args["kind"] == "timer" => {
                                let delay = call.args["delayMs"].as_u64().unwrap_or(0);
                                due_at = Some(unix_ms().saturating_add(delay));
                            }
                            _ => {}
                        }
                    }
                    if changed {
                        continue;
                    }
                    let dispatch = self
                        .jobs
                        .get(&id)
                        .ok()
                        .flatten()
                        .and_then(|job| job.result)
                        .and_then(|result| result.get("dispatch").cloned())
                        .unwrap_or_else(|| json!({}));
                    let waiting = serde_json::json!({"source": source, "journal": journal, "pending": pending, "due_at": due_at, "dispatch": dispatch});
                    let _ = self.jobs.update(&id, |job| {
                        let dispatch = job
                            .result
                            .as_ref()
                            .and_then(|result| result.get("dispatch"))
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        job.state = JobState::Waiting;
                        job.status_message = Some("workflow suspended".into());
                        job.result = Some(waiting.clone());
                        job.metadata = Some(json!({
                            "source": source.clone(),
                            "journal": journal.clone(),
                            "pending": pending.clone(),
                            "due_at": due_at,
                            "dispatch": dispatch,
                            "events": events.clone(),
                        }));
                    });
                    return;
                }
            }
        }
    }

    async fn execute_immediate(&self, call: &PendingCall) -> Result<Value, String> {
        let Some(host) = &self.host else {
            return Err("workflow host is unavailable".into());
        };
        match call.kind.as_str() {
            "mcp" => {
                let target = call.args["target"]
                    .as_str()
                    .ok_or_else(|| "mcp target is required".to_owned())?;
                let tool = call.args["tool"]
                    .as_str()
                    .ok_or_else(|| "mcp tool is required".to_owned())?;
                let args = call.args.get("args").cloned().unwrap_or(Value::Null);
                let relay = host
                    .mcp
                    .as_ref()
                    .ok_or_else(|| "gptadmin relay is unavailable".to_owned())?;
                relay
                    .call(target, tool, args)
                    .await
                    .map_err(str::to_owned)
            }
            "deliver" => {
                let session_ref = call.args["session_ref"]
                    .as_str()
                    .or_else(|| call.args["sessionRef"].as_str())
                    .ok_or_else(|| "deliver session_ref is required".to_owned())?;
                let message = call.args["message"]
                    .as_str()
                    .ok_or_else(|| "deliver message is required".to_owned())?;
                self.deliver_value(host, session_ref, message, &call.key)
                    .await
            }
            "callback" => {
                let session_ref = call.args["sessionId"]
                    .as_str()
                    .ok_or_else(|| "callback sessionId is required".to_owned())?;
                let message = call.args["text"]
                    .as_str()
                    .ok_or_else(|| "callback text is required".to_owned())?;
                let callback = host
                    .callback
                    .as_ref()
                    .ok_or_else(|| "cloud callback is unavailable".to_owned())?;
                callback.send(session_ref, message, &call.key)
            }
            _ => Err("unsupported immediate workflow call".into()),
        }
    }

    async fn deliver_value(
        &self,
        host: &WorkflowHost,
        session_ref: &str,
        message: &str,
        key: &str,
    ) -> Result<Value, String> {
        let request = catalog::Request::Deliver(catalog::Deliver::Session {
            settings: None,
            session_ref: session_ref.to_owned(),
            message: message.to_owned(),
            attachments: None,
            mode: catalog::DeliveryMode::Start,
            request_key: format!("workflow:{key}"),
            sender: None,
        });
        let result = host
            .deliver
            .call(&host.identity, request)
            .await
            .ok_or_else(|| "workflow delivery is unavailable".to_owned())?;
        if result.is_error == Some(true) {
            return Err(result
                .structured_content
                .map(|value| value.to_string())
                .unwrap_or_else(|| "workflow delivery failed".into()));
        }
        Ok(result.structured_content.unwrap_or(Value::Null))
    }

    async fn dispatch_agent(
        &self,
        id: String,
        source: String,
        journal: Journal,
        pending: Vec<PendingCall>,
        call: PendingCall,
        host: Arc<WorkflowHost>,
    ) {
        let args = &call.args;
        let dispatch = self
            .jobs
            .get(&id)
            .ok()
            .flatten()
            .and_then(|job| job.result)
            .unwrap_or_else(|| json!({}));
        let existing_session = dispatch["dispatch"][&call.key]["session_ref"]
            .as_str()
            .map(str::to_owned);
        let (session_ref, created_native_session_id) = match existing_session {
            Some(session_ref) => (session_ref, None),
            None => {
                let name = format!("wf_{}_{}", id, call.key.replace(':', "_"));
                let request = catalog::Request::Create(catalog::Create::Named {
                    instance_ref: host.instance_ref.clone(),
                    name,
                    cwd: host.cwd.clone(),
                    model: args["model"].as_str().map(str::to_owned),
                    reasoning_effort: None,
                    service_tier: None,
                });
                let Some(result) = host.create.call(&host.identity, request).await else {
                    self.record_dispatch_failure(
                        &id,
                        &source,
                        &journal,
                        &pending,
                        &call,
                        "create session unsupported",
                    );
                    return;
                };
                let Some(mut content) = result.structured_content else {
                    self.record_dispatch_failure(
                        &id,
                        &source,
                        &journal,
                        &pending,
                        &call,
                        "create session failed",
                    );
                    return;
                };
                if session_ref_from_create_content(&content).is_none()
                    && let Some(task_id) = content.get("_herder_create_task").and_then(Value::as_str)
                    && let Some(resolver) = &host.create_resolver
                {
                    let Some(resolved) = resolver.resolve_create(task_id).await else {
                        self.record_dispatch_failure(
                            &id,
                            &source,
                            &journal,
                            &pending,
                            &call,
                            "create session task unavailable",
                        );
                        return;
                    };
                    if resolved.is_error == Some(true) {
                        self.record_dispatch_failure(
                            &id,
                            &source,
                            &journal,
                            &pending,
                            &call,
                            "create session task failed",
                        );
                        return;
                    }
                    let Some(resolved_content) = resolved.structured_content else {
                        self.record_dispatch_failure(
                            &id,
                            &source,
                            &journal,
                            &pending,
                            &call,
                            "create session task returned no result",
                        );
                        return;
                    };
                    content = resolved_content;
                }
                match session_ref_from_create_content(&content) {
                    Some((session_ref, native_session_id)) => (session_ref, native_session_id),
                    None => {
                        self.record_dispatch_failure(
                            &id,
                            &source,
                            &journal,
                            &pending,
                            &call,
                            "create session returned no session_ref",
                        );
                        return;
                    }
                }
            }
        };
        let request_key = format!("{}:{}", id, call.key);
        let deliver = catalog::Request::Deliver(catalog::Deliver::Session {
            settings: None,
            session_ref: session_ref.clone(),
            message: call.args["prompt"].as_str().unwrap_or_default().to_owned(),
            attachments: None,
            mode: catalog::DeliveryMode::Start,
            request_key,
            sender: None,
        });
        let Some(result) = host.deliver.call(&host.identity, deliver).await else {
            self.record_dispatch_failure(
                &id,
                &source,
                &journal,
                &pending,
                &call,
                "deliver unsupported",
            );
            return;
        };
        if result.is_error == Some(true) {
            self.record_dispatch_failure(&id, &source, &journal, &pending, &call, "deliver failed");
            return;
        }
        let native_session_id = created_native_session_id.unwrap_or_else(|| {
            dispatch["dispatch"][&call.key]["native_session_id"]
                .as_str()
                .or_else(|| {
                    dispatch["dispatch"][&call.key]["address"]["native_session_id"].as_str()
                })
                .or_else(|| dispatch["dispatch"][&call.key]["address"]["nativeSessionId"].as_str())
                .unwrap_or(&session_ref)
                .to_owned()
        });
        let _ = self.jobs.update(&id, |job| {
            let mut result = job.result.clone().unwrap_or_else(|| json!({}));
            let attempts = result["dispatch"][&call.key]["attempts"]
                .as_u64()
                .unwrap_or(1);
            result["dispatch"][&call.key] = json!({
                "session_ref": session_ref,
                "native_session_id": native_session_id,
                "attempts": attempts,
                "dispatched": true,
            });
            job.result = Some(result);
            job.state = JobState::Waiting;
        });
    }

    fn record_dispatch_failure(
        &self,
        id: &str,
        source: &str,
        journal: &Journal,
        pending: &[PendingCall],
        call: &PendingCall,
        error: &str,
    ) {
        let _ = self.jobs.update(id, |job| {
            let mut result = job.result.clone().unwrap_or_else(|| json!({}));
            let attempts = result["dispatch"][&call.key]["attempts"]
                .as_u64()
                .unwrap_or(0);
            result["source"] = json!(source);
            result["journal"] = json!(journal);
            result["pending"] = json!(pending);
            result["dispatch"][&call.key]["attempts"] = json!(attempts);
            result["dispatch"][&call.key]["last_error"] = json!(error);
            job.result = Some(result);
            job.status_message = Some(error.to_owned());
            job.state = JobState::Waiting;
        });
        eprintln!("[workflow {id} {}] {error}", call.key);
    }

    fn record_dispatch_attempt(&self, id: &str, key: &str) -> bool {
        let mut accepted = false;
        if self
            .jobs
            .update(id, |job| {
                let mut result = job.result.clone().unwrap_or_else(|| json!({}));
                let attempts = result["dispatch"][key]["attempts"]
                    .as_u64()
                    .unwrap_or(0)
                    .saturating_add(1);
                if attempts <= 5 {
                    result["dispatch"][key]["attempts"] = json!(attempts);
                    result["dispatch"][key]["dispatched"] = json!(false);
                    job.result = Some(result);
                    accepted = true;
                }
            })
            .is_err()
        {
            eprintln!("[workflow {id} {key}] failed to persist dispatch attempt");
        }
        accepted
    }

    fn error(code: &str) -> CallToolResult {
        CallToolResult::structured_error(json!({"code": code, "effect": "none"}))
    }
}

fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn session_ref_from_create_content(content: &Value) -> Option<(String, Option<String>)> {
    let content = content.get("create").unwrap_or(content);
    let session_ref = content.get("session_ref")?.as_str()?.to_owned();
    let native_session_id = content["address"]["native_session_id"]
        .as_str()
        .or_else(|| content["address"]["nativeSessionId"].as_str())
        .map(str::to_owned);
    Some((session_ref, native_session_id))
}

fn webhook_matches(trigger: &Value, event: &Value) -> bool {
    if trigger
        .get("source")
        .is_some_and(|source| source != &event["source"])
    {
        return false;
    }
    if trigger
        .get("event")
        .is_some_and(|kind| kind != &event["event"])
    {
        return false;
    }
    trigger
        .get("match")
        .and_then(Value::as_object)
        .is_none_or(|fields| {
            fields
                .iter()
                .all(|(key, value)| event["payload"].get(key) == Some(value))
        })
}

impl ApplicationPort for WorkflowApplication {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            if !matches!(identity.caller(), Caller::Principal(_)) {
                return Some(Self::error("unauthorized"));
            }
            match request {
                catalog::Request::Workflow(catalog::Workflow::Save {
                    instance_ref: _,
                    name,
                    source,
                    triggers,
                }) => {
                    let blocks = match self.blocks.list() {
                        Ok(blocks) => blocks,
                        Err(_) => return Some(Self::error("workflow_store_unavailable")),
                    };
                    let composed = compose_source(&blocks, &source);
                    if let Err(_) = validate_source(&composed) {
                        return Some(Self::error("workflow_compile_failed"));
                    }
                    let triggers = triggers.or_else(|| workflow_triggers_from_source(&source));
                    match self.workflows.save(WorkflowDefinition {
                        name,
                        source,
                        triggers,
                    }) {
                        Ok(definition) => {
                            Some(CallToolResult::structured(json!({"workflow": definition})))
                        }
                        Err(_) => Some(Self::error("workflow_store_unavailable")),
                    }
                }
                catalog::Request::Workflow(catalog::Workflow::List { .. }) => self
                    .workflows
                    .list()
                    .ok()
                    .map(|workflows| CallToolResult::structured(json!({"workflows": workflows})))
                    .or(Some(Self::error("workflow_store_unavailable"))),
                catalog::Request::Workflow(catalog::Workflow::Get { name, .. }) => self
                    .workflows
                    .get(&name)
                    .ok()
                    .flatten()
                    .map(|workflow| CallToolResult::structured(json!({"workflow": workflow})))
                    .or(Some(Self::error("workflow_not_found"))),
                catalog::Request::Block(catalog::Block::Save {
                    name,
                    source,
                    signature,
                    ..
                }) => match self.blocks.save(BlockDefinition {
                    name,
                    source,
                    signature,
                }) {
                    Ok(block) => Some(CallToolResult::structured(json!({"block": block}))),
                    Err(_) => Some(Self::error("block_compile_failed")),
                },
                catalog::Request::Block(catalog::Block::List { .. }) => self
                    .blocks
                    .list()
                    .ok()
                    .map(|blocks| CallToolResult::structured(json!({"blocks": blocks})))
                    .or(Some(Self::error("block_store_unavailable"))),
                catalog::Request::Block(catalog::Block::Get { name, .. }) => self
                    .blocks
                    .get(&name)
                    .ok()
                    .flatten()
                    .map(|block| CallToolResult::structured(json!({"block": block})))
                    .or(Some(Self::error("block_not_found"))),
                catalog::Request::Workflow(catalog::Workflow::Run { instance_ref: _, name, args }) => {
                    let workflow = match self.workflows.get(&name) {
                        Ok(Some(workflow)) => workflow,
                        Ok(None) => return Some(Self::error("workflow_not_found")),
                        Err(_) => return Some(Self::error("workflow_store_unavailable")),
                    };
                    let job = match self.start_run(name, workflow.source, args) {
                        Ok(job) => job,
                        Err(code) => return Some(Self::error(code)),
                    };
                    Some(CallToolResult::structured(
                        json!({"run_id": job.id, "status": job.state}),
                    ))
                }
                catalog::Request::Workflow(catalog::Workflow::Status { instance_ref: _, run_id }) => self
                    .jobs
                    .get(&run_id)
                    .ok()
                    .flatten()
                    .map(|job| CallToolResult::structured(json!({"run": job})))
                    .or(Some(Self::error("workflow_run_not_found"))),
                catalog::Request::Workflow(catalog::Workflow::Cancel { run_id, .. }) => self
                    .jobs
                    .cancel(&run_id)
                    .ok()
                    .flatten()
                    .map(|job| CallToolResult::structured(json!({"run": job})))
                    .or(Some(Self::error("workflow_run_not_found"))),
                catalog::Request::Workflow(catalog::Workflow::Trigger { event, .. }) => {
                    match self.trigger_event(&event) {
                        Ok(runs) => Some(CallToolResult::structured(json!({"runs": runs}))),
                        Err(code) => Some(Self::error(code)),
                    }
                }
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
            return serde_json::to_string(&match result {
                JournalValue::Ok { value, .. } => json!({"done": true, "ok": true, "value": value}),
                JournalValue::Err { error, .. } => {
                    json!({"done": true, "ok": false, "error": error})
                }
            })
            .expect("workflow journal result serializes");
        }
        if !state.pending.iter().any(|call| call.key == key) {
            state.pending.push(PendingCall {
                key,
                kind,
                args: parsed_args,
            });
        }
        r#"{"done":false}"#.to_owned()
    });

    let result = context.with(|ctx| {
        ctx.globals()
            .set("__call", host_call)
            .map_err(|error| error.to_string())?;
        ctx.eval::<(), _>(format!(
            "{}\n{}\n{}",
            PRELUDE,
            source,
            r#"
globalThis.__result = undefined;
globalThis.__error = undefined;
(async () => {
  try { globalThis.__result = await main(); }
  catch (error) { globalThis.__error = String(error); }
})();
"#
        ))
        .map_err(|error| error.to_string())?;
        // `drain_jobs` executes every currently queued promise job. An
        // unresolved facade promise contributes no job, which is exactly the
        // suspended state required by replay.
        ctx.drain_jobs().map_err(|error| error.to_string())?;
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

    match result {
        Err(error) => StepResult::Failed(error),
        Ok((Some(error), _)) => StepResult::Failed(error),
        Ok((None, Some(value))) => StepResult::Completed(value),
        Ok((None, None)) => StepResult::Suspended(
            state
                .lock()
                .expect("workflow host state is not poisoned")
                .pending
                .clone(),
        ),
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
        assert_eq!(
            run_step(source, &journal),
            StepResult::Suspended(vec![PendingCall {
                key: "0:now".into(),
                kind: "now".into(),
                args: json!({})
            },])
        );
        add(&mut journal, "0:now", json!(1));
        assert_eq!(
            run_step(source, &journal),
            StepResult::Suspended(vec![PendingCall {
                key: "1:mcp".into(),
                kind: "mcp".into(),
                args: json!({"target":"target","tool":"one","args":{}})
            },])
        );
        add(&mut journal, "1:mcp", json!(2));
        assert_eq!(
            run_step(source, &journal),
            StepResult::Suspended(vec![PendingCall {
                key: "2:sleep".into(),
                kind: "sleep".into(),
                args: json!({"value":10})
            },])
        );
        add(&mut journal, "2:sleep", Value::Null);
        assert_eq!(
            run_step(source, &journal),
            StepResult::Suspended(vec![
                PendingCall {
                    key: "3:mcp".into(),
                    kind: "mcp".into(),
                    args: json!({"target":"target","tool":"two","args":{}})
                },
                PendingCall {
                    key: "4:mcp".into(),
                    kind: "mcp".into(),
                    args: json!({"target":"target","tool":"three","args":{}})
                },
            ])
        );
        add(&mut journal, "3:mcp", json!(4));
        add(&mut journal, "4:mcp", json!(5));
        assert_eq!(
            run_step(source, &journal),
            StepResult::Completed(json!([1, 2, null, 4, 5]))
        );
    }

    #[test]
    fn extracts_exported_webhook_trigger_metadata() {
        let source = r#"
            export const on = {
                webhook: {
                    source: "github",
                    event: "check_suite",
                    match: { conclusion: "failure" }
                }
            };
            export default async function main() { return await now(); }
        "#;
        assert_eq!(
            workflow_triggers_from_source(source),
            Some(vec![catalog::WorkflowTrigger {
                webhook: Some(json!({
                    "source": "github",
                    "event": "check_suite",
                    "match": {"conclusion": "failure"}
                })),
                cron: None,
            }])
        );
    }

    #[test]
    fn wait_timer_is_a_durable_pending_call() {
        let source = "async function main() { await wait({ kind: 'timer', delayMs: 10 }); return 1; }";
        assert_eq!(
            run_step(source, &Journal::new()),
            StepResult::Suspended(vec![PendingCall {
                key: "0:wait".into(),
                kind: "wait".into(),
                args: json!({"kind":"timer","delayMs":10})
            }])
        );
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
    fn opening_owner_exposes_builtin_block_without_persisting_or_compiling_it() {
        let directory = tempfile::tempdir().unwrap();
        let db = directory.path().join("owner.db");
        let app = WorkflowApplication::open(&db).unwrap();
        assert_eq!(app.blocks.get("github.waitCI").unwrap(), Some(github_wait_ci()));
        assert!(!db.with_extension("blocks.json").exists());
    }

    #[test]
    fn block_repository_lists_typed_blocks_and_composes_github_wait_ci() {
        let directory = tempfile::tempdir().unwrap();
        let repository = BlockRepository::open(directory.path().join("blocks.json")).unwrap();
        let github = github_wait_ci();
        repository.save(github.clone()).unwrap();
        assert_eq!(
            repository.get("github.waitCI").unwrap(),
            Some(github.clone())
        );
        assert!(repository.list().unwrap()[0].signature.contains("Promise"));
        let source = compose_source(
            &[github],
            "globalThis.main = async function main() { return github.waitCI('o', 'r', 1); }",
        );
        assert!(source.contains("declare var github"), "{source}");
        validate_source(&source).unwrap();
    }

    #[tokio::test]
    async fn workflow_run_executes_saved_block_source() {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        application
            .blocks
            .save(BlockDefinition {
                name: "test.value".into(),
                signature: "test.value: number".into(),
                source: "globalThis.test = { value: 7 };".into(),
            })
            .unwrap();

        let job = application
            .start_run(
                "uses-block".into(),
                "async function main() { return test.value; }".into(),
                Value::Null,
            )
            .unwrap();
        for _ in 0..20 {
            if let Some(record) = application.jobs.get(&job.id).unwrap() {
                if record.state == JobState::Completed {
                    assert_eq!(record.result, Some(json!(7)));
                    assert_eq!(record.metadata.as_ref().unwrap()["journal"], json!({}));
                    return;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("workflow did not complete using the saved block");
    }

    #[tokio::test]
    async fn workflow_run_persists_waiting_sleep_state() {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let job = application
            .jobs
            .start("workflow", "sleep-test", None)
            .unwrap();
        application
            .advance(
                job.id.clone(),
                "async function main() { await sleep(60000); return 'done'; }".into(),
                Journal::new(),
            )
            .await;
        let saved = application.jobs.get(&job.id).unwrap().unwrap();
        assert_eq!(saved.state, JobState::Waiting);
        assert_eq!(
            saved.result.as_ref().unwrap()["pending"][0]["kind"],
            "sleep"
        );
        assert!(saved.result.as_ref().unwrap()["due_at"].as_u64().is_some());
        assert_eq!(
            saved.metadata.as_ref().unwrap()["pending"][0]["kind"],
            "sleep"
        );
    }

    #[tokio::test]
    async fn workflow_tick_does_not_replay_an_agent_before_its_result_exists() {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let job = application
            .jobs
            .start("workflow", "agent-wait-test", None)
            .unwrap();
        application
            .advance(
                job.id.clone(),
                "async function main() { return await agent('codex', 'model').ask('hello'); }"
                    .into(),
                Journal::new(),
            )
            .await;
        let before = application.jobs.get(&job.id).unwrap().unwrap();
        assert_eq!(before.state, JobState::Waiting);
        assert_eq!(
            before.result.as_ref().unwrap()["pending"][0]["kind"],
            "agent.ask"
        );
        application.tick();
        let after = application.jobs.get(&job.id).unwrap().unwrap();
        assert_eq!(after.updated_at_ms, before.updated_at_ms);
        assert_eq!(after.result, before.result);
    }

    #[tokio::test]
    async fn waiting_sleep_resumes_after_reopening_the_workflow_registry() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("owner.db");
        let first = WorkflowApplication::open(&database).unwrap();
        let job = first
            .jobs
            .start("workflow", "restart-sleep-test", None)
            .unwrap();
        first
            .advance(
                job.id.clone(),
                "async function main() { await sleep(0); return 'done'; }".into(),
                Journal::new(),
            )
            .await;
        assert_eq!(
            first.jobs.get(&job.id).unwrap().unwrap().state,
            JobState::Waiting
        );
        drop(first);

        let second = WorkflowApplication::open(&database).unwrap();
        second.tick();
        for _ in 0..20 {
            if second.jobs.get(&job.id).unwrap().unwrap().state == JobState::Completed {
                assert_eq!(
                    second.jobs.get(&job.id).unwrap().unwrap().result,
                    Some(json!("done"))
                );
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!(
            "reopened workflow did not resume its due sleep: {:?}",
            second.jobs.get(&job.id).unwrap()
        );
    }

    #[test]
    fn dispatch_attempts_are_persisted_before_send_and_stop_after_five() {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let job = application
            .jobs
            .start("workflow", "dispatch-attempt-test", None)
            .unwrap();
        application
            .jobs
            .update(&job.id, |job| {
                job.result = Some(json!({"dispatch": {"0:agent.ask": {}}}));
            })
            .unwrap();
        for _ in 0..5 {
            assert!(application.record_dispatch_attempt(&job.id, "0:agent.ask"));
        }
        assert!(!application.record_dispatch_attempt(&job.id, "0:agent.ask"));
        let saved = application.jobs.get(&job.id).unwrap().unwrap();
        assert_eq!(
            saved.result.unwrap()["dispatch"]["0:agent.ask"]["attempts"],
            5
        );
    }

    #[test]
    fn webhook_trigger_matches_source_event_and_payload_fields() {
        let trigger =
            json!({"source":"github","event":"check_suite","match":{"conclusion":"failure"}});
        let event =
            json!({"source":"github","event":"check_suite","payload":{"conclusion":"failure"}});
        assert!(webhook_matches(&trigger, &event));
        assert!(!webhook_matches(
            &trigger,
            &json!({"source":"github","event":"check_suite","payload":{"conclusion":"success"}})
        ));
    }

    #[test]
    fn github_signature_uses_hmac_sha256_and_rejects_modified_requests() {
        let secret = [0x0b; 20];
        let body = b"Hi There";
        let signature = "sha256=b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7";
        assert!(verify_github_signature(&secret, body, signature));
        assert!(!verify_github_signature(&secret, b"Hi there", signature));
        assert!(!verify_github_signature(&secret, body, "sha1=invalid"));
    }

    #[test]
    fn create_result_accepts_direct_and_reconciled_task_shapes() {
        assert_eq!(
            session_ref_from_create_content(&json!({
                "session_ref": "direct",
                "address": {"native_session_id": "native-direct"}
            })),
            Some(("direct".into(), Some("native-direct".into())))
        );
        assert_eq!(
            session_ref_from_create_content(&json!({
                "create": {
                    "session_ref": "reconciled",
                    "address": {"nativeSessionId": "native-reconciled"}
                }
            })),
            Some(("reconciled".into(), Some("native-reconciled".into())))
        );
        assert_eq!(
            session_ref_from_create_content(&json!({"_herder_create_task": "task"})),
            None
        );
    }
}
