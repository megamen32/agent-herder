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
use futures_util::stream::{self, StreamExt};
use rmcp::model::CallToolResult;
use rquickjs::{Context, Runtime, Value as JsValue, function::Func};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

mod deepseek;
use tokio::io::{AsyncRead, AsyncReadExt};
#[cfg(target_os = "linux")]
mod coderabbit;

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
    if !value.len().is_multiple_of(2) {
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

pub type ResourceFuture<'a, T> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<T, String>> + Send + 'a>>;

pub struct ResourceSubscription<'a> {
    pub id: String,
    pub accepted_uris: Vec<String>,
    pub notifications: tokio::sync::mpsc::UnboundedReceiver<()>,
    pub read: Box<dyn Fn() -> ResourceFuture<'a, Option<Value>> + Send + 'a>,
}

pub trait WorkflowResourceTransport: Send + Sync {
    fn subscribe<'a>(
        &'a self,
        target: &'a str,
        uri: &'a str,
    ) -> ResourceFuture<'a, ResourceSubscription<'a>>;
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowDefinition {
    pub name: String,
    pub source: String,
    pub triggers: Option<Vec<crate::mcp::catalog::WorkflowTrigger>>,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub updated_at_ms: u64,
    /// True only for the definitions compiled into the binary.
    #[serde(default)]
    pub builtin: bool,
}

/// Built-in definitions own this prefix; saved definitions never use it.
const BUILTIN_PREFIX: &str = "example.";

const API_NOTES: &str = r#"// Workflow sandbox API: generated from the engine facade. `workflow_get` with name example.api returns this text.
// Workflow tools are served by any owner running a workflow engine. Pass instance_ref to select it.
//
// A workflow is TypeScript and its default export is the entry point:
//   export default async function main(args) { /* ... */ return result; }
// - args is the `args` object of `workflow_run`, or the webhook event of a triggered run.
// - The return value is the run result, read with `workflow_status`: run.result. A main without
//   return completes with null; a thrown error fails the run and lands in run.error.
// - Every call below is journaled by its position in the call order. After a restart the run replays
//   the journal and only missing calls execute, so keep the call order stable and branch on journaled
//   values rather than on anything external.
// - For concurrent fan-out use Promise.all over task factories; there is no parallel() helper:
//     const tasks = [() => ask("inspect A"), () => ask("inspect B")];
//     const results = await Promise.all(tasks.map(task => task()));
//   Keep the factory order stable because replay identifies calls by their order.
// - log() and phase() entries are read from run.metadata.events.
// - The same name and args return the existing run instead of starting another.
// Limits: one mcp() call is 30 s and 64 KiB of output; an agent answer is dispatched at most five
//   times. CPU execution has no default limit; optionally set limits.cpuMs on workflow_run
//   or export const limits = { cpuMs: ... } from the workflow.
// Cancelling a run interrupts its synchronous script and requests a stop for each open child session.
//   The cancellation events record the outcome of each stop request.
// Reading outside the sandbox:
// - git({ op: "branches", path, main }) lists the branches of a repository on this host. It only
//   reads, the host assembles every git argument, and one call is limited to 20 s.
// - git({ op: "diff", path, base, head, files, max_bytes }) returns bounded diff hunks and file statistics.
// - review({ path, base, head, focus, acceptance, mode }) performs a structured bounded or full review through gpt-6.2-sol.
// - ask(prompt, { effort, schema }) uses model-family effort defaults and validates structured answers.
//   Codex receives outputSchema; other harnesses receive the schema in the prompt. Invalid answers get
//   at most two same-session corrections before the route falls back.
// - herder(tool, args) reads herder's own data in the host process under the caller's rights, for
//   example herder("session_list", {}). Only operations that read are accepted; 20 s.
// Resource waits require an explicitly attached transport; resource triggers are not implemented.
// Built-in examples, source included in `workflow_get`: example.lead-branch-debt and
//   example.lead-sessions-stalled.
// Definitions named `example.*` are built into the binary and listed with builtin: true."#;

fn builtin_workflows() -> Vec<WorkflowDefinition> {
    vec![
        WorkflowDefinition {
            name: format!("{BUILTIN_PREFIX}api"),
            source: format!(
                "{API_NOTES}\n{FACADE_DTS}\nexport default async function main() {{\n  return \"Workflow sandbox API: read the declarations and notes in this source.\";\n}}"
            ),
            triggers: None,
            revision: 1,
            updated_at_ms: 0,
            builtin: true,
        },
        WorkflowDefinition {
            name: format!("{BUILTIN_PREFIX}lead-branch-debt"),
            source: include_str!("../workflows/lead-branch-debt.ts").into(),
            triggers: None,
            revision: 1,
            updated_at_ms: 0,
            builtin: true,
        },
        WorkflowDefinition {
            name: format!("{BUILTIN_PREFIX}lead-sessions-stalled"),
            source: include_str!("../workflows/lead-sessions-stalled.ts").into(),
            triggers: None,
            revision: 1,
            updated_at_ms: 0,
            builtin: true,
        },
        WorkflowDefinition {
            name: format!("{BUILTIN_PREFIX}bezbrowser-inbox"),
            source: include_str!("../workflows/bezbrowser-inbox.ts").into(),
            triggers: None,
            revision: 1,
            updated_at_ms: 0,
            builtin: true,
        },
    ]
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowRevision {
    pub name: String,
    pub source: String,
    pub triggers: Option<Vec<crate::mcp::catalog::WorkflowTrigger>>,
    pub revision: u64,
    pub created_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowAutomation {
    pub automation_ref: String,
    pub workflow: String,
    pub trigger: crate::mcp::catalog::WorkflowTrigger,
    pub enabled: bool,
    pub revision: u64,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    #[serde(default)]
    pub next_fire_at_ms: Option<u64>,
    #[serde(default)]
    pub last_fired_at_ms: Option<u64>,
    #[serde(default)]
    pub last_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<String>,
}

struct CronOccurrence {
    automation_ref: String,
    automation_revision: u64,
    definition_revision: u64,
    scheduled_at_ms: u64,
}

impl CronOccurrence {
    fn request_key(&self, workflow: &str) -> String {
        format!("{workflow}:cron:{}", digest(self.event().to_string().as_bytes()))
    }

    fn legacy_request_key(&self, workflow: &str) -> String {
        format!("{workflow}:{}", digest(self.event().to_string().as_bytes()))
    }

    fn event(&self) -> Value {
        json!({
            "source": "cron",
            "event": "schedule",
            "automation_ref": self.automation_ref,
            "payload": {"scheduled_at_ms": self.scheduled_at_ms},
        })
    }

    fn matches_run(&self, run: &JobRecord) -> bool {
        self.matches_admission(run, |revision| revision == self.definition_revision)
    }

    fn matches_admission(&self, run: &JobRecord, matches_revision: impl FnOnce(u64) -> bool) -> bool {
        run.metadata.as_ref().is_some_and(|metadata| {
            metadata["cron_automation_revision"].as_u64() == Some(self.automation_revision)
                && metadata["args"] == self.event()
                && metadata["definition_revision"].as_u64().is_some_and(matches_revision)
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowStateView {
    pub workflow: String,
    pub key: String,
    pub value: Option<Value>,
    pub metadata: Option<Value>,
    pub secret: bool,
    pub redacted: bool,
    pub secret_ref: Option<String>,
    pub revision: u64,
    pub last_writer_run: Option<String>,
    pub last_writer_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct WorkflowStateEntry {
    workflow: String,
    key: String,
    value: Value,
    metadata: Option<Value>,
    secret: bool,
    secret_ref: Option<String>,
    revision: u64,
    last_writer_run: Option<String>,
    last_writer_at_ms: u64,
    last_writer_key: String,
}

impl WorkflowStateEntry {
    fn view(&self) -> WorkflowStateView {
        WorkflowStateView {
            workflow: self.workflow.clone(),
            key: self.key.clone(),
            value: (!self.secret).then(|| self.value.clone()),
            metadata: self.metadata.clone(),
            secret: self.secret,
            redacted: self.secret,
            secret_ref: self.secret_ref.clone(),
            revision: self.revision,
            last_writer_run: self.last_writer_run.clone(),
            last_writer_at_ms: self.last_writer_at_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockDefinition {
    pub name: String,
    pub source: String,
    pub signature: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkflowFile {
    workflows: Vec<WorkflowDefinition>,
    #[serde(default)]
    explicit_triggers: std::collections::BTreeSet<String>,
    #[serde(default)]
    revisions: Vec<WorkflowRevision>,
    #[serde(default)]
    automations: Vec<WorkflowAutomation>,
    #[serde(default)]
    state: Vec<WorkflowStateEntry>,
    #[serde(default)]
    state_revisions: BTreeMap<String, u64>,
    #[serde(default)]
    state_deletions: std::collections::BTreeSet<String>,
    #[serde(default)]
    state_receipts: BTreeMap<String, WorkflowStateView>,
    #[serde(default)]
    state_receipt_fingerprints: BTreeMap<String, String>,
    #[serde(default)]
    deleted_workflow_revisions: BTreeMap<String, u64>,
    #[serde(default)]
    automation_revisions: BTreeMap<String, u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkflowEnvelope<T> {
    // Older Rust writers require a vector here, even if they default missing fields.
    workflows: (),
    herder_workflows_v2: T,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredWorkflows {
    Current(WorkflowEnvelope<WorkflowFile>),
    Legacy(WorkflowFile),
    LegacyTypeScript(Vec<LegacyTypeScriptWorkflow>),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LegacyTypeScriptWorkflow {
    name: String,
    source: String,
    updated_at: String,
}

fn check_state_lifetime(file: &WorkflowFile, workflow: &str, revision: Option<u64>) -> io::Result<()> {
    if let Some(revision) = revision
        && file.deleted_workflow_revisions.get(workflow).is_some_and(|deleted| revision <= *deleted)
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "workflow lifetime changed"));
    }
    Ok(())
}

/// Durable workflow source storage. The file is replaced atomically so a
/// restart observes either the previous definition or the complete new one.
#[derive(Debug, Clone)]
pub struct WorkflowRepository {
    path: PathBuf,
    lock: Arc<Mutex<()>>,
}

#[derive(Debug, Clone)]
pub struct BlockRepository {
    path: PathBuf,
}

impl WorkflowRepository {
    fn lock_file(&self) -> io::Result<fs::File> {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let guard = options.open(self.path.with_extension("workflows.lock"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            guard.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        guard.lock()?;
        Ok(guard)
    }

    pub fn open(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
        let repository = Self {
            path,
            lock: Arc::new(Mutex::new(())),
        };
        repository.migrate()?;
        Ok(repository)
    }

    /// Names under the built-in prefix belong to the binary, never to saved state.
    pub fn is_builtin_name(name: &str) -> bool {
        name.starts_with(BUILTIN_PREFIX)
    }

    pub fn save(&self, definition: WorkflowDefinition) -> io::Result<WorkflowDefinition> {
        self.save_source(&definition.name, &definition.source, None)
    }

    pub fn save_source(
        &self,
        name: &str,
        source: &str,
        expected_revision: Option<u64>,
    ) -> io::Result<WorkflowDefinition> {
        self.save_source_with_triggers(name, source, expected_revision, None)
    }

    fn save_source_with_triggers(
        &self,
        name: &str,
        source: &str,
        expected_revision: Option<u64>,
        triggers: Option<Vec<crate::mcp::catalog::WorkflowTrigger>>,
    ) -> io::Result<WorkflowDefinition> {
        let explicit = triggers.is_some();
        let mut definition = WorkflowDefinition {
            name: name.to_owned(),
            source: source.to_owned(),
            triggers: triggers.or_else(|| workflow_triggers_from_source(source)),
            revision: 0,
            updated_at_ms: 0,
            builtin: false,
        };
        validate_definition(&definition)?;
        if Self::is_builtin_name(name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "workflow name is reserved for built-in definitions",
            ));
        }
        let _guard = self.lock.lock().map_err(lock_error)?;
        let _file_guard = self.lock_file()?;
        let mut file = self.read()?;
        let current = file.workflows.iter().find(|item| item.name == name);
        let marked_explicit = file.explicit_triggers.contains(name);
        // Older stores only distinguish explicit triggers when they differ from the source.
        let retain_explicit = marked_explicit || current.is_some_and(|item| {
            item.triggers != workflow_triggers_from_source(&item.source)
        });
        if !explicit && retain_explicit {
            definition.triggers = current.and_then(|item| item.triggers.clone());
        }
        let current_revision = current.map_or(0, |item| item.revision.max(1));
        if let Some(current) = current && current.source == source && current.triggers == definition.triggers
            && (!explicit || marked_explicit)
        {
            let unchanged = expected_revision.is_none()
                || expected_revision == Some(current_revision)
                || expected_revision
                    .is_some_and(|expected| expected.saturating_add(1) == current_revision);
            if unchanged {
                return Ok(current.clone());
            }
        }
        if expected_revision.is_some_and(|expected| expected != current_revision) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "workflow revision conflict",
            ));
        }
        if explicit || retain_explicit {
            file.explicit_triggers.insert(name.to_owned());
        }
        let now = unix_ms();
        let last_revision = file.revisions.iter().filter(|item| item.name == name).map(|item| item.revision).max().unwrap_or(0);
        let definition = WorkflowDefinition {
            revision: current_revision.max(last_revision) + 1,
            updated_at_ms: now,
            ..definition
        };
        if let Some(existing) = file.workflows.iter_mut().find(|item| item.name == name) {
            *existing = definition.clone();
        } else {
            file.workflows.push(definition.clone());
        }
        file.revisions.push(WorkflowRevision {
            name: name.to_owned(),
            source: source.to_owned(),
            triggers: definition.triggers.clone(),
            revision: definition.revision,
            created_at_ms: now,
        });
        sync_automations(&mut file, &definition, now, false)?;
        file.workflows
            .sort_by(|left, right| left.name.cmp(&right.name));
        self.write(&file)?;
        Ok(definition)
    }

    pub fn delete(&self, name: &str, revision: u64) -> io::Result<WorkflowDefinition> {
        if Self::is_builtin_name(name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "built-in workflow cannot be deleted",
            ));
        }
        let _guard = self.lock.lock().map_err(lock_error)?;
        let _file_guard = self.lock_file()?;
        let mut file = self.read()?;
        let index = file
            .workflows
            .iter()
            .position(|item| item.name == name)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "workflow not found"))?;
        if file.workflows[index].revision != revision {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "workflow revision conflict",
            ));
        }
        let removed = file.workflows.remove(index);
        file.explicit_triggers.remove(name);
        file.deleted_workflow_revisions.insert(name.to_owned(), removed.revision);
        for automation in file.automations.iter().filter(|item| item.workflow == name) {
            file.automation_revisions.insert(automation.automation_ref.clone(), automation.revision);
        }
        file.automations.retain(|item| item.workflow != name);
        file.state.retain(|item| item.workflow != name);
        self.write(&file)?;
        Ok(removed)
    }

    pub fn revisions(&self, name: &str) -> io::Result<Vec<WorkflowRevision>> {
        let mut revisions: Vec<_> = self
            .read()?
            .revisions
            .into_iter()
            .filter(|item| item.name == name)
            .collect();
        revisions.sort_by_key(|item| item.revision);
        Ok(revisions)
    }

    pub fn list_automations(&self, workflow: Option<&str>) -> io::Result<Vec<WorkflowAutomation>> {
        let mut automations: Vec<_> = self
            .read()?
            .automations
            .into_iter()
            .filter(|item| workflow.is_none_or(|name| item.workflow == name))
            .collect();
        automations.sort_by(|left, right| left.automation_ref.cmp(&right.automation_ref));
        Ok(automations)
    }

    pub fn set_automation(
        &self,
        automation_ref: &str,
        revision: u64,
        enabled: bool,
    ) -> io::Result<WorkflowAutomation> {
        let _guard = self.lock.lock().map_err(lock_error)?;
        let _file_guard = self.lock_file()?;
        let mut file = self.read()?;
        let automation = file
            .automations
            .iter_mut()
            .find(|item| item.automation_ref == automation_ref)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "workflow automation not found")
            })?;
        if automation.revision != revision {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "workflow automation revision conflict",
            ));
        }
        if automation.enabled != enabled
            || (enabled && automation.trigger.cron.is_some() && automation.next_fire_at_ms.is_none())
        {
            automation.enabled = enabled;
            automation.revision += 1;
            automation.updated_at_ms = unix_ms();
            automation.next_fire_at_ms = if enabled {
                match next_workflow_cron(&automation.trigger, automation.updated_at_ms) {
                    Err(error) if automation.trigger.webhook.is_some() && error.kind() == io::ErrorKind::InvalidInput => None,
                    result => result?,
                }
            } else {
                None
            };
        }
        let result = automation.clone();
        self.write(&file)?;
        Ok(result)
    }

    pub fn list_state(&self, workflow: &str) -> io::Result<Vec<WorkflowStateView>> {
        self.list_state_for_revision(workflow, None)
    }

    fn list_state_for_revision(&self, workflow: &str, revision: Option<u64>) -> io::Result<Vec<WorkflowStateView>> {
        let mut state: Vec<_> = self
            .read_state_snapshot(workflow, revision)?
            .state
            .iter()
            .filter(|item| item.workflow == workflow)
            .map(WorkflowStateEntry::view)
            .collect();
        state.sort_by(|left, right| left.key.cmp(&right.key));
        Ok(state)
    }

    pub fn set_state(
        &self,
        workflow: &str,
        key: &str,
        value: Value,
        secret: bool,
        metadata: Option<Value>,
        expected_revision: Option<u64>,
        last_writer_run: Option<&str>,
        writer_key: &str,
    ) -> io::Result<WorkflowStateView> {
        self.set_state_for_revision(workflow, key, value, secret, metadata, expected_revision, last_writer_run, writer_key, None, true)
    }

    fn set_state_for_revision(
        &self, workflow: &str, key: &str, value: Value, secret: bool,
        metadata: Option<Value>, expected_revision: Option<u64>, last_writer_run: Option<&str>,
        writer_key: &str, definition_revision: Option<u64>, record_receipt: bool,
    ) -> io::Result<WorkflowStateView> {
        let _guard = self.lock.lock().map_err(lock_error)?;
        let _file_guard = self.lock_file()?;
        let mut file = self.read()?;
        let (state, changed) = Self::apply_state_write(&mut file, workflow, key, value, secret, metadata,
            expected_revision, last_writer_run, writer_key, definition_revision, record_receipt)?;
        if changed { self.write(&file)?; }
        Ok(state)
    }

    fn apply_state_write(
        file: &mut WorkflowFile, workflow: &str, key: &str, value: Value, secret: bool,
        metadata: Option<Value>, expected_revision: Option<u64>, last_writer_run: Option<&str>,
        writer_key: &str, definition_revision: Option<u64>, record_receipt: bool,
    ) -> io::Result<(WorkflowStateView, bool)> {
        validate_state_key(workflow, key)?;
        if let Some(origin) = metadata.as_ref().and_then(|metadata| metadata.get("httpOrigin")) {
            let valid = origin.as_str().and_then(|text| reqwest::Url::parse(text).ok().map(|url| (text, url)))
                .is_some_and(|(text, url)| url.scheme() == "https" && url.origin().ascii_serialization() == text);
            if !valid || !secret || value.as_str().is_none_or(|value| value.is_empty()) {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "HTTP grants require a nonempty secret and a canonical HTTPS origin"));
            }
        }
        check_state_lifetime(file, workflow, definition_revision)?;
        let receipt = match file.deleted_workflow_revisions.get(workflow) {
            Some(deleted) => serde_json::to_string(&(workflow, key, writer_key, deleted)),
            None => serde_json::to_string(&(workflow, key, writer_key)),
        }.map_err(invalid_data)?;
        let fingerprint = if record_receipt {
            let payload = serde_json::to_vec(&(&value, secret, &metadata, expected_revision)).map_err(invalid_data)?;
            Some(digest(&payload))
        } else {
            None
        };
        if record_receipt && let Some(result) = file.state_receipts.get(&receipt) {
            if file.state_receipt_fingerprints.get(&receipt) != fingerprint.as_ref() {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "workflow state request key payload conflicts with the saved receipt"));
            }
            return Ok((result.clone(), false));
        }
        if key.starts_with("__http_cookie/") {
            let revision = metadata.as_ref().and_then(|value| value["definitionRevision"].as_u64());
            if !Self::is_builtin_name(workflow)
                && !file.workflows.iter().any(|item| item.name == workflow && Some(item.revision) == revision)
            {
                return Err(io::Error::new(io::ErrorKind::NotFound, "workflow definition changed before cookie capture"));
            }
            let entries = file.state.iter().filter(|item| item.workflow == workflow && item.key.starts_with("__http_cookie/"));
            if entries.clone().count() >= 64 && !entries.into_iter().any(|item| item.key == key) {
                return Err(io::Error::other("workflow cookie capacity reached"));
            }
        }
        if let Some(existing) = file.state.iter().find(|item| {
            item.workflow == workflow && item.key == key && item.last_writer_key == writer_key
        }) {
            return Ok((existing.view(), false));
        }
        let state_identity = serde_json::to_string(&(workflow, key)).map_err(invalid_data)?;
        let last_revision = file.state_revisions.get(&state_identity).copied().unwrap_or(0);
        let current = file
            .state
            .iter_mut()
            .find(|item| item.workflow == workflow && item.key == key);
        let current_revision = current.as_ref().map_or(0, |item| item.revision);
        if expected_revision.is_some_and(|expected| expected != current_revision) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "workflow state revision conflict",
            ));
        }
        let now = unix_ms();
        let secret_ref = secret.then(|| {
            format!(
                "workflow-state:{}",
                digest(format!("{workflow}\0{key}").as_bytes())
            )
        });
        let next = WorkflowStateEntry {
            workflow: workflow.to_owned(),
            key: key.to_owned(),
            value,
            metadata,
            secret,
            secret_ref,
            revision: current_revision.max(last_revision) + 1,
            last_writer_run: last_writer_run.map(str::to_owned),
            last_writer_at_ms: now,
            last_writer_key: writer_key.to_owned(),
        };
        if let Some(current) = current {
            *current = next.clone();
        } else {
            file.state.push(next.clone());
        }
        file.state_revisions.insert(state_identity, next.revision);
        if let Some(fingerprint) = fingerprint {
            file.state_receipt_fingerprints.insert(receipt.clone(), fingerprint);
            file.state_receipts.insert(receipt, next.view());
        }
        Ok((next.view(), true))
    }

    fn capture_cookies(
        &self, workflow: &str, run_id: &str, call_key: &str, origin: &str, revision: Option<u64>,
        cookies: Vec<(usize, (String, String))>,
    ) -> io::Result<Vec<(String, Option<String>)>> {
        if cookies.is_empty() {
            return Ok(Vec::new());
        }
        let _guard = self.lock.lock().map_err(lock_error)?;
        let _file_guard = self.lock_file()?;
        let mut file = self.read()?;
        let mut captured = Vec::with_capacity(cookies.len());
        let mut changed = false;
        for (index, (name, value)) in cookies {
            let (state, written) = Self::apply_state_write(&mut file, workflow,
                &format!("__http_cookie/{run_id}/{call_key}/{index}"), json!(value), true,
                Some(json!({"kind":"http_cookie","httpOrigin":origin,"definitionRevision":revision})),
                None, Some(run_id), &format!("{run_id}:{call_key}:cookie:{index}"), revision, true)?;
            captured.push((name, state.secret_ref));
            changed |= written;
        }
        if changed { self.write(&file)?; }
        Ok(captured)
    }

    pub fn delete_state(
        &self,
        workflow: &str,
        key: &str,
        revision: u64,
    ) -> io::Result<WorkflowStateView> {
        self.delete_state_with_receipt(workflow, key, revision, None)?.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "workflow state not found"))
    }

    fn delete_state_with_receipt(&self, workflow: &str, key: &str, revision: u64, receipt: Option<&str>) -> io::Result<Option<WorkflowStateView>> {
        self.delete_state_for_revision(workflow, key, revision, receipt, None)
    }

    fn delete_state_for_revision(&self, workflow: &str, key: &str, revision: u64, receipt: Option<&str>, definition_revision: Option<u64>) -> io::Result<Option<WorkflowStateView>> {
        let _guard = self.lock.lock().map_err(lock_error)?;
        let _file_guard = self.lock_file()?;
        let mut file = self.read()?;
        check_state_lifetime(&file, workflow, definition_revision)?;
        if receipt.is_some_and(|receipt| file.state_deletions.contains(receipt)) {
            return Ok(None);
        }
        let index = file
            .state
            .iter()
            .position(|item| item.workflow == workflow && item.key == key)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "workflow state not found"))?;
        if file.state[index].revision != revision {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "workflow state revision conflict",
            ));
        }
        let removed = file.state.remove(index).view();
        let identity = serde_json::to_string(&(workflow, key)).map_err(invalid_data)?;
        file.state_revisions.insert(identity, removed.revision);
        if let Some(receipt) = receipt { file.state_deletions.insert(receipt.to_owned()); }
        self.write(&file)?;
        Ok(Some(removed))
    }

    fn read_state_snapshot(&self, workflow: &str, revision: Option<u64>) -> io::Result<WorkflowFile> {
        // Atomic replacement gives the fence and state entries the same snapshot.
        let file = self.read()?;
        if revision == Some(0) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "workflow run has no definition revision"));
        }
        check_state_lifetime(&file, workflow, revision)?;
        Ok(file)
    }

    fn state_value(&self, workflow: &str, key: &str, revision: u64) -> io::Result<Option<Value>> {
        Ok(self
            .read_state_snapshot(workflow, Some(revision))?
            .state
            .into_iter()
            .find(|item| item.workflow == workflow && item.key == key)
            .map(|item| {
                item.secret_ref
                    .map_or(item.value, |secret_ref| json!({"secretRef":secret_ref}))
            }))
    }

    fn resolve_secret(&self, workflow: &str, origin: &str, secret_ref: &str, revision: u64) -> io::Result<Option<String>> {
        let value = self
            .read_state_snapshot(workflow, Some(revision))?
            .state
            .into_iter()
            .find(|item| {
                item.workflow == workflow && item.secret && item.secret_ref.as_deref() == Some(secret_ref)
                    && item.metadata.as_ref().and_then(|metadata| metadata["httpOrigin"].as_str()) == Some(origin)
            })
            .map(|item| item.value);
        value
            .map(|value| {
                value.as_str().map(str::to_owned).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "secret workflow state must be a string",
                    )
                })
            })
            .transpose()
    }

    fn claim_due_cron(&self, now: u64) -> io::Result<Vec<CronOccurrence>> {
        let _guard = self.lock.lock().map_err(lock_error)?;
        let file = self.read()?;
        let mut due = Vec::new();
        for automation in &file.automations {
            let Some(scheduled_at) = automation.next_fire_at_ms else {
                continue;
            };
            if automation.enabled && scheduled_at <= now
                && let Some(definition) = file.workflows.iter().find(|item| item.name == automation.workflow)
            {
                due.push(CronOccurrence {
                    automation_ref: automation.automation_ref.clone(),
                    automation_revision: automation.revision,
                    definition_revision: definition.revision,
                    scheduled_at_ms: scheduled_at,
                });
            }
        }
        Ok(due)
    }

    fn admit_cron(
        &self,
        occurrence: &CronOccurrence,
        jobs: &JobRegistry,
        admit: impl FnOnce(&WorkflowDefinition) -> Option<JobRecord>,
    ) -> io::Result<()> {
        let _guard = self.lock.lock().map_err(lock_error)?;
        let _file_guard = self.lock_file()?;
        let mut file = self.read()?;
        let scheduled_at = occurrence.scheduled_at_ms;
        let Some(automation) = file.automations.iter_mut().find(|item| {
            item.automation_ref == occurrence.automation_ref
                && item.revision == occurrence.automation_revision
                && item.enabled
                && item.next_fire_at_ms == Some(scheduled_at)
        }) else { return Ok(()); };
        let Some(definition) = file.workflows.iter().find(|item| {
            item.name == automation.workflow && item.revision == occurrence.definition_revision
        }) else { return Ok(()); };
        // Recover the durable admission before compiling or starting the current definition.
        let request_key = occurrence.request_key(&definition.name);
        let jobs = jobs.list()?;
        let existing = jobs.iter().find(|job| {
            job.kind == "workflow" && job.request_key == request_key
        });
        let legacy_key = occurrence.legacy_request_key(&definition.name);
        let matches_receipt = |run: &JobRecord| occurrence.matches_admission(run, |revision| {
            revision > 0 && revision <= occurrence.definition_revision
        });
        let run = match existing {
            Some(run) => Some(run).filter(|run| matches_receipt(run)).cloned(),
            None => jobs.iter().find(|run| {
                run.kind == "workflow" && run.request_key == legacy_key && matches_receipt(run)
            }).cloned().or_else(|| admit(definition).filter(|run| occurrence.matches_run(run))),
        };
        let Some(run) = run else {
            return Ok(());
        };
        automation.last_fired_at_ms = Some(scheduled_at);
        let next = next_workflow_cron(&automation.trigger, unix_ms().max(scheduled_at));
        automation.next_fire_at_ms = next.as_ref().copied().unwrap_or(None);
        automation.last_run_id = Some(run.id);
        self.write(&file)?;
        next.map(|_| ())
    }

    /// Saved definitions plus the built-in ones; a saved name is never shadowed.
    pub fn list(&self) -> io::Result<Vec<WorkflowDefinition>> {
        let mut workflows = self.read()?.workflows;
        for builtin in builtin_workflows() {
            if !workflows.iter().any(|item| item.name == builtin.name) {
                workflows.push(builtin);
            }
        }
        workflows.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(workflows)
    }

    fn webhook_workflows(&self, event: &Value) -> io::Result<Vec<WorkflowDefinition>> {
        let _guard = self.lock.lock().map_err(lock_error)?;
        let file = self.read()?;
        Ok(file.workflows.into_iter().filter(|workflow| file.automations.iter().any(|automation| automation.enabled && automation.workflow == workflow.name && automation.trigger.webhook.as_ref().is_some_and(|webhook| webhook_matches(webhook, event)))).collect())
    }

    pub fn get(&self, name: &str) -> io::Result<Option<WorkflowDefinition>> {
        Ok(self.list()?.into_iter().find(|item| item.name == name))
    }

    fn read(&self) -> io::Result<WorkflowFile> {
        Ok(Self::read_with_format(&self.path)?.0)
    }

    /// Validate a rollback target's store without locking, migrating, or writing it.
    pub fn check_store(path: &Path) -> io::Result<()> {
        Self::read_with_format(path).map(|_| ())
    }

    fn read_with_format(path: &Path) -> io::Result<(WorkflowFile, bool)> {
        match fs::read(path) {
            Ok(bytes) => {
                let (mut file, legacy) = match serde_json::from_slice(&bytes).map_err(invalid_data)? {
                    StoredWorkflows::Current(envelope) => (envelope.herder_workflows_v2, false),
                    StoredWorkflows::Legacy(file) => (file, true),
                    StoredWorkflows::LegacyTypeScript(rows) => {
                        let workflows = rows
                            .into_iter()
                            .map(|row| {
                                let updated_at_ms = chrono::DateTime::parse_from_rfc3339(&row.updated_at)
                                    .map_err(invalid_data)?
                                    .timestamp_millis();
                                Ok(WorkflowDefinition {
                                    name: row.name,
                                    source: row.source,
                                    triggers: None,
                                    revision: 1,
                                    updated_at_ms: u64::try_from(updated_at_ms).map_err(invalid_data)?,
                                    builtin: false,
                                })
                            })
                            .collect::<io::Result<_>>()?;
                        (WorkflowFile { workflows, ..WorkflowFile::default() }, true)
                    }
                };
                for workflow in &mut file.workflows {
                    workflow.revision = workflow.revision.max(1);
                    if workflow.triggers.is_none() {
                        workflow.triggers = workflow_triggers_from_source(&workflow.source);
                    }
                }
                Ok((file, legacy))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok((WorkflowFile::default(), false)),
            Err(error) => Err(error),
        }
    }

    fn migrate(&self) -> io::Result<()> {
        let _guard = self.lock.lock().map_err(lock_error)?;
        let _file_guard = self.lock_file()?;
        #[cfg(unix)]
        if self.path.try_exists()? {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.path, fs::Permissions::from_mode(0o600))?;
        }
        let (mut file, legacy) = Self::read_with_format(&self.path)?;
        let previous = file.clone();
        let now = unix_ms();
        for workflow in file.workflows.clone() {
            let migrated_at = if workflow.updated_at_ms == 0 {
                now
            } else {
                workflow.updated_at_ms
            };
            if !file
                .revisions
                .iter()
                .any(|revision| revision.name == workflow.name && revision.revision == workflow.revision)
            {
                file.revisions.push(WorkflowRevision {
                    name: workflow.name.clone(),
                    source: workflow.source.clone(),
                    triggers: workflow.triggers.clone(),
                    revision: workflow.revision,
                    created_at_ms: migrated_at,
                });
            }
            sync_automations(&mut file, &workflow, migrated_at, true)?;
        }
        file.revisions
            .sort_by(|left, right| (&left.name, left.revision).cmp(&(&right.name, right.revision)));
        if legacy || file != previous {
            self.write(&file)?;
        }
        Ok(())
    }

    fn write(&self, file: &WorkflowFile) -> io::Result<()> {
        let parent = self.path.parent().filter(|path| !path.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let mut output = tempfile::NamedTempFile::new_in(parent)?;
        let envelope = WorkflowEnvelope { workflows: (), herder_workflows_v2: file };
        serde_json::to_writer(&mut output, &envelope).map_err(invalid_data)?;
        std::io::Write::flush(&mut output)?;
        output.as_file().sync_all()?;
        output.persist(&self.path).map_err(|error| error.error)?;
        Ok(())
    }
}

fn sync_automations(
    file: &mut WorkflowFile,
    definition: &WorkflowDefinition,
    now: u64,
    allow_invalid: bool,
) -> io::Result<()> {
    let prefix = format!("workflow:{}:", digest(definition.name.as_bytes()));
    let previous: BTreeMap<String, WorkflowAutomation> = file
        .automations
        .iter()
        .filter(|item| item.workflow == definition.name)
        .cloned()
        .map(|item| (item.automation_ref.clone(), item))
        .collect();
    for automation in previous.values() {
        file.automation_revisions.insert(automation.automation_ref.clone(), automation.revision);
    }
    file.automations
        .retain(|item| item.workflow != definition.name);
    let triggers = definition.triggers.clone().unwrap_or_default();
    let mut moved: Vec<_> = previous.values().filter(|existing| {
        let slot = existing.automation_ref.strip_prefix(&prefix).and_then(|index| index.parse::<usize>().ok());
        slot.and_then(|index| triggers.get(index)) != Some(&existing.trigger)
    }).collect();
    for (index, trigger) in triggers.iter().cloned().enumerate() {
        let automation_ref = format!("{prefix}{index}");
        let (next_fire_at_ms, diagnostic) = match next_workflow_cron(&trigger, now) {
            Ok(next) => (next, None),
            Err(error) if allow_invalid => (None, Some(error.to_string())),
            Err(error) => return Err(error),
        };
        let same_slot = previous.get(&automation_ref);
        let exact = same_slot.filter(|existing| existing.trigger == trigger);
        let matching = exact.or_else(|| moved.iter().position(|existing| existing.trigger == trigger).map(|index| moved.remove(index)));
        let existing = matching.or_else(|| same_slot.filter(|existing| !triggers.contains(&existing.trigger)));
        let mut automation = match existing {
            Some(existing) if exact.is_some() => existing.clone(),
            Some(existing) => WorkflowAutomation {
                revision: file.automation_revisions.get(&automation_ref).copied().unwrap_or(0) + 1,
                automation_ref,
                trigger,
                updated_at_ms: now,
                next_fire_at_ms: if existing.enabled
                    && (existing.trigger.cron.is_none() || existing.next_fire_at_ms.is_some())
                { next_fire_at_ms } else { None },
                ..existing.clone()
            },
            None => WorkflowAutomation {
                revision: file.automation_revisions.get(&automation_ref).copied().unwrap_or(0) + 1,
                automation_ref,
                workflow: definition.name.clone(),
                enabled: !allow_invalid || trigger.cron.is_none() || trigger.webhook.is_some(),
                trigger,
                created_at_ms: now,
                updated_at_ms: now,
                next_fire_at_ms: if allow_invalid { None } else { next_fire_at_ms },
                last_fired_at_ms: None,
                last_run_id: None,
                diagnostic: None,
            },
        };
        if diagnostic.is_some() {
            automation.enabled &= automation.trigger.webhook.is_some();
            automation.next_fire_at_ms = None;
        }
        automation.diagnostic = diagnostic;
        file.automations.push(automation);
    }
    Ok(())
}

fn next_workflow_cron(
    trigger: &crate::mcp::catalog::WorkflowTrigger,
    after: u64,
) -> io::Result<Option<u64>> {
    trigger
        .cron
        .as_deref()
        .map(|expression| {
            crate::application::scoped_stop::wait_automation::parse_cron(expression)
                .and_then(|schedule| schedule.next_fire(after, "UTC"))
                .map_err(|code| io::Error::new(io::ErrorKind::InvalidInput, code))
        })
        .transpose()
}

fn validate_state_key(workflow: &str, key: &str) -> io::Result<()> {
    if workflow.is_empty() || workflow.len() > 128 || key.is_empty() || key.len() > 256 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid workflow state key",
        ));
    }
    Ok(())
}

fn lock_error<T>(_: std::sync::PoisonError<T>) -> io::Error {
    io::Error::other("workflow store unavailable")
}

fn invalid_data(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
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
        for builtin in [github_wait_ci(), resource_wait(), bezbrowser_wait_inbox()] {
            if !blocks.iter().any(|block| block.name == builtin.name) {
                blocks.push(builtin);
            }
        }
        blocks.sort_by(|left, right| left.name.cmp(&right.name));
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
    let mut in_string = false;
    let mut escaped = false;
    while let Some(character) = chars.next() {
        if in_string {
            normalized.push(character);
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
        } else if character == '"' {
            in_string = true;
            normalized.push(character);
        } else if character.is_ascii_alphabetic() || character == '_' {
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
    let cron = object
        .get("cron")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let resource = object
        .get("resource")
        .and_then(|value| serde_json::from_value(value.clone()).ok());
    (webhook.is_some() || cron.is_some() || resource.is_some()).then_some(vec![
        catalog::WorkflowTrigger {
            webhook,
            cron,
            resource,
        },
    ])
}

/// Static check only: the script is type-checked against the facade and never executed here.
pub fn validate_source(source: &str) -> io::Result<()> {
    compile_workflow(source).map(|_| ())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowCompletion {
    pub message_id: String,
    pub text: String,
}

pub fn take_unseen_completion(
    last_message_id: Option<&str>,
    message_id: &str,
    text: Option<String>,
) -> Option<WorkflowCompletion> {
    if last_message_id == Some(message_id) {
        return None;
    }
    text.map(|text| WorkflowCompletion {
        message_id: message_id.to_owned(),
        text,
    })
}

const WORKFLOW_EFFORTS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh"];

/// Normalize a workflow effort at the host boundary so every adapter sees a
/// supported Codex spelling and invalid values fail the current step.
fn normalize_effort(value: Option<&str>) -> Result<Option<String>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    let normalized = if value == "light" { "low" } else { value };
    if WORKFLOW_EFFORTS.contains(&normalized) {
        Ok(Some(normalized.to_owned()))
    } else {
        Err(format!(
            "invalid workflow reasoning effort '{value}', expected one of {} or light",
            WORKFLOW_EFFORTS.join(", ")
        ))
    }
}

fn default_effort(model: Option<&str>) -> Option<&'static str> {
    let model = model?.to_ascii_lowercase();
    [("terra", "high"), ("sol", "medium"), ("astra", "low")]
        .into_iter()
        .find_map(|(family, effort)| model.contains(family).then_some(effort))
}

fn effective_effort(
    model: Option<&str>,
    step_effort: Option<&str>,
    options_effort: Option<&str>,
) -> Result<Option<String>, String> {
    let step_effort = normalize_effort(step_effort)?;
    if step_effort.is_some() {
        return Ok(step_effort);
    }
    Ok(normalize_effort(options_effort)?.or_else(|| default_effort(model).map(str::to_owned)))
}

fn is_codex_dispatch(harness: Option<&str>, remote: bool) -> bool {
    harness
        .map(|harness| harness.eq_ignore_ascii_case("codex"))
        .unwrap_or(!remote)
}

fn model_for_create(is_codex: bool, forward_model: bool, model: Option<&str>) -> Option<String> {
    (is_codex || forward_model)
        .then(|| model.map(str::to_owned))
        .flatten()
}

/// Parse and validate the one structured answer accepted from a child.
pub fn parse_structured(text: &str, schema: &Value) -> Result<Value, Vec<String>> {
    parse_structured_with_constraint(text, schema, None)
}

fn parse_structured_with_constraint(
    text: &str,
    schema: &Value,
    constraint: Option<&Value>,
) -> Result<Value, Vec<String>> {
    let trimmed = text.trim();
    let body = if trimmed.starts_with("```") {
        trimmed
            .split_once('\n')
            .and_then(|(_, body)| body.strip_suffix("```"))
            .map(str::trim)
            .unwrap_or(trimmed)
    } else {
        trimmed
    };
    let Some(start) = body.find('{') else {
        return Err(vec!["structured answer must contain a JSON object".into()]);
    };
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut end = None;
    for (offset, character) in body[start..].char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            continue;
        }
        match character {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    end = Some(start + offset + character.len_utf8());
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(end) = end else {
        return Err(vec![
            "structured answer contains an incomplete JSON object".into(),
        ]);
    };
    let value = match serde_json::from_str::<Value>(&body[start..end]) {
        Ok(value) => value,
        Err(error) => return Err(vec![format!("structured JSON is invalid: {error}")]),
    };
    for schema in std::iter::once(schema).chain(constraint) {
        let validator = jsonschema::validator_for(schema)
            .map_err(|error| vec![format!("schema is invalid: {error}")])?;
        let errors: Vec<String> = validator
            .iter_errors(&value)
            .map(|error| error.to_string())
            .collect();
        if !errors.is_empty() {
            return Err(errors);
        }
    }
    Ok(value)
}

const FACADE_DTS: &str = r#"
declare var globalThis: any;
declare var workflowGlobal: any;
/** Ask a model in a fresh child session of this instance. `model` must be an id of the instance catalog; structured asks resolve only after schema validation. */
interface AgentTool { name: string; description?: string; effect: "read" | "write"; inputSchema: unknown; }
interface AgentAskOptions { tools?: AgentTool[]; finalSchema?: unknown; instance?: string; limits?: { maxRounds?: number; maxToolCalls?: number; maxOutputBytes?: number }; timeoutMs?: number; }
declare function agent(harness: string, model?: string): { ask<T = string>(prompt: string, options?: AgentAskOptions): Promise<T> };
/** Pause the run for `value` milliseconds; the pause survives a restart. */
declare function sleep(value: number): Promise<null>;
/** Resource waits require an attached transport; notifications only wake a reread. */
interface WorkflowResourceWait { kind: "mcpResource"; target: string; uri: string; deadlineMs?: number }
declare function wait(condition: unknown): Promise<any>;
/** Call an MCP tool through the owner's GPTAdmin binding; `target` is the server reference, for example "shell:<host>". Not limited to reads and not idempotent. */
declare function mcp(target: string, tool: string, args: unknown): Promise<any>;
/** Send `message` to an existing session. The delivery key follows from the call position, so a replay reuses it. */
declare function deliver(value: { session_ref: string; message: string } | { sessionRef: string; message: string }): Promise<null>;
/** Send `text` to a Claude cloud session. */
declare function callback(sessionId: string, text: string): Promise<null>;
/** Current time in milliseconds since the Unix epoch; journaled, so a replay sees the same value. */
declare function now(): Promise<number>;
/** Append `value` to the run's event list. */
declare function log(value: unknown): Promise<null>;
/** Append a named step to the run's event list. */
declare function phase(value: string): Promise<null>;
/** Call `fn(attempt)` until it resolves or `count` attempts are used; rethrows the last error. */
declare function retry<T>(count: number, fn: (attempt: number) => Promise<T>): Promise<T>;
/** Return the first result; rethrows the last error when every function fails. */
declare function fallback<T>(...fns: Array<() => Promise<T>>): Promise<T>;
/** One step of an `ask` route: where to ask, which model, and how hard to try it. */
interface AskStep {
  /** A model id of the step's instance catalog. */
  model?: string;
  /** Recorded for the run log; `instance` picks where the step runs. */
  harness?: string;
  /** An instance_ref from `discover instances`, e.g. "opencode-noticeplace-local"; omit for this workflow's own instance. */
  instance?: string;
  /** Working directory of a step on another instance; defaults to this workflow's. */
  cwd?: string;
  /** Cap on transient retries (default unlimited). */
  retries?: number;
  /** Exponential backoff base in ms (default 10000, capped at 300000 with jitter). */
  backoffMs?: number;
  /** Idle time in ms before asking the child for status. */
  timeoutMs?: number;
  /** Optional wall-clock limit in ms. */
  maxMs?: number;
  /** Codex reasoning effort, with light accepted as an alias for low. */
  effort?: string;
  /** Up to two same-session corrections for a structured answer. */
  schemaRetries?: number;
}
/**
 * Ask a child session with declarative retries and fallbacks, e.g.
 * ask(prompt, { route: [{ model: "gpt-6.1-terra", retries: 3, backoffMs: 10000, timeoutMs: 1800000 }, { model: "gpt-6.2-sol" },
 *   { instance: "opencode-noticeplace-local", model: "zai-coding-plan/glm-5.4" }] }).
 * Transient errors continue the same session. Quota errors advance the route or wait for reset.
 */
declare function ask<T = string>(prompt: string, options?: { model?: string; route?: AskStep[]; retries?: number; backoffMs?: number; timeoutMs?: number; maxMs?: number; effort?: string; schema?: object; schemaRetries?: number; mutating?: boolean }): Promise<T>;
declare const REVIEW_SCHEMA: object;
declare function review(options: { path: string; base: string; head: string; files?: string[]; focus: string; acceptance: string; route?: AskStep[]; schema?: object; mode?: "bounded" | "full" }): Promise<{ verdict: "approve" | "request_changes"; findings: Array<{ file: string; line: number; severity: "blocker" | "major" | "minor"; message: string; fix: string }> }>;
interface GitDiffFile { path: string; status: string; additions: number; deletions: number; }
interface GitDiff { base_commit: string; head_commit: string; files: GitDiffFile[]; diff: string; truncated: boolean; omitted: string[]; }
/** Read-only git for one repository on this host. */
declare function git(operation: { op: "branches"; path: string; main?: string }): Promise<GitBranches>;
declare function git(operation: { op: "diff"; path: string; base: string; head: string; files?: string[]; max_bytes?: number; full?: boolean }): Promise<GitDiff>;
interface GitBranches {
  repo: string;
  main: string;
  main_commit: string;
  branches: GitBranch[];
  summary: string;
}
interface GitBranch {
  branch: string;
  remote: boolean;
  /** Calendar days between the last commit of the branch and today, local time. */
  age_days: number;
  /** Date of the last commit of the branch, local time. */
  committed: string;
  /** Last commit time of the branch in seconds since the Unix epoch. */
  committed_at: number;
  /** Commits reachable from the branch but not from main. */
  outside_main: number;
  /** Of those, commits other than merges whose patch does not exist on main; the rule of `git cherry`. */
  unique: number;
  /** Of those, commits whose patch already exists on main: what a squash merge leaves behind. */
  equivalent: number;
  /** Directory of the worktree holding the local branch, when there is one. */
  worktree_path: string | null;
}
/** Read herder's own data in the host process under the caller's rights. `tool` is a flat herder tool name and `args` its arguments, for example "session_list" with {}. Only operations that read are accepted; anything that changes state is refused. Resolves to the structured result; a refused or failed read rejects with the reason. One call is limited to 20 s. */
declare function herder(tool: string, args: { [key: string]: unknown }): Promise<any>;
type WorkflowSecretValue = string | { secretRef: string };
interface WorkflowHttpRequest {
  method?: "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS";
  url: string;
  query?: { [key: string]: WorkflowSecretValue | number | boolean | Array<WorkflowSecretValue | number | boolean> };
  headers?: { [key: string]: WorkflowSecretValue };
  cookies?: { [key: string]: WorkflowSecretValue };
  captureCookies?: boolean;
  body?: unknown;
  timeoutMs?: number;
  retries?: number;
  redirects?: number;
  maxResponseBytes?: number;
}
interface WorkflowHttpResponse {
  status: number;
  headers: { [key: string]: string[] };
  cookies: Array<{ name: string; value: { secretRef: string } }>;
  text: string;
  json: any | null;
}
/** Native bounded HTTP. Secrets require an owner grant in state metadata (httpOrigin), HTTPS, and same-origin redirects. Cookie capture is off unless requested. */
declare function http(request: WorkflowHttpRequest): Promise<WorkflowHttpResponse>;
/** Call one existing bezbrowser child tool through a GPTAdmin node target. */
declare function browser(target: string, tool: string, args: { [key: string]: unknown }): Promise<any>;
interface WorkflowStateSetOptions { secret?: boolean; metadata?: unknown; expectedRevision?: number; }
/** Durable workflow-scoped state. Secret reads return a secret reference, never plaintext. */
declare const state: {
  get(key: string): Promise<any | { secretRef: string } | null>;
  list(): Promise<Array<{ key: string; value: any | null; metadata: any | null; secret: boolean; redacted: boolean; secret_ref: string | null; revision: number; last_writer_run: string | null; last_writer_at_ms: number }>>;
  set(key: string, value: any, options?: WorkflowStateSetOptions): Promise<{ revision: number }>;
  delete(key: string, revision: number): Promise<null>;
};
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
const typecheckPath = require('path').resolve(sourcePath + '.typecheck.ts');
const program = ts.createProgram([typecheckPath, facadePath], options);
const diagnostics = ts.getPreEmitDiagnostics(program).filter(d => !d.file || d.file.fileName === typecheckPath);
if (diagnostics.length) {
  const host = { getCanonicalFileName: f => f, getCurrentDirectory: () => require('path').dirname(typecheckPath), getNewLine: () => '\n' };
  process.stderr.write(ts.formatDiagnostics(diagnostics, host));
  process.exit(2);
}
const parsed = ts.createSourceFile(sourcePath, source, ts.ScriptTarget.ES2020, true, ts.ScriptKind.TS);
const limitsDeclaration = parsed.statements.find(s => ts.isVariableStatement(s)
  && s.modifiers?.some(m => m.kind === ts.SyntaxKind.ExportKeyword)
  && s.declarationList.declarations.some(d => ts.isIdentifier(d.name) && d.name.text === 'limits'));
const instrumented = limitsDeclaration
  ? source.slice(0, limitsDeclaration.end) + '\nif (limits && Number.isSafeInteger(limits.cpuMs) && limits.cpuMs >= 0) __setCpuLimit(limits.cpuMs);\n' + source.slice(limitsDeclaration.end)
  : source;
const runnable = instrumented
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
            "TypeScript compiler is unavailable: start herder from a checkout with node_modules/typescript or set AGENT_HERDER_TYPESCRIPT_MODULE",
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
        // The driver reports positions relative to its temporary directory: the author sees workflow.ts lines.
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
pub fn resource_wait() -> BlockDefinition {
    BlockDefinition {
        name: "resource.wait".into(),
        signature: "resource.wait(target: string, uri: string): Promise<any>".into(),
        source: r#"globalThis.resource = globalThis.resource || {};
resource.wait = async (target: string, uri: string) => await wait({ kind: "mcpResource", target, uri });"#.into(),
    }
}
pub fn bezbrowser_wait_inbox() -> BlockDefinition {
    BlockDefinition {
        name: "bezbrowser.waitInbox".into(),
        signature: "bezbrowser.waitInbox(target: string, browserId: string): Promise<any>".into(),
        source: r#"globalThis.bezbrowser = globalThis.bezbrowser || {};
bezbrowser.waitInbox = async (target: string, browserId: string) => await wait({ kind: "mcpResource", target, uri: `bezbrowser://chat/inbox/${encodeURIComponent(browserId)}` });"#.into(),
    }
}

const HTTP_REQUEST_LIMIT: usize = 1024 * 1024;
const HTTP_RESPONSE_LIMIT: usize = 4 * 1024 * 1024;
const HTTP_RETRY_LIMIT: u64 = 3;
const HTTP_REDIRECT_LIMIT: u64 = 10;
const HTTP_TIMEOUT_LIMIT_MS: u64 = 120_000;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WorkflowHttpRequest {
    #[serde(default = "default_http_method")]
    method: String,
    url: String,
    #[serde(default)]
    query: BTreeMap<String, Value>,
    #[serde(default)]
    headers: BTreeMap<String, Value>,
    #[serde(default)]
    cookies: BTreeMap<String, Value>,
    #[serde(default)]
    capture_cookies: bool,
    body: Option<Value>,
    timeout_ms: Option<u64>,
    retries: Option<u64>,
    redirects: Option<u64>,
    max_response_bytes: Option<usize>,
}

fn default_http_method() -> String {
    "GET".into()
}

struct MaterializedHttpRequest {
    method: reqwest::Method,
    url: reqwest::Url,
    headers: reqwest::header::HeaderMap,
    body: Option<Vec<u8>>,
    timeout: Duration,
    retries: u64,
    redirects: u64,
    response_limit: usize,
    secrets: Vec<String>,
    capture_cookies: bool,
}

struct RawHttpResponse {
    status: u16,
    headers: BTreeMap<String, Vec<String>>,
    cookies: Vec<(String, String)>,
    text: String,
    secrets: Vec<String>,
}

pub fn validate_http_url(raw: &str) -> Result<reqwest::Url, String> {
    validate_http_url_with_policy(raw, false)
}

fn validate_http_url_with_policy(raw: &str, allow_private: bool) -> Result<reqwest::Url, String> {
    let url = reqwest::Url::parse(raw).map_err(|_| "HTTP URL is invalid".to_owned())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("HTTP URL must be an http(s) URL without credentials".into());
    }
    if !allow_private
        && let Some(ip) = url.host_str().and_then(|host| host.parse::<IpAddr>().ok())
        && !public_ip(ip)
    {
        return Err("HTTP target is blocked by SSRF policy".into());
    }
    Ok(url)
}

fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => public_ipv4(ip),
        IpAddr::V6(ip) => public_ipv6(ip),
    }
}

fn public_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || ip.is_multicast()
        || octets[0] == 0
        || (octets[0] == 100 && (64..=127).contains(&octets[1]))
        || (octets[0] == 198 && (18..=19).contains(&octets[1]))
        || octets[0] >= 240)
}

fn public_ipv6(ip: Ipv6Addr) -> bool {
    let segments = ip.segments();
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (segments[0] & 0xfe00) == 0xfc00
        || (segments[0] & 0xffc0) == 0xfe80
        || (segments[0] == 0x2001 && segments[1] == 0x0db8))
        && ip.to_ipv4_mapped().is_none_or(public_ipv4)
}

async fn pinned_target(
    url: &reqwest::Url,
    allow_private: bool,
) -> Result<(String, SocketAddr), String> {
    let host = url
        .host_str()
        .ok_or_else(|| "HTTP target has no host".to_owned())?;
    let port = url
        .port_or_known_default()
        .ok_or_else(|| "HTTP target has no port".to_owned())?;
    let addresses: Vec<_> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|_| "HTTP target DNS lookup failed".to_owned())?
        .collect();
    if addresses.is_empty()
        || (!allow_private && addresses.iter().any(|address| !public_ip(address.ip())))
    {
        return Err("HTTP target is blocked by SSRF policy".into());
    }
    Ok((host.to_owned(), addresses[0]))
}

fn resolve_http_value(
    value: &Value,
    resolve_secret: &mut impl FnMut(&str) -> Result<String, String>,
    secrets: &mut Vec<String>,
) -> Result<String, String> {
    if let Some(value) = value.as_str() {
        return Ok(value.to_owned());
    }
    if let Some(secret_ref) = value
        .as_object()
        .filter(|object| object.len() == 1)
        .and_then(|object| object.get("secretRef"))
        .and_then(Value::as_str)
    {
        let secret = resolve_secret(secret_ref)?;
        if secret.is_empty() {
            return Err("HTTP secret reference resolved to an empty value".into());
        }
        secrets.push(secret.clone());
        return Ok(secret);
    }
    match value {
        Value::Bool(value) => Ok(value.to_string()),
        Value::Number(value) => Ok(value.to_string()),
        _ => Err("HTTP value must be a scalar or secret reference".into()),
    }
}

fn resolve_body_secrets(
    value: Value,
    resolve_secret: &mut impl FnMut(&str) -> Result<String, String>,
    secrets: &mut Vec<String>,
) -> Result<Value, String> {
    match value {
        Value::Array(values) => values
            .into_iter()
            .map(|value| resolve_body_secrets(value, resolve_secret, secrets))
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array),
        Value::Object(object) if object.len() == 1 && object.contains_key("secretRef") => {
            resolve_http_value(&Value::Object(object), resolve_secret, secrets).map(Value::String)
        }
        Value::Object(object) => object
            .into_iter()
            .map(|(key, value)| {
                resolve_body_secrets(value, resolve_secret, secrets).map(|value| (key, value))
            })
            .collect::<Result<serde_json::Map<_, _>, _>>()
            .map(Value::Object),
        value => Ok(value),
    }
}

fn materialize_http_request(
    request: WorkflowHttpRequest,
    mut resolve_secret: impl FnMut(&str) -> Result<String, String>,
    allow_private: bool,
) -> Result<MaterializedHttpRequest, String> {
    let method = request
        .method
        .parse::<reqwest::Method>()
        .map_err(|_| "HTTP method is invalid".to_owned())?;
    if !matches!(
        method,
        reqwest::Method::GET
            | reqwest::Method::POST
            | reqwest::Method::PUT
            | reqwest::Method::PATCH
            | reqwest::Method::DELETE
            | reqwest::Method::HEAD
            | reqwest::Method::OPTIONS
    ) {
        return Err("HTTP method is not supported".into());
    }
    let mut url = validate_http_url_with_policy(&request.url, allow_private)?;
    let mut secrets: Vec<String> = url.query_pairs()
        .filter(|(key, value)| sensitive_header(key) && !value.is_empty())
        .map(|(_, value)| value.into_owned()).collect();
    {
        let mut query = url.query_pairs_mut();
        for (key, value) in request.query {
            if let Some(values) = value.as_array() {
                for value in values {
                    let value = resolve_http_value(value, &mut resolve_secret, &mut secrets)?;
                    if sensitive_header(&key) && !value.is_empty() {
                        secrets.push(value.clone());
                    }
                    query.append_pair(&key, &value);
                }
            } else {
                let value = resolve_http_value(&value, &mut resolve_secret, &mut secrets)?;
                if sensitive_header(&key) && !value.is_empty() {
                    secrets.push(value.clone());
                }
                query.append_pair(&key, &value);
            }
        }
    }
    let mut headers = reqwest::header::HeaderMap::new();
    for (name, value) in request.headers {
        let name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| "HTTP header name is invalid".to_owned())?;
        if name == reqwest::header::HOST {
            return Err("HTTP Host header overrides are not allowed".into());
        }
        let value = resolve_http_value(&value, &mut resolve_secret, &mut secrets)?;
        if sensitive_header(name.as_str()) && !value.is_empty() {
            secrets.push(value.clone());
            if matches!(name.as_str(), "authorization" | "proxy-authorization") {
                if let Some((_, credential)) = value.split_once(' ') {
                    secrets.push(credential.trim().to_owned());
                }
            } else if name == reqwest::header::COOKIE {
                secrets.extend(value.split(';').filter_map(|pair| {
                    pair.split_once('=').map(|(_, value)| value.trim().to_owned())
                }));
            }
        }
        let value = reqwest::header::HeaderValue::from_str(&value)
            .map_err(|_| "HTTP header value is invalid".to_owned())?;
        headers.append(name, value);
    }
    if !request.cookies.is_empty() {
        let mut cookies = Vec::new();
        for (name, value) in request.cookies {
            if name.is_empty()
                || name
                    .bytes()
                    .any(|byte| byte <= b' ' || matches!(byte, b';' | b',' | b'='))
            {
                return Err("HTTP cookie name is invalid".into());
            }
            let value = resolve_http_value(&value, &mut resolve_secret, &mut secrets)?;
            if value
                .bytes()
                .any(|byte| byte < b' ' || matches!(byte, b';' | b','))
            {
                return Err("HTTP cookie value is invalid".into());
            }
            if !value.is_empty() {
                secrets.push(value.clone());
            }
            cookies.push(format!("{name}={value}"));
        }
        headers.insert(
            reqwest::header::COOKIE,
            reqwest::header::HeaderValue::from_str(&cookies.join("; "))
                .map_err(|_| "HTTP cookies are invalid".to_owned())?,
        );
    }
    let body = request
        .body
        .map(|value| resolve_body_secrets(value, &mut resolve_secret, &mut secrets))
        .transpose()?
        .map(|value| match value {
            Value::String(value) => value.into_bytes(),
            value => {
                headers.entry(reqwest::header::CONTENT_TYPE).or_insert(
                    reqwest::header::HeaderValue::from_static("application/json"),
                );
                serde_json::to_vec(&value).expect("JSON body serializes")
            }
        });
    if !allow_private && url.scheme() != "https" && !secrets.is_empty() {
        return Err("HTTP requests containing credentials require HTTPS".into());
    }
    let request_bytes = url.as_str().len()
        + headers
            .iter()
            .map(|(name, value)| name.as_str().len() + value.as_bytes().len())
            .sum::<usize>()
        + body.as_ref().map_or(0, Vec::len);
    if request_bytes > HTTP_REQUEST_LIMIT {
        return Err("HTTP request exceeds 1 MiB".into());
    }
    let timeout_ms = request.timeout_ms.unwrap_or(30_000);
    if timeout_ms == 0 || timeout_ms > HTTP_TIMEOUT_LIMIT_MS {
        return Err("HTTP timeout must be between 1 and 120000 ms".into());
    }
    let retries = request.retries.unwrap_or(0);
    if retries > HTTP_RETRY_LIMIT {
        return Err("HTTP retries exceed the limit of 3".into());
    }
    let redirects = request.redirects.unwrap_or(5);
    if redirects > HTTP_REDIRECT_LIMIT {
        return Err("HTTP redirects exceed the limit of 10".into());
    }
    let response_limit = request.max_response_bytes.unwrap_or(HTTP_RESPONSE_LIMIT);
    if response_limit == 0 || response_limit > HTTP_RESPONSE_LIMIT {
        return Err("HTTP response limit must be between 1 byte and 4 MiB".into());
    }
    Ok(MaterializedHttpRequest {
        method,
        url,
        headers,
        body,
        timeout: Duration::from_millis(timeout_ms),
        retries,
        redirects,
        response_limit,
        secrets,
        capture_cookies: request.capture_cookies,
    })
}

async fn execute_http_request(
    request: WorkflowHttpRequest,
    resolve_secret: impl FnMut(&str) -> Result<String, String>,
    allow_private: bool,
) -> Result<RawHttpResponse, String> {
    let request = materialize_http_request(request, resolve_secret, allow_private)?;
    let retries = if matches!(request.method, reqwest::Method::GET | reqwest::Method::HEAD | reqwest::Method::OPTIONS) { request.retries } else { 0 };
    for attempt in 0..=retries {
        let result = tokio::time::timeout(
            request.timeout,
            execute_http_attempt(&request, allow_private),
        )
        .await
        .unwrap_or_else(|_| Err("HTTP request timed out".to_owned()));
        match result {
            Ok(response)
                if attempt < retries
                    && (response.status == 429 || response.status >= 500) => {}
            Ok(response) => return Ok(response),
            Err(_) if attempt < retries => {}
            Err(error) => return Err(error),
        }
    }
    Err("HTTP request failed".into())
}

async fn execute_http_attempt(
    request: &MaterializedHttpRequest,
    allow_private: bool,
) -> Result<RawHttpResponse, String> {
    let mut url = request.url.clone();
    let mut method = request.method.clone();
    let mut body = request.body.clone();
    let mut forward_sensitive = true;
    for redirect in 0..=request.redirects {
        let (host, address) = pinned_target(&url, allow_private).await?;
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .resolve(&host, address)
            .build()
            .map_err(|_| "HTTP client could not be created".to_owned())?;
        let mut builder = client.request(method.clone(), url.clone());
        for (name, value) in &request.headers {
            if forward_sensitive || !sensitive_header(name.as_str()) {
                builder = builder.header(name, value);
            }
        }
        if let Some(body) = &body {
            builder = builder.body(body.clone());
        }
        let response = builder
            .send()
            .await
            .map_err(|_| "HTTP transport failed".to_owned())?;
        let status = response.status();
        if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
            if redirect == request.redirects {
                return Err("HTTP redirect limit reached".into());
            }
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| "HTTP redirect has no valid location".to_owned())?;
            let next = url
                .join(location)
                .map_err(|_| "HTTP redirect location is invalid".to_owned())?;
            validate_http_url_with_policy(next.as_str(), allow_private)?;
            if !same_origin(&url, &next) && (!request.secrets.is_empty() || request.capture_cookies) {
                return Err("HTTP cross-origin redirect blocked for credentials or cookie capture".into());
            }
            forward_sensitive &= same_origin(&url, &next);
            if status == reqwest::StatusCode::SEE_OTHER
                || ((status == reqwest::StatusCode::MOVED_PERMANENTLY
                    || status == reqwest::StatusCode::FOUND)
                    && method == reqwest::Method::POST)
            {
                method = reqwest::Method::GET;
                body = None;
            }
            url = next;
            continue;
        }
        let mut headers = BTreeMap::<String, Vec<String>>::new();
        for (name, value) in response.headers() {
            let value = value.to_str().unwrap_or("[non-text header]").to_owned();
            headers
                .entry(name.as_str().to_ascii_lowercase())
                .or_default()
                .push(value);
        }
        let cookies = headers
            .get("set-cookie")
            .into_iter()
            .flatten()
            .filter_map(|header| parse_set_cookie(header))
            .collect();
        let mut bytes = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| "HTTP response body failed".to_owned())?;
            if bytes.len().saturating_add(chunk.len()) > request.response_limit {
                return Err("HTTP response exceeds configured size limit".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        return Ok(RawHttpResponse {
            status: status.as_u16(),
            headers,
            cookies,
            text: String::from_utf8_lossy(&bytes).into_owned(),
            secrets: request.secrets.clone(),
        });
    }
    Err("HTTP redirect limit reached".into())
}

fn same_origin(left: &reqwest::Url, right: &reqwest::Url) -> bool {
    left.scheme() == right.scheme()
        && left.host_str() == right.host_str()
        && left.port_or_known_default() == right.port_or_known_default()
}

fn parse_set_cookie(header: &str) -> Option<(String, String)> {
    let pair = header.split(';').next()?;
    let (name, value) = pair.split_once('=')?;
    (!name.trim().is_empty()).then(|| (name.trim().to_owned(), value.trim().to_owned()))
}

fn sensitive_header(name: &str) -> bool {
    let name = name.to_ascii_lowercase().replace('_', "-");
    matches!(
        name.as_str(),
        "authorization" | "proxy-authorization" | "cookie" | "set-cookie" | "x-api-key" | "api-key"
    ) || name.contains("token")
        || name.contains("secret")
        || name.contains("password")
        || name.contains("api-key")
}

fn response_redactor(secrets: &[String]) -> impl Fn(String) -> String + use<> {
    let patterns: Vec<String> = secrets.iter().filter(|secret| !secret.is_empty()).flat_map(|secret| {
        let encoded = serde_json::to_string(secret).unwrap_or_default();
        [secret.clone(), encoded.get(1..encoded.len().saturating_sub(1)).unwrap_or("").to_owned()]
    }).filter(|pattern| !pattern.is_empty()).collect();
    let mut patterns = patterns;
    patterns.sort_by_key(|item| std::cmp::Reverse(item.len()));
    let pattern = patterns.iter().map(|pattern| regex::escape(pattern)).collect::<Vec<_>>();
    let pattern = (!pattern.is_empty()).then(|| regex::RegexBuilder::new(&pattern.join("|")).size_limit(16 * 1024 * 1024).build());
    move |text| match &pattern {
        None => text,
        Some(Ok(pattern)) => redact_text(text, pattern),
        Some(Err(_)) => "[REDACTED]".into(),
    }
}

fn redact_text(text: String, pattern: &regex::Regex) -> String {
    let mut redacted = String::new();
    let mut end = 0;
    for found in pattern.find_iter(&text) {
        redacted.push_str(&text[end..found.start()]);
        redacted.push_str("[REDACTED]");
        if redacted.len() > HTTP_RESPONSE_LIMIT { return "[REDACTED]".into(); }
        end = found.end();
    }
    redacted.push_str(&text[end..]);
    if redacted.len() > HTTP_RESPONSE_LIMIT { "[REDACTED]".into() } else { redacted }
}

fn redact_json(value: Value, redact: &impl Fn(String) -> String) -> Value {
    match value {
        Value::String(text) => Value::String(redact(text)),
        Value::Array(items) => Value::Array(items.into_iter().map(|item| redact_json(item, redact)).collect()),
        Value::Object(items) => Value::Object(items.into_iter().map(|(key, value)| (redact(key), redact_json(value, redact))).collect()),
        Value::Number(_) | Value::Bool(_) => {
            let text = value.to_string();
            if redact(text.clone()) != text { json!("[REDACTED]") } else { value }
        }
        other => other,
    }
}

pub fn browser_mcp_request(tool: &str, args: Value) -> (&'static str, Value) {
    (
        "mcp_call",
        json!({"ref":"bezbrowser","name":tool,"arguments":args}),
    )
}

pub struct WorkflowApplication {
    workflows: WorkflowRepository,
    blocks: BlockRepository,
    jobs: Arc<JobRegistry>,
    host: Option<Arc<WorkflowHost>>,
    owns_legacy_jobs: bool,
    inflight: Arc<Mutex<BTreeMap<String, String>>>,
    aborts: Arc<Mutex<BTreeMap<String, Arc<AtomicBool>>>>,
    slots: Arc<Mutex<ModelSlots>>,
    #[cfg(test)]
    immediate_test_effect: Option<Arc<dyn Fn() + Send + Sync>>,
    #[cfg(test)]
    immediate_test_write: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    resource_transport: Option<Arc<dyn WorkflowResourceTransport>>,
    #[cfg(target_os = "linux")]
    isolated_repair: Option<Arc<coderabbit::OwnerRepair>>,
}

#[derive(Serialize, Deserialize)]
pub struct AskObservation {
    pub activity: Option<String>,
    pub last_assistant: Option<String>,
    pub terminal_turn: bool,
    pub outcome: Result<Option<WorkflowCompletion>, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_error: Option<WorkflowReadError>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowReadError {
    ConnectionUnavailable,
    Timeout,
    RateLimited,
    ServiceUnavailable,
    Unauthorized,
    InvalidResponse,
    RequestRejected,
    SessionMissing,
}

impl WorkflowReadError {
    pub fn code(self) -> &'static str {
        match self {
            Self::ConnectionUnavailable => "source_unavailable",
            Self::Timeout => "owner_read_timeout",
            Self::RateLimited => "rate_limited",
            Self::ServiceUnavailable => "service_unavailable",
            Self::Unauthorized => "unauthorized",
            Self::InvalidResponse => "invalid_response",
            Self::RequestRejected => "request_rejected",
            Self::SessionMissing => "session_missing",
        }
    }

    pub fn summary(self) -> &'static str {
        match self {
            Self::ConnectionUnavailable => "Codex read connection unavailable",
            Self::Timeout => "Codex read timed out",
            Self::RateLimited => "Codex read rate limited (429)",
            Self::ServiceUnavailable => "Codex read service unavailable",
            Self::Unauthorized => "Codex read unauthorized",
            Self::InvalidResponse => "Codex read returned an invalid response",
            Self::RequestRejected => "Codex read request was rejected",
            Self::SessionMissing => "Codex thread not found",
        }
    }

    fn retryable(self) -> bool {
        matches!(
            self,
            Self::ConnectionUnavailable
                | Self::Timeout
                | Self::RateLimited
                | Self::ServiceUnavailable
        )
    }
}

fn workflow_read_error_code(code: Option<&str>) -> Option<WorkflowReadError> {
    match code {
        Some("owner_read_timeout" | "owner_read_cooling_down") => Some(WorkflowReadError::Timeout),
        Some("source_unavailable" | "owner_busy" | "owner_execution_unavailable") => {
            Some(WorkflowReadError::ConnectionUnavailable)
        }
        Some("rate_limited") => Some(WorkflowReadError::RateLimited),
        Some("service_unavailable") => Some(WorkflowReadError::ServiceUnavailable),
        Some("unauthorized") => Some(WorkflowReadError::Unauthorized),
        Some("invalid_response") => Some(WorkflowReadError::InvalidResponse),
        Some("request_rejected") => Some(WorkflowReadError::RequestRejected),
        Some("session_missing") => Some(WorkflowReadError::SessionMissing),
        _ => None,
    }
}

pub fn workflow_read_error(error: impl Into<WorkflowReadError>) -> WorkflowReadError {
    error.into()
}

impl From<crate::domain::adapter::ReadError> for WorkflowReadError {
    fn from(error: crate::domain::adapter::ReadError) -> Self {
        match error
            .0
            .strip_prefix("OpenCode message history returned HTTP ")
            .and_then(|code| code.parse::<u16>().ok())
        {
            Some(401 | 403) => Self::Unauthorized,
            Some(404 | 410) => Self::SessionMissing,
            Some(429) => Self::RateLimited,
            Some(500..=599) => Self::ServiceUnavailable,
            Some(_) => Self::RequestRejected,
            None if error.0.contains("rejected the configured identity") => Self::Unauthorized,
            None if error.0.contains("timed out") => Self::Timeout,
            None if error.0.contains("decoding response body") => Self::InvalidResponse,
            None => Self::ConnectionUnavailable,
        }
    }
}

impl From<crate::adapters::codex::read::CodexReadError> for WorkflowReadError {
    fn from(error: crate::adapters::codex::read::CodexReadError) -> Self {
        use crate::adapters::codex::{
            connection::{OpenError, RpcError},
            read::CodexReadError,
        };

        match error {
            CodexReadError::Rpc(RpcError::Timeout { .. }) | CodexReadError::ReceiptDeadline => {
                WorkflowReadError::Timeout
            }
            CodexReadError::Rpc(RpcError::Remote { code, message, .. }) => match code {
                Some(401 | 403) => WorkflowReadError::Unauthorized,
                Some(404 | 410) => WorkflowReadError::SessionMissing,
                Some(429) => WorkflowReadError::RateLimited,
                Some(500..=599) => WorkflowReadError::ServiceUnavailable,
                Some(-32600 | -32602)
                    if message.starts_with("thread not found:")
                        || message.starts_with("thread is archived:") =>
                {
                    WorkflowReadError::SessionMissing
                }
                _ => WorkflowReadError::RequestRejected,
            },
            CodexReadError::Rpc(
                RpcError::NotRunning
                | RpcError::Process(_)
                | RpcError::Disconnected { .. }
                | RpcError::Read { .. }
                | RpcError::Write { .. }
                | RpcError::NotificationWrite { .. },
            )
            | CodexReadError::Open(
                OpenError::Socket { .. }
                | OpenError::Proxy(_)
                | OpenError::Spawn(_)
                | OpenError::PipeUnavailable(_),
            ) => WorkflowReadError::ConnectionUnavailable,
            _ => WorkflowReadError::InvalidResponse,
        }
    }
}

impl Default for AskObservation {
    fn default() -> Self {
        Self {
            activity: None,
            last_assistant: None,
            terminal_turn: false,
            outcome: Ok(None),
            read_error: None,
        }
    }
}

pub trait WorkflowCompletionReader: Send + Sync {
    fn harness(&self) -> &'static str {
        "codex"
    }

    fn observe(
        &self,
        native_session_id: &str,
        _turn_id: Option<&str>,
        last_message_id: Option<&str>,
    ) -> AskObservation {
        AskObservation {
            outcome: self.completion(native_session_id, last_message_id),
            ..AskObservation::default()
        }
    }

    fn completion(
        &self,
        native_session_id: &str,
        last_message_id: Option<&str>,
    ) -> Result<Option<WorkflowCompletion>, String>;
    fn mutation_finished(&self, native_session_id: &str, _request_key: &str) -> bool {
        matches!(self.completion(native_session_id, None), Ok(Some(_)))
    }
}

pub trait WorkflowCallback: Send + Sync {
    fn send(&self, session_id: &str, text: &str, input_id: &str) -> Result<Value, String>;
}

pub struct CloudWorkflowCallback;

impl WorkflowCallback for CloudWorkflowCallback {
    fn send(&self, session_id: &str, text: &str, input_id: &str) -> Result<Value, String> {
        use crate::application::claude_web_parent::CloudSessionSender;

        crate::application::browser_chat_parent::CloudCallbackSender::default()
            .send_message(session_id, text, input_id)
            .map_err(|error| error.message)
    }
}

pub trait WorkflowCreateResolver: Send + Sync {
    fn resolve_create<'a>(&'a self, task_id: &'a str) -> ApplicationFuture<'a>;
}

/// Reaches every owner instance of this process, so an `ask` route step can
/// run on another harness (for example a Codex workflow falling back to
/// OpenCode). Set once by the multi-owner server; a single-owner process has none.
static FLEET: OnceLock<Arc<dyn ApplicationPort>> = OnceLock::new();

pub fn attach_fleet(port: Arc<dyn ApplicationPort>) -> bool {
    FLEET.set(port).is_ok()
}

/// How often a step on another instance is polled for its answer.
const REMOTE_POLL_MS: u64 = 5_000;
pub const WORKFLOW_TURN_CURSOR: &str = "workflow-turn";

async fn read_remote_workflow_messages<F>(
    read: impl Fn(catalog::Request) -> F,
    session_ref: &str,
    cursor: String,
) -> Value
where
    F: Future<Output = Value>,
{
    let request = |cursor| {
        catalog::Request::Session(catalog::Session::Messages {
            session_ref: session_ref.to_owned(),
            cursor,
        })
    };
    let messages = read(request(Some(cursor))).await;
    if messages["code"] == "unsupported_cursor" {
        read(request(None)).await
    } else {
        messages
    }
}

/// The answer of a child session on another instance, read from the generic
/// `session status` and `session messages` results.
fn remote_answer(
    status: &Value,
    messages: &Value,
    last_message_id: Option<&str>,
    turn_id: Option<&str>,
) -> Result<Option<WorkflowCompletion>, String> {
    if let Some(failure) = status.get("failure").filter(|failure| !failure.is_null()) {
        return Err(failure
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| failure.to_string()));
    }
    let state = status["status"].as_str().unwrap_or_default();
    if matches!(state, "failed" | "error" | "systemError") {
        return Err(format!("child session reported {state}"));
    }
    if !(matches!(state, "completed" | "finished")
        || state == "idle" && status["event"] == "completed")
    {
        return Ok(None);
    }
    let list = messages["page"]["messages"]
        .as_array()
        .or_else(|| messages["messages"].as_array());
    let Some(list) = list else {
        return Ok(None);
    };
    let Some(last_user_index) = list
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, message)| (message["role"] == "user").then_some(index))
    else {
        if messages["page"]["complete"] == false || messages["complete"] == false {
            return Err(
                "completed child turn has no user prompt in the incomplete message page".into(),
            );
        }
        return Ok(None);
    };
    let Some(message) = list.iter().skip(last_user_index + 1).rev().find(|message| {
        message["role"] != "assistant"
            || message["text"]
                .as_str()
                .is_some_and(|text| !text.trim().is_empty())
    }) else {
        return Ok(None);
    };
    let text = message["text"].as_str().unwrap_or_default().trim();
    if let Some(turn_id) = turn_id
        && let Some(message_turn) = message["turn_id"]
            .as_str()
            .or_else(|| message["turnId"].as_str())
        && message_turn != turn_id
    {
        return Ok(None);
    }
    if message["role"] != "assistant"
        || matches!(
            message["phase"].as_str(),
            Some("commentary" | "partial_answer")
        )
        || message["partial"] == true
        || (message.get("partial").is_some() && message["phase"] != "stop")
        || message["delivery"] == "async"
        || message["questions"]
            .as_array()
            .is_some_and(|questions| !questions.is_empty())
        || is_question(text)
    {
        return Ok(None);
    }
    let id = ["id", "message_id", "messageId", "nativeMessageId"]
        .iter()
        .find_map(|key| message[*key].as_str());
    Ok(id.and_then(|id| take_unseen_completion(last_message_id, id, Some(text.to_owned()))))
}

fn remote_last_assistant(messages: &Value) -> Option<&str> {
    messages["page"]["messages"]
        .as_array()
        .or_else(|| messages["messages"].as_array())?
        .iter()
        .rev()
        .find_map(|message| {
            (message["role"] == "assistant")
                .then(|| message["text"].as_str())
                .flatten()
        })
}

/// A delivery whose outcome is still being confirmed, or whose key was
/// already used, may have reached the child: treat it as sent and read the
/// answer, instead of prompting the child again with the same request.
fn delivery_may_have_landed(result: &CallToolResult) -> bool {
    result.structured_content.as_ref().is_some_and(|content| {
        content["effect"] == "unknown"
            || matches!(
                content["code"].as_str(),
                Some("outcome_unknown" | "idempotency_conflict")
            )
    })
}

fn native_delivery_id(result: &CallToolResult) -> Option<&str> {
    result.structured_content.as_ref()?["native_receipt_id"]
        .as_str()
        .filter(|id| !id.is_empty() && !id.starts_with("queued:"))
}

fn delivery_requires_receipt(result: &CallToolResult) -> bool {
    delivery_may_have_landed(result)
        || result
            .structured_content
            .as_ref()
            .is_some_and(|content| !content["_herder_delivery_task"].is_null())
}

const RETRY_CAP_MS: u64 = 300_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum AskError {
    Transient,
    Quota,
    Permanent,
}

fn has_status(error: &str, status: &str) -> bool {
    error
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|part| part == status)
}

fn session_is_gone(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    [
        "thread not found",
        "thread is archived",
        "thread archived",
        "session not found",
    ]
    .iter()
    .any(|marker| error.contains(marker))
}

fn classify(error: &str) -> AskError {
    let error = error.to_ascii_lowercase();
    let contains = |markers: &[&str]| markers.iter().any(|marker| error.contains(marker));
    if error.starts_with("code: model_catalog_unavailable") {
        AskError::Transient
    } else if error.starts_with("code: unsupported_model") {
        AskError::Permanent
    } else if error.trim() == "quota"
        || contains(&[
            "quota exhausted",
            "quota_exhausted",
            "insufficient_quota",
            "usage limit",
            "usage_limit",
            "usagelimit",
            "plan window",
        ])
    {
        AskError::Quota
    } else if contains(&[
        "invalid_request",
        "invalid request",
        "empty prompt",
        "unauthorized",
        "forbidden",
        "auth refused",
        "authentication",
        "model not found",
        "model_not_found",
        "schema_mismatch",
        "schema of the request",
        "request schema",
        "wall clock",
    ]) || has_status(&error, "401")
        || has_status(&error, "403")
    {
        AskError::Permanent
    } else if session_is_gone(&error)
        || contains(&[
            "rate limit",
            "rate_limit",
            "overload",
            "at capacity",
            "network",
            "connection reset",
            "connection refused",
            "connection closed",
            "broken pipe",
            "unexpected eof",
            "timed out",
            "timeout",
            "model_capacity",
            "provider_unreachable",
            "codex turn reported an error",
            "thread not found",
            "thread is archived",
            "child session reported failed",
            "child session reported error",
            "child session reported systemerror",
        ])
        || has_status(&error, "429")
        || error
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter_map(|part| part.parse::<u16>().ok())
            .any(|code| (500..600).contains(&code))
    {
        AskError::Transient
    } else {
        AskError::Permanent
    }
}

fn quota_reset_ms(error: &str) -> Option<u64> {
    fn reset(value: &Value) -> Option<u64> {
        match value {
            Value::Object(fields) => {
                for key in [
                    "reset_at",
                    "resetAt",
                    "resets_at",
                    "resetsAt",
                    "reset_at_ms",
                    "resetAtMs",
                ] {
                    if let Some(value) = fields.get(key) {
                        let time = value.as_u64().or_else(|| value.as_str()?.parse().ok());
                        if let Some(time) = time {
                            return Some(
                                if !key.ends_with("Ms")
                                    && !key.ends_with("_ms")
                                    && time < 100_000_000_000
                                {
                                    time.saturating_mul(1000)
                                } else {
                                    time
                                },
                            );
                        }
                        if let Some(time) = value
                            .as_str()
                            .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
                        {
                            return time.timestamp_millis().try_into().ok();
                        }
                    }
                }
                fields.values().find_map(reset)
            }
            Value::Array(values) => values.iter().find_map(reset),
            _ => None,
        }
    }
    error
        .find('{')
        .and_then(|start| serde_json::from_str(&error[start..]).ok())
        .as_ref()
        .and_then(reset)
        .or_else(|| {
            let (_, after) = error.split_once("reset")?;
            after.split_whitespace().find_map(|part| {
                let timestamp =
                    part.trim_matches(|c: char| matches!(c, ',' | ';' | ')' | '"' | '\''));
                chrono::DateTime::parse_from_rfc3339(timestamp)
                    .ok()?
                    .timestamp_millis()
                    .try_into()
                    .ok()
            })
        })
}

fn retry_at(
    call: &PendingCall,
    class: AskError,
    error: &str,
    now: u64,
    entropy: &str,
) -> Option<u64> {
    let attempt = call.args["attempt"].as_u64().unwrap_or(1);
    match class {
        AskError::Quota if call.args["has_fallback"] != true => Some(
            quota_reset_ms(error)
                .filter(|time| *time > now)
                .unwrap_or_else(|| now.saturating_add(RETRY_CAP_MS)),
        ),
        AskError::Transient
            if call.args["retries"]
                .as_u64()
                .is_none_or(|cap| attempt <= cap) =>
        {
            let base = call.args["backoff_ms"].as_u64().unwrap_or(10_000);
            let ceiling = base
                .saturating_mul(1 << attempt.saturating_sub(1).min(30))
                .min(RETRY_CAP_MS);
            let random = u64::from_str_radix(
                &digest(format!("{entropy}:{}:{now}", call.key).as_bytes())[..16],
                16,
            )
            .unwrap_or(0);
            // Each recorded failure chooses once. The durable deadline is replayed with the journal.
            let jitter = random % (ceiling + 1);
            Some(now.saturating_add(jitter))
        }
        _ => None,
    }
}

type SlotKey = (String, String);

#[derive(Default)]
struct ModelSlots {
    limits: BTreeMap<SlotKey, usize>,
}

impl ModelSlots {
    fn maximum() -> usize {
        std::env::var("AGENT_HERDER_WORKFLOW_MODEL_SLOTS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|limit| *limit > 0)
            .unwrap_or(8)
    }

    fn feedback(&mut self, key: SlotKey, max: usize, throttled: bool) {
        let limit = self.limits.entry(key).or_insert(max);
        *limit = if throttled {
            (*limit / 2).max(1)
        } else {
            limit.saturating_add(1).min(max)
        };
    }
}

fn slot_key(call: &PendingCall, host: &WorkflowHost) -> SlotKey {
    (
        call.args["instance"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(&host.instance_ref)
            .to_owned(),
        call.args["model"].as_str().unwrap_or_default().to_owned(),
    )
}

fn wall_timeout(call: &PendingCall, dispatch: &Value) -> Option<String> {
    let max = call.args["max_ms"].as_u64()?;
    let started = dispatch["started_at"]
        .as_u64()
        .or_else(|| dispatch["dispatched_at"].as_u64())?;
    (unix_ms() >= started.saturating_add(max))
        .then(|| format!("wall clock limit: ask reached {max} ms"))
}

fn idle_delivery_pending(dispatch: &Value) -> bool {
    // Older runs marked the probe without recording its deterministic request key.
    dispatch["idle_probe"] == true
        && dispatch
            .get("idle_delivery_key")
            .is_none_or(Value::is_string)
}

fn delivery_receipt_deadline(call: &PendingCall, dispatch: &Value) -> Option<u64> {
    // A correction may already have opened T2. Keep its slot until we can
    // reconcile the exact turn and, on expiry, stop it before releasing it.
    if dispatch["schema_attempts"].as_u64().unwrap_or(0) > 0 {
        return None;
    }
    let dispatched = dispatch["dispatched_at"].as_u64()?;
    let deadline = dispatched.saturating_add(call.args["timeout_ms"].as_u64().unwrap_or(30_000));
    let started = dispatch["started_at"].as_u64().unwrap_or(dispatched);
    Some(
        call.args["max_ms"]
            .as_u64()
            .map_or(deadline, |max| deadline.min(started.saturating_add(max))),
    )
}

fn ask_timeout(call: &PendingCall, dispatch: &Value) -> Option<String> {
    if let Some(error) = wall_timeout(call, dispatch) {
        return Some(error);
    }
    let now = unix_ms();
    let idle = call.args["timeout_ms"].as_u64()?;
    let activity = dispatch["last_activity_at"]
        .as_u64()
        .or_else(|| dispatch["dispatched_at"].as_u64())?;
    (now >= activity.saturating_add(idle))
        .then(|| format!("idle timeout: no child activity for {idle} ms"))
}

fn is_question(text: &str) -> bool {
    text.trim_end().ends_with('?')
}

/// Inspect the exact, latest native turn and retain its item stream as the idle cursor.
pub fn codex_ask_observation(
    thread: &Value,
    turn_id: Option<&str>,
    last_message_id: Option<&str>,
) -> AskObservation {
    let Some(turn) = thread["turns"].as_array().and_then(|turns| turns.last()) else {
        return AskObservation::default();
    };
    if turn_id.is_some_and(|id| turn["id"] != id) {
        return AskObservation::default();
    }
    let items = turn["items"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let tail = items
        .iter()
        .rev()
        .find(|item| !matches!(item["type"].as_str(), Some("reasoning" | "plan")));
    let outcome = match turn["status"].as_str() {
        Some("failed") => {
            let error = &turn["error"];
            let mut safe = crate::application::provider_failure::describe(error);
            // The generic failure projection calls every 429 quota. The workflow
            // requires explicit exhaustion evidence before leaving the route.
            safe.as_object_mut()
                .expect("provider failure is an object")
                .remove("cause");
            if let Some(reset) = quota_reset_ms(&error.to_string()) {
                safe["reset_at_ms"] = json!(reset);
            }
            Err(format!("Codex turn reported an error: {safe}"))
        }
        Some("interrupted") => Err("child turn was interrupted".into()),
        Some("completed") => Ok(tail.and_then(|item| {
            if item["type"] != "agentMessage"
                || !matches!(item["phase"].as_str(), Some("final_answer") | None)
                || item["delivery"] == "async"
                || item["questions"]
                    .as_array()
                    .is_some_and(|questions| !questions.is_empty())
            {
                return None;
            }
            let text = item["text"].as_str()?.trim();
            if text.is_empty() || is_question(text) {
                return None;
            }
            take_unseen_completion(last_message_id, item["id"].as_str()?, Some(text.to_owned()))
        })),
        _ => Ok(None),
    };
    AskObservation {
        activity: Some(digest(turn.to_string().as_bytes())),
        terminal_turn: matches!(
            turn["status"].as_str(),
            Some("completed" | "failed" | "interrupted")
        ),
        last_assistant: items.iter().rev().find_map(|item| {
            (item["type"] == "agentMessage")
                .then(|| item["text"].as_str())
                .flatten()
                .map(str::to_owned)
        }),
        outcome,
        read_error: None,
    }
}

fn normalize_workflow_args(args: Value) -> Value {
    match args {
        Value::String(raw) => serde_json::from_str::<Value>(&raw)
            .ok()
            .filter(Value::is_object)
            .unwrap_or(Value::String(raw)),
        args => args,
    }
}

fn poll_matches(job: &JobRecord, key: &str, expected: &Value) -> bool {
    job.state == JobState::Waiting
        && job.result.as_ref().is_some_and(|result| {
            result["pending"]
                .as_array()
                .is_some_and(|pending| pending.iter().any(|entry| entry["key"] == key))
                && result["dispatch"][key]["native_session_id"] == expected["native_session_id"]
                && result["dispatch"][key]["session_ref"] == expected["session_ref"]
                && result["journal"].get(key).is_none()
        })
}
fn child_title(workflow: &str, phase: Option<&str>, prompt: &str) -> String {
    let tail = phase
        .filter(|phase| !phase.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            prompt
                .lines()
                .next()
                .unwrap_or_default()
                .split(|c: char| !c.is_alphanumeric())
                .filter(|word| !word.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        });
    let tail = if tail.chars().count() > 40 {
        let shortened: String = tail.chars().take(40).collect();
        shortened
            .rsplit_once(' ')
            .map_or(shortened.clone(), |(words, _)| words.to_owned())
    } else {
        tail
    };
    let workflow = workflow.replace("job-", "");
    let room = 60usize.saturating_sub(tail.chars().count() + 3);
    let head: String = workflow.chars().take(room).collect();
    format!("{} · {}", head.trim_end(), tail.trim()).replace("job-", "")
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
    /// The owner application the sandbox reads herder through; set by `attach_reads`.
    pub reads: OnceLock<Arc<dyn ApplicationPort>>,
}

impl WorkflowApplication {
    pub async fn call_jobs(
        &self,
        identity: &ConnectionIdentity,
        request: catalog::Request,
    ) -> Option<CallToolResult> {
        self.jobs.call(identity, request).await
    }

    fn child_session_title(&self, id: &str, args: &Value) -> String {
        let job = self.jobs.get(id).ok().flatten();
        let workflow = job
            .as_ref()
            .and_then(|job| {
                job.metadata
                    .as_ref()
                    .and_then(|metadata| metadata["workflow_name"].as_str())
                    .or_else(|| job.request_key.split(':').next())
            })
            .unwrap_or("workflow");
        let phase = job
            .as_ref()
            .and_then(|job| job.metadata.as_ref())
            .and_then(|metadata| metadata["events"].as_array())
            .and_then(|events| events.iter().rev().find(|event| event["kind"] == "phase"))
            .and_then(|event| event["value"].as_str());
        child_title(workflow, phase, args["prompt"].as_str().unwrap_or_default())
    }
    /// Let `herder()` reads run through the owner's own application under the host identity.
    pub fn attach_reads(&self, reads: Arc<dyn ApplicationPort>) -> bool {
        self.host
            .as_ref()
            .is_some_and(|host| host.reads.set(reads).is_ok())
    }

    pub fn workflow_jobs_path(database: &Path) -> std::path::PathBuf {
        database.with_extension("workflow-jobs.json")
    }

    /// Both the workflow engine and the owner's wait tools open this store.
    pub fn open_jobs(database: &Path) -> io::Result<JobRegistry> {
        JobRegistry::open_with_queued(Self::workflow_jobs_path(database), signed_finding)
    }

    pub fn read_job(database: &Path, id: &str) -> io::Result<Option<JobRecord>> {
        JobRegistry::read_job(&Self::workflow_jobs_path(database), id)
    }

    pub fn job_owner(job: &JobRecord) -> Option<&str> {
        job.metadata.as_ref()?.get("owner_instance_id")?.as_str()
    }

    pub fn open(database: &Path) -> io::Result<Self> {
        Self::open_with_jobs(database, Arc::new(Self::open_jobs(database)?))
    }

    pub fn open_with_jobs(database: &Path, jobs: Arc<JobRegistry>) -> io::Result<Self> {
        let workflows = WorkflowRepository::open(database.with_extension("workflows.json"))?;
        let blocks = BlockRepository::open(database.with_extension("blocks.json"))?;
        Ok(Self {
            workflows,
            blocks,
            jobs,
            host: None,
            owns_legacy_jobs: true,
            inflight: Arc::new(Mutex::new(BTreeMap::new())),
            aborts: Arc::new(Mutex::new(BTreeMap::new())),
            slots: Arc::new(Mutex::new(ModelSlots::default())),
            #[cfg(test)]
            immediate_test_effect: None,
            #[cfg(test)]
            immediate_test_write: None,
            resource_transport: None,
            #[cfg(target_os = "linux")]
            isolated_repair: coderabbit::OwnerRepair::configured()?.map(Arc::new),
        })
    }

    pub fn with_host(mut self, host: WorkflowHost) -> Self {
        self.host = Some(Arc::new(host));
        self
    }
    pub fn with_resource_transport(
        mut self,
        transport: Arc<dyn WorkflowResourceTransport>,
    ) -> Self {
        self.resource_transport = Some(transport);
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

    pub fn with_legacy_jobs(mut self, owns_legacy_jobs: bool) -> Self {
        self.owns_legacy_jobs = owns_legacy_jobs;
        self
    }

    fn owns_job(&self, job: &JobRecord) -> bool {
        match Self::job_owner(job) {
            Some(owner) => self
                .host
                .as_ref()
                .is_some_and(|host| host.instance_ref == owner),
            None => self.owns_legacy_jobs,
        }
    }

    fn clone_for_task(&self) -> Arc<Self> {
        Arc::new(Self {
            workflows: self.workflows.clone(),
            blocks: self.blocks.clone(),
            jobs: Arc::clone(&self.jobs),
            host: self.host.clone(),
            owns_legacy_jobs: self.owns_legacy_jobs,
            inflight: Arc::clone(&self.inflight),
            aborts: Arc::clone(&self.aborts),
            slots: Arc::clone(&self.slots),
            #[cfg(test)]
            immediate_test_effect: self.immediate_test_effect.clone(),
            #[cfg(test)]
            immediate_test_write: self.immediate_test_write.clone(),
            resource_transport: self.resource_transport.clone(),
            #[cfg(target_os = "linux")]
            isolated_repair: self.isolated_repair.clone(),
        })
    }

    #[cfg(test)]
    fn start_run(
        &self,
        name: String,
        source: String,
        args: Value,
    ) -> Result<JobRecord, &'static str> {
        self.start_run_with_limit(name, source, args, None)
    }
    #[cfg(test)]
    fn start_run_with_limit(
        &self,
        name: String,
        source: String,
        args: Value,
        cpu_limit: Option<u64>,
    ) -> Result<JobRecord, &'static str> {
        self.start_run_with_request_key(name, source, args, cpu_limit, None)
    }
    fn start_run_with_request_key(
        &self,
        name: String,
        source: String,
        args: Value,
        cpu_limit: Option<u64>,
        manual_key: Option<String>,
    ) -> Result<JobRecord, &'static str> {
        self.admit_workflow_run(name, source, args, cpu_limit, manual_key, None)
    }

    fn start_selected_workflow(
        &self, selected: WorkflowDefinition, args: Value, cpu_limit: Option<u64>, manual_key: Option<String>, webhook: bool,
    ) -> Result<JobRecord, &'static str> {
        let _guard = self.workflows.lock.lock().map_err(|_| "workflow_store_unavailable")?;
        let _file_guard = self.workflows.lock_file().map_err(|_| "workflow_store_unavailable")?;
        let current = self.workflows.get(&selected.name).map_err(|_| "workflow_store_unavailable")?;
        if current.is_none_or(|current| current.revision != selected.revision || current.source != selected.source) {
            return Err("workflow_revision_conflict");
        }
        if webhook && !self.workflows.list_automations(Some(&selected.name))
            .map_err(|_| "workflow_store_unavailable")?.iter().any(|automation| {
                automation.enabled && automation.trigger.webhook.as_ref().is_some_and(|trigger| webhook_matches(trigger, &args))
            }) {
            return Err("workflow_webhook_disabled");
        }
        self.start_run_with_request_key(selected.name, selected.source, args, cpu_limit, manual_key)
    }

    fn admit_workflow_run(
        &self,
        name: String,
        source: String,
        args: Value,
        cpu_limit: Option<u64>,
        manual_key: Option<String>,
        cron: Option<&CronOccurrence>,
    ) -> Result<JobRecord, &'static str> {
        if manual_key.as_ref().is_some_and(|key| key.is_empty() || key.len() > 200) { return Err("workflow_request_key_invalid"); }
        // Keep retries compatible with runs admitted before string arguments were normalized.
        let args_key = format!(
            "{}{}",
            digest(args.to_string().as_bytes()),
            cpu_limit.map(|n| format!(":cpu:{n}")).unwrap_or_default()
        );
        let derived_key = cron.map_or_else(
            || format!("{name}:default:{args_key}"),
            |occurrence| occurrence.request_key(&name),
        );
        let request_key = manual_key.as_ref().map_or(derived_key, |key| format!("{name}:manual:{}", digest(key.as_bytes())));
        let mut args = normalize_workflow_args(args);
        if name == "coderabbit-fix"
            && let Some(args) = args.as_object_mut()
        {
            args.remove("comment_id");
        }
        let normalized_digest = digest(args.to_string().as_bytes());
        let blocks = self
            .blocks
            .list()
            .map_err(|_| "workflow_store_unavailable")?;
        let definition_revision = if let Some(cron) = cron {
            cron.definition_revision
        } else {
            self.workflows
                .get(&name)
                .map_err(|_| "workflow_store_unavailable")?
                .filter(|definition| definition.source == source)
                .map_or(0, |definition| definition.revision)
        };
        let source = compile_workflow(&compose_source(&blocks, &source))
            .map_err(|_| "workflow_compile_failed")?;
        if cron.is_none() && manual_key.is_none() {
            let jobs = self.jobs.list().map_err(|_| "workflow_store_unavailable")?;
            if let Some(job) = jobs
                .iter()
                .find(|job| job.kind == "workflow" && job.request_key == request_key)
            {
                return Ok(job.clone());
            }
            let legacy_raw_key = format!("{name}:{args_key}");
            let legacy_manual = jobs.iter().filter(|job| {
                job.kind == "workflow" && !job.metadata.as_ref().is_some_and(|metadata| {
                    metadata["cron_automation_revision"].is_u64()
                })
            });
            if let Some(job) = legacy_manual.clone().find(|job| job.request_key == legacy_raw_key) {
                return Ok(job.clone());
            }
            if cpu_limit.is_none() {
                let normalized_key = format!("{name}:default:{normalized_digest}");
                let legacy_normalized_key = format!("{name}:{normalized_digest}");
                if let Some(job) = jobs.iter().find(|job| job.kind == "workflow" && job.request_key == normalized_key)
                    .or_else(|| legacy_manual.clone().find(|job| job.request_key == legacy_normalized_key))
                {
                    return Ok(job.clone());
                }
            }
        }
        let mut metadata = json!({
            "args": args,
            "source": source,
            "workflow": name,
            "workflow_name": name,
            "definition_revision": definition_revision,
            "stable_ask_keys": true,
            "requested_cpu_limit_ms": cpu_limit,
            "cpu_limit_ms": cpu_limit,
            "cpu_ms": 0
        });
        if let Some(cron) = cron {
            metadata["cron_automation_revision"] = json!(cron.automation_revision);
        }
        if let Some(host) = &self.host {
            metadata["owner_instance_id"] = json!(host.instance_ref);
        }
        if name == "coderabbit-fix"
            && let Some(identity) = worktree_identity(&args["worktree"])
        {
            metadata["worktree_identity"] = json!(identity);
        }
        let (job, created) = self
            .jobs
            .admit(
                "workflow",
                request_key,
                None,
                Some(metadata.clone()),
                |job| name == "coderabbit-fix" && repair_conflicts(job, &metadata, false),
            )
            .map_err(|error| match error.kind() {
                io::ErrorKind::WouldBlock => "coderabbit_pr_busy",
                _ => "workflow_store_unavailable",
            })?;
        // A retry returns the admitted run as it is: replaying it would repeat its effects.
        if !created {
            if manual_key.is_some() && job.metadata.as_ref().is_none_or(|existing| {
                let requested = existing.get("requested_cpu_limit_ms").unwrap_or(&existing["cpu_limit_ms"]);
                existing["args"] != metadata["args"] || requested != &metadata["requested_cpu_limit_ms"]
            }) {
                return Err("workflow_request_key_conflict");
            }
            return Ok(job);
        }
        let id = job.id.clone();
        self.spawn_advance(id, source, Journal::new());
        Ok(job)
    }

    #[cfg(target_os = "linux")]
    fn admit_finding(
        &self,
        repo: u64,
        comment: u64,
        delivery: String,
        args: Value,
    ) -> Result<JobRecord, &'static str> {
        let repair = self
            .isolated_repair
            .as_ref()
            .ok_or("coderabbit_isolated_repair_disabled")?;
        let request_key = format!("coderabbit-fix:github:{repo}:{comment}");
        // A redelivery of an admitted finding gets its original receipt, even
        // if the separately pinned head or policy has since changed.
        if let Some(job) = self
            .jobs
            .list()
            .map_err(|_| "workflow_store_unavailable")?
            .into_iter()
            .find(|job| job.kind == "workflow" && job.request_key == request_key)
        {
            return Ok(job);
        }
        let policy = repair
            .pin(&args)
            .map_err(|_| "coderabbit_owner_policy_mismatch")?;
        let identity =
            worktree_identity(&args["worktree"]).ok_or("coderabbit_snapshot_unavailable")?;
        let mut metadata = json!({
            "args":args, "worktree_identity":identity, "isolated_policy":policy,
            "github":{"repository_id":repo,"comment_id":comment,"delivery":delivery},
        });
        if let Some(host) = &self.host {
            metadata["owner_instance_id"] = json!(host.instance_ref);
        }
        self.jobs
            .admit("workflow", request_key, None, Some(metadata), |job| {
                let existing = job.metadata.as_ref().unwrap_or(&Value::Null);
                existing["github"]["repository_id"].as_u64() == Some(repo)
                    && existing["github"]["delivery"].as_str() == Some(&delivery)
            })
            .map(|(job, _)| job)
            .map_err(|error| match error.kind() {
                io::ErrorKind::WouldBlock => "coderabbit_delivery_conflict",
                _ => "workflow_store_unavailable",
            })
    }

    fn trigger_event(&self, event: &Value) -> Result<Vec<JobRecord>, &'static str> {
        self.workflows
            .webhook_workflows(event)
            .map_err(|_| "workflow_store_unavailable")?
            .into_iter()
            .try_fold(Vec::new(), |mut runs, workflow| {
                if workflow.name != "coderabbit-fix" {
                    match self.start_selected_workflow(workflow, event.clone(), None, None, true) {
                        Ok(run) => runs.push(run),
                        Err("workflow_webhook_disabled") => {},
                        Err(error) => return Err(error),
                    }
                }
                Ok(runs)
            })
    }

    fn tick_finding(&self, job: &JobRecord, jobs: &[JobRecord]) {
        let metadata = job.metadata.as_ref().unwrap_or(&Value::Null);
        if job.state == JobState::Cancelling {
            // An authorized publication in flight must settle before releasing its scope.
            if !publication_pending(job) {
                self.cancel(&job.id);
            }
            return;
        }
        if job.state != JobState::Queued {
            return;
        }
        let earlier_stop = |peer: &JobRecord| {
            peer.state == JobState::Cancelled
                && peer.updated_at_ms >= job.created_at_ms
                && !unstarted_finding(peer)
                && same_repair_scope(peer, metadata)
        };
        if jobs.iter().any(earlier_stop) {
            self.cancel(&job.id);
            return;
        }
        if !metadata["isolated_policy"].is_string() {
            self.finish_finding(
                &job.id,
                Err("legacy signed CodeRabbit job cannot be replayed".into()),
            );
            return;
        }
        #[cfg(target_os = "linux")]
        if let Some(repair) = &self.isolated_repair {
            let claimed = self.jobs.claim_queued(
                &job.id,
                |peer| earlier_stop(peer) || repair_conflicts(peer, metadata, true),
                |job| {
                    if let Some(metadata) = job.metadata.as_mut() {
                        metadata["native_repair_started"] = json!(true);
                    }
                    job.status_message = Some("isolated repair running".into());
                },
            );
            if matches!(claimed, Ok(true)) {
                let app = self.clone_for_task();
                let repair = Arc::clone(repair);
                let id = job.id.clone();
                let metadata = metadata.clone();
                tokio::spawn(async move {
                    let result = repair
                        .execute(&app.jobs, &id, &metadata)
                        .await
                        .map_err(|error| error.to_string());
                    app.finish_finding(&id, result);
                });
            }
        }
    }

    fn finish_finding(&self, id: &str, result: Result<Value, String>) {
        if self
            .jobs
            .update(id, |job| Self::apply_finding_result(job, &result))
            .is_ok()
        {
            return;
        }
        let jobs = Arc::clone(&self.jobs);
        let id = id.to_owned();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                if jobs
                    .update(&id, |job| Self::apply_finding_result(job, &result))
                    .is_ok()
                {
                    return;
                }
            }
        });
    }

    fn apply_finding_result(job: &mut JobRecord, result: &Result<Value, String>) {
        let stopped = job.state == JobState::Cancelling;
        let published = result
            .as_ref()
            .is_ok_and(|value| value["published"].is_object());
        if published && let Some(metadata) = job.metadata.as_mut().and_then(Value::as_object_mut) {
            metadata.remove("publication_pending");
        }
        let uncertain = publication_pending(job);
        job.state = match (&result, stopped) {
            (_, true) => JobState::Cancelled,
            (Ok(_), false) => JobState::Completed,
            (Err(_), false) => JobState::Failed,
        };
        job.status_message = Some(
            if uncertain {
                "publication requires reconciliation"
            } else if stopped {
                "workflow cancelled"
            } else {
                "isolated repair finished"
            }
            .into(),
        );
        match result {
            Ok(value) if !stopped || published => job.result = Some(value.clone()),
            Err(error) => job.error = Some(error.clone()),
            _ => {}
        }
    }

    fn tick(&self) {
        self.tick_cron_automations();
        let jobs = match self.jobs.list() {
            Ok(jobs) => jobs,
            Err(_) => return,
        };
        let mut occupied = BTreeMap::<SlotKey, usize>::new();
        for dispatch in jobs
            .iter()
            .filter(|job| self.owns_job(job))
            .filter(|job| {
                matches!(
                    job.state,
                    JobState::Waiting
                        | JobState::Queued
                        | JobState::Interrupted
                        | JobState::Running
                )
            })
            .filter_map(|job| job.result.as_ref()?.get("dispatch")?.as_object())
            .flat_map(|dispatch| dispatch.values())
        {
            if let Ok(key) = serde_json::from_value::<SlotKey>(dispatch["slot"].clone()) {
                *occupied.entry(key).or_default() += 1;
            }
        }
        for job in jobs.iter().filter(|job| self.owns_job(job)) {
            if signed_finding(job) && !job.state.terminal() {
                self.tick_finding(job, &jobs);
                continue;
            }
            if job.state == JobState::Cancelling {
                self.cancel(&job.id);
                continue;
            }
            if job.kind == "workflow" && job.state == JobState::Queued && job.result.is_none()
                && let Some(source) = job.metadata.as_ref().and_then(|metadata| metadata["source"].as_str())
            {
                self.spawn_advance(job.id.clone(), source.to_owned(), Journal::new());
                continue;
            }
            if !matches!(job.state, JobState::Waiting | JobState::Interrupted) {
                if job.state.terminal()
                    && let Some((worker, key)) = repair_worker(job)
                    && let Some(host) = &self.host
                    && host
                        .reader
                        .mutation_finished(worker, &format!("{}:{key}", job.id))
                {
                    self.confirm_repair_worker(&job.id, key);
                }
                continue;
            }
            // A signed effect is never resumed through a saved guest journal.
            if signed_finding(job) {
                continue;
            }
            if job.state == JobState::Interrupted && self.jobs.resume_interrupted(&job.id).is_err()
            {
                eprintln!("[workflow {}] failed to resume interrupted job", job.id);
                continue;
            }
            let Some(result) = job.result.as_ref() else {
                if let Some(source) = job.metadata.as_ref().and_then(|metadata| metadata["source"].as_str()) {
                    self.spawn_advance(job.id.clone(), source.to_owned(), Journal::new());
                    continue;
                }
                let _ = self.jobs.update(&job.id, |job| {
                    if job.state == JobState::Waiting && job.result.is_none() {
                        job.state = JobState::Failed;
                        job.error = Some("workflow_snapshot_missing".into());
                        job.status_message = Some("workflow failed".into());
                    }
                });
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
            if pending.iter().any(|call| {
                matches!(call.kind.as_str(), "state.set" | "state.delete")
                    || (matches!(call.kind.as_str(), "http" | "browser")
                        && result["dispatch"][&call.key]["immediate_intent"] == true)
            }) {
                self.spawn_advance(job.id.clone(), source.to_owned(), journal);
                continue;
            }
            if let Some(call) = pending.iter().find(|call| {
                call.kind == "wait"
                    && call.args["kind"] == "mcpResource"
                    && !journal.contains_key(&call.key)
                    && (self.resource_transport.is_none()
                        || call.args["deadlineMs"]
                            .as_u64()
                            .is_some_and(|deadline| deadline <= unix_ms()))
            }) {
                let error = if call.args["deadlineMs"]
                    .as_u64()
                    .is_some_and(|deadline| deadline <= unix_ms())
                {
                    "resource wait deadline exceeded"
                } else {
                    "resource waits are disabled"
                };
                let mut next = None;
                let saved = self.jobs.update(&job.id, |job| {
                    if job.state == JobState::Waiting
                        && let Some(result) = job.result.as_mut()
                        && let Ok(mut current) = serde_json::from_value::<Journal>(result["journal"].clone())
                        && !current.contains_key(&call.key)
                    {
                        current.insert(
                            call.key.clone(),
                            JournalValue::Err { ok: false, error: error.into() },
                        );
                        result["journal"] = json!(current);
                        next = Some(current);
                    }
                });
                if saved.is_ok()
                    && let Some(next) = next
                {
                    self.spawn_advance(job.id.clone(), source.to_owned(), next);
                }
                continue;
            }
            if pending.iter().any(|call| {
                call.kind == "wait"
                    && call.args["kind"] == "mcpResource"
                    && journal.contains_key(&call.key)
            }) {
                self.spawn_advance(job.id.clone(), source.to_owned(), journal);
                continue;
            }
            for call in pending
                .iter()
                .filter(|call| call.kind == "wait" && call.args["kind"] == "mcpResource")
            {
                self.arm_resource(&job.id, source, call);
            }
            for call in pending.iter().filter(|call| call.kind == "agent.ask") {
                if call.args["harness"] == "deepseek"
                    && (call.args["options"]["tools"].is_array()
                        || !call.args["options"]["finalSchema"].is_null())
                {
                    let Some(host) = self.host.as_ref() else {
                        continue;
                    };
                    let key = slot_key(call, host);
                    let slot = json!(key);
                    let held = result["dispatch"][&call.key]["slot"] == slot;
                    if !held {
                        let limit = self
                            .slots
                            .lock()
                            .expect("workflow slots are not poisoned")
                            .limits
                            .get(&key)
                            .copied()
                            .unwrap_or_else(ModelSlots::maximum);
                        let used = occupied.entry(key).or_default();
                        if *used >= limit || !self.record_dispatch_attempt(&job.id, call, slot) {
                            continue;
                        }
                        *used += 1;
                    }
                    self.drive_deepseek_once(&job.id, source, &journal, &pending, call);
                    continue;
                }
                let reserved_worker = repair_worker(job)
                    .filter(|(_, key)| *key == call.key)
                    .map(|(worker, _)| worker);
                let fresh;
                let mut dispatch = &result["dispatch"][&call.key];
                if let Some(error) = wall_timeout(call, dispatch) {
                    {
                        let inflight = self
                            .inflight
                            .lock()
                            .expect("workflow dispatch state is not poisoned");
                        if inflight.contains_key(&format!("poll:{}:{}", job.id, call.key)) {
                            continue;
                        }
                        // The completed poll may have replaced T1 with a correction turn.
                        fresh = self
                            .jobs
                            .get(&job.id)
                            .ok()
                            .flatten()
                            .filter(|job| job.state == JobState::Waiting)
                            .and_then(|job| job.result);
                    }
                    let Some(current) = &fresh else { continue };
                    if !current["pending"]
                        .as_array()
                        .is_some_and(|pending| pending.iter().any(|entry| entry["key"] == call.key))
                    {
                        continue;
                    }
                    dispatch = &current["dispatch"][&call.key];
                    if dispatch["dispatched"] != true || dispatch["terminal_turn"] == true {
                        if !self
                            .inflight
                            .lock()
                            .expect("workflow dispatch state is not poisoned")
                            .contains_key(&format!("{}:{}", job.id, call.key))
                        {
                            self.fail_ask(&job.id, source, &journal, call, &error);
                        }
                        continue;
                    }
                    if dispatch["awaiting_receipt"] != true {
                        self.stop_expired_ask(&job.id, source, &journal, call, dispatch, error);
                    }
                }
                if dispatch["awaiting_receipt"] == true || idle_delivery_pending(dispatch) {
                    self.poll_delivery_receipt(&job.id, source, &journal, call, dispatch);
                }
                if dispatch["awaiting_receipt"] == true
                    || dispatch["read_retry_at"]
                        .as_u64()
                        .is_some_and(|next| next > unix_ms())
                {
                    continue;
                } else if dispatch["dispatched"] == true && dispatch["remote"] == true {
                    self.poll_remote(&job.id, source, &journal, call, dispatch);
                } else if dispatch["dispatched"] == true || reserved_worker.is_some() {
                    if self
                        .inflight
                        .lock()
                        .expect("workflow dispatch state is not poisoned")
                        .contains_key(&format!("{}:{}", job.id, call.key))
                    {
                        continue;
                    }
                    let Some(native_session_id) =
                        reserved_worker.or_else(|| dispatch["native_session_id"].as_str())
                    else {
                        continue;
                    };
                    self.poll_local(&job.id, source, &journal, call, dispatch, native_session_id);
                } else if let Some(host) = &self.host {
                    if dispatch["attempts"].as_u64().unwrap_or(0) >= 5 {
                        self.fail_ask_with_retry(
                            &job.id,
                            source,
                            &journal,
                            call,
                            "workflow dispatch attempt limit reached",
                            false,
                            None,
                        );
                        continue;
                    }
                    if dispatch["create_check_at"]
                        .as_u64()
                        .is_some_and(|next| next > unix_ms())
                        || dispatch["delivery_retry_at"]
                            .as_u64()
                            .is_some_and(|next| next > unix_ms())
                    {
                        continue;
                    }
                    let previous = call.args["continue_key"]
                        .as_str()
                        .map(|key| &result["dispatch"][key]);
                    if let Some(previous) = previous
                        && let Some(error) = wall_timeout(call, previous)
                    {
                        if previous["dispatched"] == true && previous["terminal_turn"] != true {
                            self.stop_expired_ask(&job.id, source, &journal, call, previous, error);
                        } else {
                            self.fail_ask(&job.id, source, &journal, call, &error);
                        }
                        continue;
                    }
                    if previous
                        .and_then(|dispatch| dispatch["next_at"].as_u64())
                        .is_some_and(|next| next > unix_ms())
                    {
                        continue;
                    }
                    let inflight_key = format!("{}:{}", job.id, call.key);
                    let mut inflight = self
                        .inflight
                        .lock()
                        .expect("workflow dispatch state is not poisoned");
                    if !inflight.contains_key(&inflight_key) {
                        let key = slot_key(call, host);
                        let limit = self
                            .slots
                            .lock()
                            .expect("workflow slots are not poisoned")
                            .limits
                            .get(&key)
                            .copied()
                            .unwrap_or_else(ModelSlots::maximum);
                        let slot = json!(key);
                        let already_held = dispatch["slot"] == slot
                            || previous.is_some_and(|prev| prev["slot"] == slot);
                        let used = occupied.entry(key).or_default();
                        if !already_held && *used >= limit {
                            if dispatch["queued_for_slot"] != true {
                                let _ = self.jobs.update(&job.id, |job| {
                                    if let Some(result) =
                                        job.result.as_mut().filter(|value| value.is_object())
                                    {
                                        result["dispatch"][&call.key]["queued_for_slot"] =
                                            json!(true);
                                    }
                                });
                            }
                            continue;
                        }
                        if !self.record_dispatch_attempt(&job.id, call, slot) {
                            continue;
                        }
                        *used += usize::from(!already_held);
                        inflight.insert(inflight_key.clone(), job.id.clone());
                        let application = self.clone_for_task();
                        let source = source.to_owned();
                        let journal = journal.clone();
                        let call = call.clone();
                        let host = Arc::clone(host);
                        let job_id = job.id.clone();
                        tokio::spawn(async move {
                            application
                                .dispatch_agent(job_id, source, journal, call, host)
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
                    call.kind == "sleep" || (call.kind == "wait" && call.args["kind"] == "timer")
                }) {
                    next.insert(
                        call.key.clone(),
                        JournalValue::Ok {
                            ok: true,
                            value: Value::Null,
                        },
                    );
                }
                self.spawn_advance(job.id.clone(), source.to_owned(), next);
            }
        }
    }

    fn tick_cron_automations(&self) {
        let due = match self.workflows.claim_due_cron(unix_ms()) {
            Ok(due) => due,
            Err(_) => return,
        };
        for occurrence in due {
            let _ = self.workflows.admit_cron(&occurrence, &self.jobs, |workflow| {
                self.admit_workflow_run(
                    workflow.name.clone(), workflow.source.clone(), occurrence.event(), None, None, Some(&occurrence),
                ).ok()
            });
        }
    }

    fn arm_resource(&self, id: &str, source: &str, call: &PendingCall) {
        let Some(transport) = self.resource_transport.clone() else {
            return;
        };
        let (Some(target), Some(uri)) = (call.args["target"].as_str(), call.args["uri"].as_str())
        else {
            return;
        };
        if target.is_empty() || uri.is_empty() {
            return;
        }
        let key = format!("resource:{id}:{}", call.key);
        {
            let mut inflight = self
                .inflight
                .lock()
                .expect("workflow dispatch state is not poisoned");
            if inflight.contains_key(&key) {
                return;
            }
            inflight.insert(key.clone(), id.to_owned());
        }
        let (id, source, target, uri, call_key) = (
            id.to_owned(),
            source.to_owned(),
            target.to_owned(),
            uri.to_owned(),
            call.key.clone(),
        );
        let app = self.clone_for_task();
        tokio::spawn(async move {
            let subscribed = tokio::select! {
                biased;
                _ = app.wait_resource_stopped(&id, &call_key) => None,
                result = transport.subscribe(&target, &uri) => Some(result),
            };
            if let Some(Ok(mut subscription)) = subscribed
                && !subscription.id.is_empty()
                && subscription
                    .accepted_uris
                    .iter()
                    .any(|accepted| accepted == &uri)
                && subscription
                    .accepted_uris
                    .iter()
                    .all(|accepted| accepted == &uri)
            {
                app.resource_status(&id, &call_key, "active");
                loop {
                    let outcome = tokio::select! {
                        biased;
                        _ = app.wait_resource_stopped(&id, &call_key) => None,
                        result = (subscription.read)() => Some(result),
                    };
                    match outcome {
                        Some(Ok(Some(value))) => {
                            let mut resume = None;
                            let persisted = app.jobs.update(&id, |job| {
                                if job.state != JobState::Waiting {
                                    return;
                                }
                                let Some(result) = job.result.as_mut() else {
                                    return;
                                };
                                if !result["pending"].as_array().is_some_and(|calls| {
                                    calls.iter().any(|call| call["key"] == call_key)
                                }) {
                                    return;
                                }
                                let Ok(mut journal) =
                                    serde_json::from_value::<Journal>(result["journal"].clone())
                                else {
                                    return;
                                };
                                if journal.contains_key(&call_key) {
                                    return;
                                }
                                journal.insert(
                                    call_key.clone(),
                                    JournalValue::Ok {
                                        ok: true,
                                        value: value.clone(),
                                    },
                                );
                                result["journal"] = json!(journal);
                                resume = Some(journal);
                            });
                            if persisted.is_ok()
                                && let Some(journal) = resume
                            {
                                app.spawn_advance(id.clone(), source.clone(), journal);
                            }
                            break;
                        }
                        Some(Ok(None)) => {}
                        _ => break,
                    }
                    tokio::select! {
                        biased;
                        _ = app.wait_resource_stopped(&id, &call_key) => break,
                        notification = subscription.notifications.recv() => {
                            if notification.is_none() { break; }
                            while subscription.notifications.try_recv().is_ok() {}
                        }
                    }
                }
            }
            app.inflight
                .lock()
                .expect("workflow dispatch state is not poisoned")
                .remove(&key);
            app.resource_status(&id, &call_key, "reconnecting");
        });
    }

    fn resource_status(&self, id: &str, key: &str, status: &str) {
        let _ = self.jobs.update(id, |job| {
            if job.state != JobState::Waiting {
                return;
            }
            if let Some(waits) = job
                .metadata
                .as_mut()
                .and_then(|m| m["armed_waits"].as_array_mut())
                && let Some(wait) = waits.iter_mut().find(|wait| wait["position"] == key)
            {
                wait["status"] = json!(status);
            }
        });
    }

    async fn wait_resource_stopped(&self, id: &str, position: &str) {
        loop {
            if !self.jobs.get(id).ok().flatten().is_some_and(|job| {
                job.state == JobState::Waiting
                    && job.result.is_some_and(|result| {
                        result["journal"].get(position).is_none()
                            && result["pending"].as_array().is_some_and(|calls| {
                                calls.iter().any(|call| call["key"] == position)
                            })
                    })
            }) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// Claim a suspended run for exactly one advancing task; later ticks leave it alone.
    fn spawn_advance(&self, id: String, source: String, journal: Journal) {
        self.spawn_advance_with_cursor(id, source, journal, None);
    }

    fn spawn_advance_from_poll(
        &self,
        id: String,
        source: String,
        journal: Journal,
        key: String,
        dispatch: Value,
        cursor: Option<String>,
    ) {
        let Some(answer) = journal.get(&key).cloned() else {
            return;
        };
        let mut claimed_journal = None;
        let _ = self.jobs.update(&id, |job| {
            let Some(result) = job.result.as_ref() else {
                return;
            };
            if job.state != JobState::Waiting
                || !result["pending"]
                    .as_array()
                    .is_some_and(|pending| pending.iter().any(|entry| entry["key"] == key))
                || result["dispatch"][&key]["native_session_id"] != dispatch["native_session_id"]
                || result["dispatch"][&key]["session_ref"] != dispatch["session_ref"]
            {
                return;
            }
            let Ok(mut current) = serde_json::from_value::<Journal>(result["journal"].clone())
            else {
                return;
            };
            if current.contains_key(&key) {
                return;
            }
            current.insert(key.clone(), answer);
            claimed_journal = Some(current);
            job.state = JobState::Running;
            job.status_message = Some("workflow running".into());
        });
        let Some(journal) = claimed_journal else {
            eprintln!("[workflow {id}] discarded stale poll for {key}");
            return;
        };
        let application = self.clone_for_task();
        tokio::spawn(async move {
            application
                .advance_with_cursor(id, source, journal, cursor.map(|cursor| (key, cursor)))
                .await;
        });
    }

    fn spawn_advance_with_cursor(
        &self,
        id: String,
        source: String,
        mut journal: Journal,
        completion_cursor: Option<(String, String)>,
    ) {
        let mut claimed = false;
        let result = self.jobs.update(&id, |job| {
            if matches!(
                job.state,
                JobState::Queued | JobState::Waiting | JobState::Interrupted
            ) {
                if let Some(result) = &job.result
                    && let Ok(stored) = serde_json::from_value::<Journal>(result["journal"].clone())
                {
                    // Stored answers take precedence over the polling task's snapshot.
                    journal.extend(stored);
                }
                job.state = JobState::Running;
                job.status_message = Some("workflow running".into());
                claimed = true;
            }
        });
        if result.is_err() || !claimed {
            return;
        }
        self.advance_claimed(id, source, journal, completion_cursor);
    }

    fn advance_claimed(
        &self,
        id: String,
        source: String,
        journal: Journal,
        completion_cursor: Option<(String, String)>,
    ) {
        let application = self.clone_for_task();
        tokio::spawn(async move {
            application
                .advance_with_cursor(id, source, journal, completion_cursor)
                .await;
        });
    }

    fn is_cancelling(&self, id: &str) -> bool {
        self.jobs
            .get(id)
            .ok()
            .flatten()
            .is_some_and(|job| matches!(job.state, JobState::Cancelling | JobState::Cancelled))
    }

    /// Finish a requested cancellation; a terminal run is left as it is.
    fn cancel(&self, id: &str) {
        self.abort(id);
        let Some(job) = self.jobs.get(id).ok().flatten() else {
            return;
        };
        let children: Vec<(String, String, bool)> = job
            .result
            .as_ref()
            .and_then(|result| {
                result["pending"].as_array().map(|pending| {
                    pending
                        .iter()
                        .filter_map(|call| {
                            let key = call["key"].as_str()?;
                            let dispatch = &result["dispatch"][key];
                            let session = dispatch["session_ref"].as_str()?;
                            Some((
                                key.to_owned(),
                                session.to_owned(),
                                dispatch["remote"] == json!(true),
                            ))
                        })
                        .collect()
                })
            })
            .unwrap_or_default();
        if children.is_empty() {
            let _ = self.jobs.update(id, |job| {
                if job.state == JobState::Cancelling {
                    job.state = JobState::Cancelled;
                    job.status_message = Some("workflow cancelled".into());
                }
            });
            return;
        }
        let claim = format!("cancel:{id}");
        {
            let mut inflight = self
                .inflight
                .lock()
                .expect("workflow dispatch state is not poisoned");
            if inflight.contains_key(&claim) {
                return;
            }
            inflight.insert(claim.clone(), id.to_owned());
        }
        let application = self.clone_for_task();
        let id = id.to_owned();
        tokio::spawn(async move {
            for (key, session, remote) in children {
                let mut started = false;
                let _ = application.jobs.update(&id, |job| {
                    if job.state != JobState::Cancelling { return; }
                    let metadata = job.metadata.get_or_insert_with(|| json!({}));
                    if !metadata["events"].is_array() { metadata["events"] = json!([]); }
                    let events = metadata["events"].as_array_mut().expect("events is an array");
                    if events.iter().any(|event| event["kind"] == "cancel" && event["key"] == key) { return; }
                    events.push(json!({"kind":"cancel", "key":key, "session_ref":session, "outcome":"started"}));
                    started = true;
                });
                if !started {
                    continue;
                }
                let port = if remote {
                    FLEET.get().cloned()
                } else {
                    application
                        .host
                        .as_ref()
                        .map(|host| host.reads.get().unwrap_or(&host.deliver).clone())
                };
                let result = if let (Some(port), Some(host)) = (port, application.host.as_ref()) {
                    port.call(
                        &host.identity,
                        catalog::Request::Stop(catalog::Stop::Stop {
                            session_ref: session.clone(),
                            request_key: format!("wf-cancel:{id}:{key}"),
                        }),
                    )
                    .await
                } else {
                    None
                };
                let outcome = match result {
                    Some(result) if result.is_error != Some(true) => result
                        .structured_content
                        .as_ref()
                        .and_then(|content| content["outcome"].as_str())
                        .unwrap_or("accepted")
                        .to_owned(),
                    Some(_) => "failed".to_owned(),
                    None => "unavailable".to_owned(),
                };
                let _ = application.jobs.update(&id, |job| {
                    if let Some(events) = job
                        .metadata
                        .as_mut()
                        .and_then(|metadata| metadata["events"].as_array_mut())
                        && let Some(event) = events
                            .iter_mut()
                            .find(|event| event["kind"] == "cancel" && event["key"] == key)
                    {
                        event["outcome"] = json!(outcome);
                    }
                });
            }
            let _ = application.jobs.update(&id, |job| {
                if job.state == JobState::Cancelling {
                    job.state = JobState::Cancelled;
                    job.status_message = Some("workflow cancelled".into());
                }
            });
            application
                .inflight
                .lock()
                .expect("workflow dispatch state is not poisoned")
                .remove(&claim);
        });
    }

    async fn persist_immediate_snapshot(&self, id: &str, result: &Value) -> bool {
        loop {
            #[cfg(test)]
            if self.immediate_test_write.as_ref().is_some_and(|write| !write()) {
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            }
            let mut saved = false;
            match self.jobs.update(id, |job| {
                if job.state == JobState::Running {
                    job.result = Some(result.clone());
                    saved = true;
                }
            }) {
                Ok(_) if saved => return true,
                Ok(_) => {
                    if self.is_cancelling(id) { self.cancel(id); }
                    return false;
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(250)).await,
            }
        }
    }

    fn abort(&self, id: &str) {
        if let Some(flag) = self
            .aborts
            .lock()
            .expect("workflow abort state is not poisoned")
            .remove(id)
        {
            flag.store(true, Ordering::Relaxed);
        }
    }

    /// What a resume needs (`result`) and what a reader needs (`metadata`) for a run.
    fn snapshot(
        &self,
        id: &str,
        source: &str,
        journal: &Journal,
        events: &[Value],
        args: &Value,
        suspended: Option<(&[PendingCall], Option<u64>)>,
        completion_cursor: Option<(&str, &str)>,
    ) -> (Value, Value) {
        let mut dispatch = self
            .jobs
            .get(id)
            .ok()
            .flatten()
            .and_then(|job| job.result)
            .and_then(|result| result.get("dispatch").cloned())
            .unwrap_or_else(|| json!({}));
        if let Some((call_key, message_id)) = completion_cursor {
            dispatch[call_key]["last_message_id"] = json!(message_id);
        }
        let cpu_ms = self
            .jobs
            .get(id)
            .ok()
            .flatten()
            .and_then(|job| job.metadata)
            .and_then(|metadata| metadata["cpu_ms"].as_u64())
            .unwrap_or(0);
        let mut metadata = json!({
            "source": source,
            "journal": journal,
            "dispatch": dispatch,
            "events": events,
            "args": args,
        });
        let result = match suspended {
            Some((pending, due_at)) => {
                metadata["pending"] = json!(pending);
                metadata["due_at"] = json!(due_at);
                metadata["armed_waits"] = json!(pending.iter().filter(|call| call.kind == "wait" && call.args["kind"] == "mcpResource").map(|call| json!({
                    "position": call.key, "mode": "push", "status": "subscribing", "deadline_ms": call.args["deadlineMs"],
                })).collect::<Vec<_>>());
                json!({
                    "source": source,
                    "journal": journal,
                    "pending": pending,
                    "due_at": due_at,
                    "dispatch": dispatch,
                    "cpu_ms": cpu_ms,
                })
            }
            None => Value::Null,
        };
        (result, metadata)
    }

    /// Write the outcome of one advancing step; a pending cancellation wins over progress.
    fn record(
        &self,
        id: &str,
        state: JobState,
        error: Option<String>,
        result: Option<Value>,
        mut metadata: Value,
    ) -> bool {
        #[cfg(test)]
        if state == JobState::Failed && self.immediate_test_write.as_ref().is_some_and(|write| !write()) {
            return false;
        }
        if self.jobs.update(id, |job| {
            if matches!(job.state, JobState::Cancelling | JobState::Cancelled) {
                return;
            }
            job.status_message = Some(
                match state {
                    JobState::Completed => "workflow completed",
                    JobState::Failed => "workflow failed",
                    _ => "workflow suspended",
                }
                .into(),
            );
            if state == JobState::Completed {
                job.progress = 100;
                job.error = None;
            }
            let failed = state == JobState::Failed;
            let terminal = state.terminal();
            job.state = state;
            if let Some(error) = error {
                job.error = Some(error);
            }
            if failed {
                let mut terminal_result = job.result.clone().unwrap_or_else(|| json!({}));
                terminal_result["pending"] = json!([]);
                job.result = Some(terminal_result);
            }
            if let Some(result) = result {
                let mut result = result;
                if !terminal
                    && let Some(dispatch) =
                        job.result.as_ref().and_then(|value| value.get("dispatch"))
                    && result.get("dispatch").is_some()
                {
                    let incoming = result["dispatch"].clone();
                    result["dispatch"] = dispatch.clone();
                    if let Some(calls) = incoming.as_object() {
                        for (key, call) in calls {
                            if !call["last_message_id"].is_null() {
                                result["dispatch"][key]["last_message_id"] =
                                    call["last_message_id"].clone();
                            }
                        }
                    }
                    metadata["dispatch"] = result["dispatch"].clone();
                }
                job.result = Some(result);
            }
            for key in [
                "github",
                "worktree_identity",
                "repair_worker",
                "stable_ask_keys",
                "workflow",
                "definition_revision",
                "cron_automation_revision",
                "owner_instance_id",
                "workflow_name",
                "requested_cpu_limit_ms",
                "cpu_limit_ms",
                "cpu_ms",
            ] {
                if let Some(value) = job.metadata.as_ref().and_then(|old| old.get(key)) {
                    metadata[key] = value.clone();
                }
            }
            job.metadata = Some(metadata);
        }).is_err() {
            return false;
        }
        self.aborts
            .lock()
            .expect("workflow abort state is not poisoned")
            .remove(id);
        true
    }

    #[cfg(test)]
    async fn advance(&self, id: String, source: String, journal: Journal) {
        self.advance_with_cursor(id, source, journal, None).await;
    }

    async fn advance_with_cursor(
        &self,
        id: String,
        source: String,
        mut journal: Journal,
        completion_cursor: Option<(String, String)>,
    ) {
        let stored = self.jobs.get(&id).ok().flatten();
        // Existing runs need the scheme that generated their journal keys.
        let stable_ask_keys = stored
            .as_ref()
            .and_then(|job| job.metadata.as_ref())
            .is_some_and(|metadata| metadata["stable_ask_keys"] == true);
        let mut events: Vec<Value> = stored
            .as_ref()
            .and_then(|job| job.metadata.as_ref())
            .and_then(|metadata| metadata.get("events"))
            .and_then(|value| value.as_array())
            .cloned()
            .unwrap_or_default();
        let args = stored
            .as_ref()
            .and_then(|job| job.metadata.as_ref())
            .and_then(|metadata| metadata.get("args"))
            .cloned()
            .unwrap_or(Value::Null);
        let completion_cursor = completion_cursor
            .as_ref()
            .map(|(call_key, message_id)| (call_key.as_str(), message_id.as_str()));
        loop {
            let step_source = source.clone();
            let step_journal = journal.clone();
            let step_args = args.clone();
            let metadata = self
                .jobs
                .get(&id)
                .ok()
                .flatten()
                .and_then(|job| job.metadata)
                .unwrap_or(Value::Null);
            let used = metadata["cpu_ms"].as_u64().unwrap_or(0);
            let limit = Arc::new(AtomicU64::new(
                metadata["cpu_limit_ms"].as_u64().unwrap_or(u64::MAX),
            ));
            let step_limit = Arc::clone(&limit);
            let abort = self
                .aborts
                .lock()
                .expect("workflow abort state is not poisoned")
                .entry(id.clone())
                .or_insert_with(|| Arc::new(AtomicBool::new(false)))
                .clone();
            if self.is_cancelling(&id) {
                abort.store(true, Ordering::Relaxed);
            }
            let (step, elapsed) = tokio::task::spawn_blocking(move || {
                let started = Instant::now();
                let step = run_step_interruptible(
                    &step_source,
                    &step_journal,
                    &step_args,
                    stable_ask_keys,
                    abort,
                    Some((used, step_limit)),
                );
                (
                    step,
                    started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
                )
            })
            .await
            .unwrap_or_else(|error| {
                (
                    StepResult::Failed(format!("workflow step failed: {error}")),
                    0,
                )
            });
            let _ = self.jobs.update(&id, |job| {
                let metadata = job.metadata.get_or_insert_with(|| json!({}));
                metadata["cpu_ms"] = json!(used.saturating_add(elapsed));
                let limit = limit.load(Ordering::Relaxed);
                if limit != u64::MAX {
                    metadata["cpu_limit_ms"] = json!(limit);
                }
            });
            match step {
                StepResult::Completed(value) => {
                    let (_, metadata) = self.snapshot(
                        &id,
                        &source,
                        &journal,
                        &events,
                        &args,
                        None,
                        completion_cursor,
                    );
                    self.record(&id, JobState::Completed, None, Some(value), metadata);
                    return;
                }
                StepResult::Failed(error) => {
                    let (_, metadata) = self.snapshot(
                        &id,
                        &source,
                        &journal,
                        &events,
                        &args,
                        None,
                        completion_cursor,
                    );
                    self.record(&id, JobState::Failed, Some(error), None, metadata);
                    return;
                }
                StepResult::Suspended(pending) => {
                    if let Some(kind) = pending
                        .iter()
                        .filter(|call| call.kind == "wait")
                        .filter_map(|call| call.args["kind"].as_str())
                        .find(|kind| *kind != "timer" && *kind != "mcpResource")
                    {
                        let (_, metadata) = self.snapshot(
                            &id,
                            &source,
                            &journal,
                            &events,
                            &args,
                            None,
                            completion_cursor,
                        );
                        self.record(
                            &id,
                            JobState::Failed,
                            Some(format!(
                                "wait kind '{kind}' is not available in a workflow sandbox; only {{kind:'timer', delayMs}} is. To wait on sessions, processes, files, URLs or webhooks, use the wait tool from a session"
                            )),
                            None,
                            metadata,
                        );
                        return;
                    }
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
                            "mcp" | "deliver" | "callback" | "git" | "herder" | "http"
                            | "browser" | "state.get" | "state.list" | "state.set"
                            | "state.delete" => {
                                if self.is_cancelling(&id) {
                                    self.cancel(&id);
                                    return;
                                }
                                let guarded = matches!(call.kind.as_str(), "http" | "browser");
                                if guarded || matches!(call.kind.as_str(), "state.set" | "state.delete") {
                                    let (mut result, metadata) = self.snapshot(&id, &source, &journal, &events, &args, Some((&pending, None)), completion_cursor);
                                    if guarded {
                                        if result["dispatch"][&call.key]["immediate_intent"] == true {
                                            let error = format!("{} outcome unknown after interrupted dispatch", call.kind);
                                            while !self.record(&id, JobState::Failed, Some(error.clone()), None, metadata.clone()) {
                                                tokio::time::sleep(Duration::from_millis(250)).await;
                                            }
                                            return;
                                        }
                                        result["dispatch"][&call.key]["immediate_intent"] = json!(true);
                                    }
                                    if !self.persist_immediate_snapshot(&id, &result).await {
                                        return;
                                    }
                                }
                                if guarded && !self.jobs.get(&id).ok().flatten().is_some_and(|job| job.state == JobState::Running) {
                                    if self.is_cancelling(&id) { self.cancel(&id); }
                                    return;
                                }
                                let outcome = self.execute_immediate(&id, call).await;
                                if call.kind == "browser" && matches!(outcome.as_ref().err().map(String::as_str), Some("gptadmin_deadline" | "gptadmin_job_identity_missing")) {
                                    let (_, metadata) = self.snapshot(&id, &source, &journal, &events, &args, Some((&pending, None)), completion_cursor);
                                    while !self.record(&id, JobState::Failed, Some("browser outcome unknown after relay dispatch".into()), None, metadata.clone()) {
                                        tokio::time::sleep(Duration::from_millis(250)).await;
                                    }
                                    return;
                                }
                                #[cfg(test)]
                                if call.kind == "state.set" && outcome.is_ok()
                                    && let Some(effect) = &self.immediate_test_effect
                                {
                                    effect();
                                }
                                let value = match outcome {
                                    Ok(value) => JournalValue::Ok { ok: true, value },
                                    Err(error) => JournalValue::Err { ok: false, error },
                                };
                                journal.insert(call.key.clone(), value);
                                if guarded {
                                    let (result, _) = self.snapshot(&id, &source, &journal, &events, &args, Some((&pending, None)), completion_cursor);
                                    if !self.persist_immediate_snapshot(&id, &result).await {
                                        return;
                                    }
                                }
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
                    let (result, metadata) = self.snapshot(
                        &id,
                        &source,
                        &journal,
                        &events,
                        &args,
                        Some((&pending, due_at)),
                        completion_cursor,
                    );
                    self.record(&id, JobState::Waiting, None, Some(result), metadata);
                    return;
                }
            }
        }
    }

    async fn execute_immediate(&self, run_id: &str, call: &PendingCall) -> Result<Value, String> {
        #[cfg(test)]
        if matches!(call.kind.as_str(), "http" | "browser")
            && let Some(effect) = &self.immediate_test_effect
        {
            effect();
            return Ok(Value::Null);
        }
        let Some(host) = &self.host else {
            if !call.kind.starts_with("state.") {
                return Err("workflow host is unavailable".into());
            }
            return self.execute_state(run_id, call);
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
                relay.call(target, tool, args).await.map_err(str::to_owned)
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
            "git" => {
                let path = call.args["path"]
                    .as_str()
                    .ok_or_else(|| "git path is required".to_owned())?;
                let main = call.args["main"].as_str().unwrap_or("main");
                match call.args["op"].as_str() {
                    Some("branches") => {
                        match tokio::time::timeout(GIT_TIMEOUT, git_branches(path, main)).await {
                            Ok(report) => report,
                            Err(_) => Err("git branches timed out after 20 s".to_owned()),
                        }
                    }
                    Some("diff") => {
                        let Some(base) = call.args["base"].as_str() else {
                            return Err("git diff base is required".into());
                        };
                        let Some(head) = call.args["head"].as_str() else {
                            return Err("git diff head is required".into());
                        };
                        let files = match call.args.get("files") {
                            None | Some(Value::Null) => None,
                            Some(Value::Array(files)) => Some(
                                files
                                    .iter()
                                    .map(|file| {
                                        file.as_str().map(str::to_owned).ok_or_else(|| {
                                            "git diff files must be an array of strings".to_owned()
                                        })
                                    })
                                    .collect::<Result<Vec<_>, _>>()?,
                            ),
                            Some(_) => {
                                return Err("git diff files must be an array of strings".into());
                            }
                        };
                        let max_bytes = call.args["max_bytes"]
                            .as_u64()
                            .map(|value| value.min(1_000_000) as usize)
                            .unwrap_or(GIT_DIFF_DEFAULT_LIMIT);
                        let full = call.args["full"].as_bool().unwrap_or(false);
                        match tokio::time::timeout(
                            GIT_TIMEOUT,
                            git_diff(path, base, head, files, max_bytes, full),
                        )
                        .await
                        {
                            Ok(report) => report,
                            Err(_) => Err("git diff timed out after 20 s".to_owned()),
                        }
                    }
                    Some(other) => Err(format!("git operation '{other}' is not supported")),
                    None => Err("git op is required".to_owned()),
                }
            }
            "herder" => {
                let tool = call.args["tool"]
                    .as_str()
                    .ok_or_else(|| "herder tool is required".to_owned())?;
                let Some(arguments) = call.args["args"].as_object() else {
                    return Err("herder args must be an object".to_owned());
                };
                let input = Value::Object(arguments.clone());
                let deprecated = catalog::legacy_deprecation(tool, &input);
                let dispatched = match catalog::dispatch(tool, input) {
                    Ok(dispatched) => dispatched,
                    Err(catalog::DispatchError::InvalidInput(error)) => {
                        return Err(format!("herder {tool} read is not valid: {error}"));
                    }
                    Err(catalog::DispatchError::InvalidArguments(error)) => {
                        return Err(format!("herder {tool} read is not valid: {error}"));
                    }
                    Err(_) => return Err(format!("herder {tool} is not a known read")),
                };
                if dispatched.access != catalog::Access::Read {
                    return Err(format!(
                        "herder() only reads: {tool} is not a read operation"
                    ));
                }
                let reads = host
                    .reads
                    .get()
                    .ok_or_else(|| "herder reads are unavailable".to_owned())?;
                let result = tokio::time::timeout(
                    HERDER_READ_TIMEOUT,
                    reads.call(&host.identity, dispatched.request),
                )
                .await
                .map_err(|_| format!("herder {tool} read exceeded 20 s"))?
                .ok_or_else(|| format!("herder {tool} read is not connected"))?;
                if result.is_error == Some(true) {
                    let code = result
                        .structured_content
                        .as_ref()
                        .and_then(|value| value.get("code"))
                        .and_then(Value::as_str)
                        .unwrap_or("refused");
                    return Err(format!("herder {tool} was refused: {code}"));
                }
                let mut value = result.structured_content.unwrap_or(Value::Null);
                if let Some(deprecated) = deprecated
                    && let Some(object) = value.as_object_mut()
                {
                    object.insert("deprecated".into(), deprecated);
                }
                Ok(value)
            }
            "http" => {
                let request: WorkflowHttpRequest = serde_json::from_value(call.args.clone())
                    .map_err(|_| "invalid HTTP request".to_owned())?;
                let url = validate_http_url(&request.url)?;
                let origin = url.origin().ascii_serialization();
                let identity = self.workflow_identity_for_run(run_id)?;
                let capture_origin = if request.capture_cookies {
                    if url.scheme() != "https" {
                        return Err("HTTP cookie capture requires HTTPS".into());
                    }
                    Some(origin.as_str())
                } else {
                    None
                };
                let response = execute_http_request(
                    request,
                    |secret_ref| self.resolve_secret_ref(&identity, &origin, secret_ref),
                    false,
                )
                .await?;
                if response.status >= 400 {
                    return Err(format!("HTTP request failed with status {}", response.status));
                }
                self.project_http_response(run_id, &call.key, capture_origin, response)
            }
            "browser" => {
                let target = call.args["target"]
                    .as_str()
                    .ok_or_else(|| "browser target is required".to_owned())?;
                let tool = call.args["tool"]
                    .as_str()
                    .ok_or_else(|| "browser tool is required".to_owned())?;
                let args = call.args.get("args").cloned().unwrap_or_else(|| json!({}));
                if !args.is_object() {
                    return Err("browser args must be an object".into());
                }
                let relay = host
                    .mcp
                    .as_ref()
                    .ok_or_else(|| "gptadmin relay is unavailable".to_owned())?;
                let (relay_tool, relay_args) = browser_mcp_request(tool, args);
                relay
                    .call(target, relay_tool, relay_args)
                    .await
                    .map_err(str::to_owned)
            }
            kind if kind.starts_with("state.") => self.execute_state(run_id, call),
            _ => Err("unsupported immediate workflow call".into()),
        }
    }

    fn workflow_for_run(&self, run_id: &str) -> Result<String, String> {
        self.workflow_identity_for_run(run_id).map(|(workflow, _)| workflow)
    }

    fn workflow_identity_for_run(&self, run_id: &str) -> Result<(String, u64), String> {
        self.jobs
            .get(run_id)
            .map_err(|_| "workflow store unavailable".to_owned())?
            .and_then(|job| job.metadata)
            .and_then(|metadata| {
                let workflow = metadata["workflow"].as_str()?.to_owned();
                let revision = metadata["definition_revision"].as_u64().unwrap_or(0);
                Some((workflow, revision))
            })
            .ok_or_else(|| "workflow run has no definition identity".to_owned())
    }

    fn execute_state(&self, run_id: &str, call: &PendingCall) -> Result<Value, String> {
        let (workflow, definition_revision) = self.workflow_identity_for_run(run_id)?;
        let key = || {
            call.args["key"]
                .as_str()
                .ok_or_else(|| "workflow state key is required".to_owned())
        };
        match call.kind.as_str() {
            "state.get" => self
                .workflows
                .state_value(&workflow, key()?, definition_revision)
                .map(|value| value.unwrap_or(Value::Null))
                .map_err(|_| "workflow state unavailable".to_owned()),
            "state.list" => self
                .workflows
                .list_state_for_revision(&workflow, Some(definition_revision))
                .and_then(|state| serde_json::to_value(state).map_err(invalid_data))
                .map_err(|_| "workflow state unavailable".to_owned()),
            "state.set" => {
                let value = call.args.get("value").cloned().unwrap_or(Value::Null);
                let secret = call.args["secret"].as_bool().unwrap_or(false);
                let metadata = call
                    .args
                    .get("metadata")
                    .cloned()
                    .filter(|value| !value.is_null());
                if key()?.starts_with("__http_cookie/") || metadata.as_ref().is_some_and(|value| value.get("httpOrigin").is_some()) {
                    return Err("HTTP grants are managed outside workflow code".into());
                }
                let revision = match call.args.get("expectedRevision") {
                    None | Some(Value::Null) => None,
                    Some(value) => Some(value.as_u64().ok_or_else(|| "expectedRevision must be a non-negative integer".to_owned())?),
                };
                self.workflows
                    .set_state_for_revision(
                        &workflow,
                        key()?,
                        value,
                        secret,
                        metadata,
                        revision,
                        Some(run_id),
                        &format!("{run_id}:{}", call.key),
                        Some(definition_revision),
                        true,
                    )
                    .and_then(|state| serde_json::to_value(state).map_err(invalid_data))
                    .map_err(|error| error.to_string())
            }
            "state.delete" => {
                let revision = call.args["revision"]
                    .as_u64()
                    .ok_or_else(|| "workflow state revision is required".to_owned())?;
                self.workflows
                    .delete_state_for_revision(&workflow, key()?, revision, Some(&format!("{run_id}:{}", call.key)), Some(definition_revision))
                    .map(|_| Value::Null)
                    .map_err(|error| error.to_string())
            }
            _ => Err("unsupported workflow state call".into()),
        }
    }

    fn resolve_secret_ref(&self, (workflow, revision): &(String, u64), origin: &str, secret_ref: &str) -> Result<String, String> {
        self.workflows
            .resolve_secret(workflow, origin, secret_ref, *revision)
            .map_err(|_| "workflow secret store is unavailable".to_owned())?
            .ok_or_else(|| "workflow secret reference is unavailable".to_owned())
    }

    fn project_http_response(
        &self,
        run_id: &str,
        call_key: &str,
        capture_origin: Option<&str>,
        response: RawHttpResponse,
    ) -> Result<Value, String> {
        let workflow = self.workflow_for_run(run_id)?;
        let mut secrets = response.secrets;
        secrets.extend(response.cookies.iter().map(|(_, value)| value.clone()).filter(|value| !value.is_empty()));
        let redact = response_redactor(&secrets);
        let parsed = serde_json::from_str::<Value>(&response.text).ok().map(|value| redact_json(value, &redact));
        let text = parsed.as_ref().map(Value::to_string).unwrap_or_else(|| redact(response.text));
        let mut headers = serde_json::Map::new();
        for (name, values) in response.headers {
            let values = if sensitive_header(&name) {
                vec!["[REDACTED]".to_owned()]
            } else {
                values
                    .into_iter()
                    .map(&redact)
                    .collect()
            };
            headers.insert(name, json!(values));
        }
        let cookies: Vec<_> = if let Some(origin) = capture_origin {
            let revision = self.jobs.get(run_id).map_err(|_| "workflow run store unavailable".to_owned())?
                .and_then(|job| job.metadata)
                .and_then(|metadata| metadata["definition_revision"].as_u64());
            let eligible = response.cookies.into_iter().enumerate().filter(|(_, (name, value))| {
                name.len() <= 256 && !value.is_empty() && value.len() <= 4096
            }).take(8).collect();
            self.workflows.capture_cookies(&workflow, run_id, call_key, origin, revision, eligible)
                .map_err(|_| "workflow cookie store unavailable".to_owned())?
                .into_iter().map(|(name, secret_ref)| json!({"name":redact(name),"value":{"secretRef":secret_ref}}))
                .collect()
        } else {
            Vec::new()
        };
        Ok(json!({
            "status":response.status,
            "headers":headers,
            "cookies":cookies,
            "text":text,
            "json":parsed,
        }))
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
            expected_turn: None,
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

    async fn settle_agent_answer(
        &self,
        id: &str,
        source: &str,
        journal: &Journal,
        call: &PendingCall,
        dispatch: &Value,
        completion: &WorkflowCompletion,
        host: Arc<WorkflowHost>,
    ) {
        self.confirm_repair_worker(id, &call.key);
        if let Some(error) = wall_timeout(call, dispatch) {
            self.fail_ask_with_retry(id, source, journal, call, &error, true, Some(dispatch));
            return;
        }
        let value = match dispatch["schema"].as_object() {
            Some(_) => match parse_structured_with_constraint(
                &completion.text,
                &dispatch["schema"],
                call.args.get("schema_constraint"),
            ) {
                Ok(value) => value,
                Err(errors) => {
                    let attempts = dispatch["schema_attempts"].as_u64().unwrap_or(0);
                    let retries = dispatch["schema_retries"].as_u64().unwrap_or(2);
                    let fail_schema_correction = |error: &str| {
                        self.fail_ask_with_retry(
                            id,
                            source,
                            journal,
                            call,
                            error,
                            true,
                            Some(dispatch),
                        );
                    };
                    if attempts >= retries {
                        fail_schema_correction(&format!("schema_mismatch: {}", errors.join("; ")));
                        return;
                    }
                    let Some(session_ref) = dispatch["session_ref"].as_str() else {
                        fail_schema_correction(
                            "schema_mismatch: child session reference is missing",
                        );
                        return;
                    };
                    let deliver_port = if dispatch["remote"] == true {
                        FLEET.get()
                    } else {
                        Some(&host.deliver)
                    };
                    let Some(deliver_port) = deliver_port else {
                        fail_schema_correction("schema_mismatch: child instance is unreachable");
                        return;
                    };
                    let next_attempt = attempts + 1;
                    let is_codex = dispatch["is_codex"].as_bool().unwrap_or_else(|| {
                        is_codex_dispatch(
                            call.args["harness"].as_str(),
                            dispatch["remote"].as_bool().unwrap_or(false),
                        )
                    });
                    let mut message = format!(
                        "Your answer did not match the schema: {}. Reply with only the corrected JSON.",
                        errors.join("; ")
                    );
                    if !is_codex {
                        message.push_str(" Schema: ");
                        message.push_str(&dispatch["schema"].to_string());
                    }
                    let settings = (dispatch["schema"].is_object() && is_codex).then(|| {
                        crate::domain::turn_settings::TurnSettings {
                            model: None,
                            reasoning_effort: dispatch["effort"].as_str().map(str::to_owned),
                            service_tier: None,
                            output_schema: Some(dispatch["schema"].clone()),
                        }
                    });
                    let is_active = |job: &JobRecord| poll_matches(job, &call.key, dispatch);
                    if !self
                        .jobs
                        .get(id)
                        .ok()
                        .flatten()
                        .as_ref()
                        .is_some_and(is_active)
                    {
                        return;
                    }
                    let request = catalog::Request::Deliver(catalog::Deliver::Session {
                        settings,
                        session_ref: session_ref.to_owned(),
                        message,
                        attachments: None,
                        mode: catalog::DeliveryMode::Start,
                        request_key: format!("{id}:{}:schema:{next_attempt}", call.key),
                        sender: None,
                        expected_turn: None,
                    });
                    let Some(receipt) = deliver_port.call(&host.identity, request).await else {
                        fail_schema_correction("schema correction delivery unsupported");
                        return;
                    };
                    if receipt.is_error == Some(true) && !delivery_may_have_landed(&receipt) {
                        fail_schema_correction("schema correction delivery failed");
                        return;
                    }
                    let _ = self.jobs.update(id, |job| {
                        if !is_active(job) {
                            return;
                        }
                        let mut result = job.result.clone().unwrap_or_else(|| json!({}));
                        result["dispatch"][&call.key]["schema_attempts"] = json!(next_attempt);
                        result["dispatch"][&call.key]["last_activity_at"] = json!(unix_ms());
                        result["dispatch"][&call.key]["turn_id"] =
                            json!(native_delivery_id(&receipt));
                        result["dispatch"][&call.key]["terminal_turn"] = json!(false);
                        result["dispatch"][&call.key]["awaiting_receipt"] =
                            json!(delivery_requires_receipt(&receipt));
                        result["dispatch"][&call.key]["delivery_key"] =
                            json!(format!("{id}:{}:schema:{next_attempt}", call.key));
                        result["dispatch"][&call.key]["last_message_id"] =
                            json!(completion.message_id);
                        job.result = Some(result);
                        job.state = JobState::Waiting;
                    });
                    return;
                }
            },
            None => serde_json::from_str(&completion.text)
                .unwrap_or(Value::String(completion.text.clone())),
        };
        let _ = self.jobs.update(id, |job| {
            if !poll_matches(job, &call.key, dispatch) {
                return;
            }
            if let Some(result) = job.result.as_mut().filter(|result| result.is_object()) {
                let dispatch = &mut result["dispatch"][&call.key];
                if let Ok(key) = serde_json::from_value::<SlotKey>(dispatch["slot"].take()) {
                    self.slots
                        .lock()
                        .expect("workflow slots are not poisoned")
                        .feedback(key, ModelSlots::maximum(), false);
                }
            }
        });
        let mut completed = journal.clone();
        completed.insert(call.key.clone(), JournalValue::Ok { ok: true, value });
        self.spawn_advance_from_poll(
            id.to_owned(),
            source.to_owned(),
            completed,
            call.key.clone(),
            dispatch.clone(),
            Some(completion.message_id.clone()),
        );
    }

    fn poll_local(
        &self,
        id: &str,
        source: &str,
        journal: &Journal,
        call: &PendingCall,
        dispatch: &Value,
        native_session_id: &str,
    ) {
        let Some(host) = self.host.clone() else {
            return;
        };
        let native = native_session_id.to_owned();
        let key = format!("poll:{id}:{}", call.key);
        if !self.claim_ask_task(&key, id) {
            return;
        }
        let (id, source, journal, call, dispatch) = (
            id.to_owned(),
            source.to_owned(),
            journal.clone(),
            call.clone(),
            dispatch.clone(),
        );
        let application = self.clone_for_task();
        tokio::spawn(async move {
            let reader = host.reader.clone();
            let turn = dispatch["turn_id"].as_str().map(str::to_owned);
            let last = dispatch["last_message_id"].as_str().map(str::to_owned);
            let observed = tokio::task::spawn_blocking(move || {
                reader.observe(&native, turn.as_deref(), last.as_deref())
            })
            .await
            .unwrap_or_else(|_| AskObservation {
                read_error: Some(WorkflowReadError::ConnectionUnavailable),
                ..AskObservation::default()
            });
            application
                .apply_ask_observation(&id, &source, &journal, &call, &dispatch, observed, host)
                .await;
            application
                .inflight
                .lock()
                .expect("workflow dispatch state is not poisoned")
                .remove(&key);
        });
    }

    fn claim_ask_task(&self, key: &str, id: &str) -> bool {
        let mut inflight = self
            .inflight
            .lock()
            .expect("workflow dispatch state is not poisoned");
        if inflight.contains_key(key) {
            return false;
        }
        inflight.insert(key.to_owned(), id.to_owned());
        true
    }

    async fn apply_ask_observation(
        &self,
        id: &str,
        source: &str,
        journal: &Journal,
        call: &PendingCall,
        dispatch: &Value,
        observed: AskObservation,
        host: Arc<WorkflowHost>,
    ) {
        let current = self
            .jobs
            .get(id)
            .ok()
            .flatten()
            .is_some_and(|job| poll_matches(&job, &call.key, dispatch));
        if !current {
            eprintln!("[workflow {id}] discarded stale poll for {}", call.key);
            return;
        }
        let remote_wait = if let Some(error) = wall_timeout(call, dispatch) {
            if observed.terminal_turn {
                self.fail_ask_with_retry(id, source, journal, call, &error, true, Some(dispatch));
            }
            !observed.terminal_turn
        } else if let Some(error) = observed.read_error {
            self.record_ask_read_error(id, source, journal, call, dispatch, error);
            false
        } else {
            let dispatch = self.record_ask_activity(id, &call.key, dispatch, &observed);
            match observed.outcome {
                Ok(Some(ref answer)) => {
                    self.settle_agent_answer(id, source, journal, call, &dispatch, answer, host)
                        .await
                }
                Ok(None) => self.poll_ask_timeout(id, source, journal, call, &dispatch, &host),
                Err(ref error) => self.fail_ask_with_retry(
                    id,
                    source,
                    journal,
                    call,
                    error,
                    true,
                    Some(&dispatch),
                ),
            }
            matches!(observed.outcome, Ok(None))
        };
        if remote_wait && dispatch["remote"] == true {
            tokio::time::sleep(Duration::from_millis(REMOTE_POLL_MS)).await;
        }
    }

    fn ask_pending(&self, id: &str, key: &str) -> bool {
        self.jobs.get(id).ok().flatten().is_some_and(|job| {
            job.state == JobState::Waiting
                && job.result.is_some_and(|result| {
                    result["pending"]
                        .as_array()
                        .is_some_and(|pending| pending.iter().any(|entry| entry["key"] == key))
                })
        })
    }

    fn stop_expired_ask(
        &self,
        id: &str,
        source: &str,
        journal: &Journal,
        call: &PendingCall,
        dispatch: &Value,
        error: String,
    ) {
        if self
            .jobs
            .get(id)
            .ok()
            .flatten()
            .and_then(|job| job.result)
            .and_then(|result| result["dispatch"][&call.key]["stop_retry_at"].as_u64())
            .is_some_and(|next| next > unix_ms())
        {
            return;
        }
        let Some(host) = &self.host else { return };
        let Some(port) = (if dispatch["remote"] == true {
            FLEET.get()
        } else {
            host.reads.get().or(Some(&host.deliver))
        })
        .cloned() else {
            return;
        };
        let Some(session_ref) = dispatch["session_ref"].as_str() else {
            return;
        };
        let request_key = dispatch["delivery_key"]
            .as_str()
            .map_or_else(|| format!("{id}:{}", call.key), str::to_owned);
        let key = format!("stop:{id}:{}", call.key);
        if !self.claim_ask_task(&key, id) {
            return;
        }
        let application = self.clone_for_task();
        let identity = host.identity.clone();
        let request = catalog::Request::Stop(catalog::Stop::Stop {
            session_ref: session_ref.into(),
            request_key,
        });
        let (id, source, journal, call, expected) = (
            id.to_owned(),
            source.to_owned(),
            journal.clone(),
            call.clone(),
            dispatch.clone(),
        );
        tokio::spawn(async move {
            let confirmed = port
                .call(&identity, request)
                .await
                .filter(|result| result.is_error != Some(true))
                .and_then(|result| result.structured_content)
                .is_some_and(|content| {
                    content["native_interrupt"] == "acknowledged"
                        || content["outcome"] == "confirmed"
                });
            let _ = application.jobs.update(&id, |job| {
                if !poll_matches(job, &call.key, &expected) {
                    return;
                }
                if let Some(result) = job.result.as_mut().filter(|result| result.is_object()) {
                    let dispatch = &mut result["dispatch"][&call.key];
                    if confirmed {
                        dispatch["terminal_turn"] = json!(true);
                    } else {
                        dispatch["stop_retry_at"] = json!(unix_ms().saturating_add(REMOTE_POLL_MS));
                    }
                }
            });
            if confirmed {
                application.fail_ask_with_retry(
                    &id,
                    &source,
                    &journal,
                    &call,
                    &error,
                    true,
                    Some(&expected),
                );
            }
            application
                .inflight
                .lock()
                .expect("workflow dispatch state is not poisoned")
                .remove(&key);
        });
    }

    /// Poll a child session on another instance through the fleet port. One
    /// poll per call is in flight, and a silent child is asked again after
    /// `REMOTE_POLL_MS`.
    fn poll_remote(
        &self,
        id: &str,
        source: &str,
        journal: &Journal,
        call: &PendingCall,
        dispatch: &Value,
    ) {
        let (Some(fleet), Some(host)) = (FLEET.get(), self.host.as_ref()) else {
            return;
        };
        let Some(session_ref) = dispatch["session_ref"].as_str().map(str::to_owned) else {
            return;
        };
        let inflight_key = format!("poll:{id}:{}", call.key);
        if !self.claim_ask_task(&inflight_key, id) {
            return;
        }
        let application = self.clone_for_task();
        let (fleet, host) = (Arc::clone(fleet), Arc::clone(host));
        let (id, source, journal, call) = (
            id.to_owned(),
            source.to_owned(),
            journal.clone(),
            call.clone(),
        );
        let dispatch = dispatch.clone();
        let last_message_id = dispatch["last_message_id"].as_str().map(str::to_owned);
        tokio::spawn(async move {
            let read = |request| {
                let fleet = Arc::clone(&fleet);
                let identity = host.identity.clone();
                async move {
                    fleet
                        .call(&identity, request)
                        .await
                        .and_then(|result| result.structured_content)
                        .unwrap_or(Value::Null)
                }
            };
            let cursor = dispatch["turn_id"].as_str().map_or_else(
                || WORKFLOW_TURN_CURSOR.into(),
                |turn| format!("{WORKFLOW_TURN_CURSOR}:{turn}"),
            );
            let messages = read_remote_workflow_messages(&read, &session_ref, cursor).await;
            let status = if messages.get("observation").is_some() || messages.get("code").is_some()
            {
                Value::Null
            } else {
                read(catalog::Request::Session(catalog::Session::Status {
                    session_ref,
                }))
                .await
            };
            let mut observed = AskObservation {
                activity: (!messages.is_null()).then(|| {
                    digest(
                        json!([
                            status["status"],
                            status["lastActivityAt"],
                            status["counts"],
                            messages["page"]["messages"],
                            messages["messages"]
                        ])
                        .to_string()
                        .as_bytes(),
                    )
                }),
                last_assistant: remote_last_assistant(&messages).map(str::to_owned),
                terminal_turn: matches!(
                    status["event"].as_str(),
                    Some("completed" | "failed" | "stopped")
                ) && !matches!(
                    status["status"].as_str(),
                    Some("running" | "active")
                ),
                read_error: workflow_read_error_code(messages["code"].as_str()),
                outcome: remote_answer(
                    &status,
                    &messages,
                    last_message_id.as_deref(),
                    dispatch["turn_id"].as_str(),
                ),
            };
            if let Some(native) = messages.get("observation") {
                observed = if dispatch["turn_id"]
                    .as_str()
                    .is_none_or(|id| messages["workflow_turn"] == id)
                {
                    serde_json::from_value(native.clone()).unwrap_or_default()
                } else {
                    AskObservation::default()
                };
                if observed.outcome.as_ref().is_ok_and(|answer| {
                    answer.as_ref().is_some_and(|answer| {
                        Some(answer.message_id.as_str()) == last_message_id.as_deref()
                    })
                }) {
                    observed.outcome = Ok(None);
                }
            }
            application
                .apply_ask_observation(&id, &source, &journal, &call, &dispatch, observed, host)
                .await;
            application
                .inflight
                .lock()
                .expect("workflow dispatch state is not poisoned")
                .remove(&inflight_key);
        });
    }

    async fn dispatch_agent(
        &self,
        id: String,
        source: String,
        journal: Journal,
        call: PendingCall,
        host: Arc<WorkflowHost>,
    ) {
        let args = &call.args;
        let mutating = args["mutating"] == true;
        if !self.ask_pending(&id, &call.key) {
            return;
        }
        let fail = |error: &str| self.fail_ask(&id, &source, &journal, &call, error);
        let original = args["prompt"].as_str().unwrap_or_default();
        if original.trim().is_empty() {
            fail("empty prompt");
            return;
        }
        let effort = match effective_effort(
            args["model"].as_str(),
            args["effort"].as_str(),
            args["options_effort"].as_str(),
        ) {
            Ok(effort) => effort,
            Err(error) => {
                fail(&error);
                return;
            }
        };
        let reconcile_create = || {
            // Named create is durable and idempotent on this unchanged name and cwd.
            let _ = self.jobs.update(&id, |job| {
                if let Some(result) = job.result.as_mut().filter(|result| result.is_object()) {
                    result["dispatch"][&call.key]["create_check_at"] =
                        json!(unix_ms().saturating_add(5_000));
                }
            });
        };
        let schema = args["schema"].is_object().then(|| args["schema"].clone());
        let schema_retries = args["schema_retries"].as_u64().unwrap_or(2).min(2);
        let dispatch = self
            .jobs
            .get(&id)
            .ok()
            .flatten()
            .and_then(|job| job.result)
            .map(|result| result["dispatch"].clone())
            .unwrap_or_default();
        let current = &dispatch[&call.key];
        let previous_key = args["continue_key"].as_str();
        let previous = previous_key
            .map(|key| &dispatch[key])
            .unwrap_or(&Value::Null);
        let remote_instance = args["instance"]
            .as_str()
            .filter(|instance| !instance.is_empty() && *instance != host.instance_ref);
        let local_opencode = remote_instance.is_none() && host.reader.harness() == "opencode";
        let harness = if local_opencode {
            Some("opencode")
        } else {
            args["harness"].as_str()
        };
        let is_codex = is_codex_dispatch(harness, remote_instance.is_some());
        if mutating && (!is_codex || remote_instance.is_some() || schema.is_some()) {
            fail("mutating ask requires a local Codex worker without schema corrections");
            return;
        }
        let Some((create_port, deliver_port)) = (match remote_instance {
            None => Some((&host.create, &host.deliver)),
            Some(_) => FLEET.get().map(|fleet| (fleet, fleet)),
        }) else {
            fail("workflow child instance is unreachable");
            return;
        };
        let instance = remote_instance.unwrap_or(&host.instance_ref);
        let harness = harness.unwrap_or(if is_codex { "codex" } else { "" });
        let model = args["model"].as_str();
        let cwd = args["cwd"]
            .as_str()
            .filter(|cwd| !cwd.is_empty())
            .unwrap_or(&host.cwd);
        let started_at = previous["started_at"]
            .as_u64()
            .or_else(|| current["started_at"].as_u64())
            .unwrap_or_else(unix_ms);
        if args["max_ms"]
            .as_u64()
            .is_some_and(|max| unix_ms() >= started_at.saturating_add(max))
        {
            fail("wall clock limit: ask expired before retry");
            return;
        }
        let unrecoverable = session_is_gone(previous["last_error"].as_str().unwrap_or_default());
        let reuse = previous["child_instance"] == instance
            && previous["harness"] == harness
            && previous["model"] == json!(model)
            && previous["cwd"] == cwd
            && !unrecoverable;
        let prior_session = previous["session_ref"].as_str();
        let mut prompt = original.to_owned();
        if let Some(session_ref) = prior_session {
            if reuse {
                prompt = format!(
                    "The previous turn ended with: {}. Continue the same task from where you stopped; do not restart; check git status first.",
                    previous["last_error"].as_str().unwrap_or("route retry"),
                );
            } else {
                let old_port = if previous["remote"] == true {
                    FLEET.get()
                } else {
                    host.reads.get().or(Some(&host.deliver))
                };
                let Some(old_port) = old_port else {
                    fail("previous workflow child is unreachable");
                    return;
                };
                if !unrecoverable && !current["session_ref"].is_string() {
                    let stopped = old_port
                        .call(
                            &host.identity,
                            catalog::Request::Stop(catalog::Stop::Stop {
                                session_ref: session_ref.to_owned(),
                                request_key: previous["delivery_key"]
                                    .as_str()
                                    .map(str::to_owned)
                                    .unwrap_or_else(|| {
                                        format!("{id}:{}", previous_key.unwrap_or_default())
                                    }),
                            }),
                        )
                        .await;
                    let content = stopped
                        .as_ref()
                        .and_then(|result| result.structured_content.as_ref());
                    let confirmed = content.is_some_and(|content| {
                        content["native_interrupt"] == "acknowledged"
                            || content["outcome"] == "confirmed"
                    });
                    if stopped
                        .as_ref()
                        .is_none_or(|result| result.is_error == Some(true))
                        || (!confirmed && previous["terminal_turn"] != true)
                    {
                        fail("previous workflow child interrupt unconfirmed");
                        return;
                    }
                }
                let last = previous["last_assistant"].as_str().unwrap_or_default();
                prompt.push_str("\n\nPrevious worker handoff. The previous worker may have left commits; check git log.\n");
                prompt.push_str(last);
            }
        }
        let inherited = if reuse { previous } else { &Value::Null };
        let existing = if current["session_ref"].is_string() {
            current
        } else {
            inherited
        };
        let (session_ref, native_session_id) = if let Some(session_ref) =
            existing["session_ref"].as_str()
        {
            (
                session_ref.to_owned(),
                existing["native_session_id"].as_str().map(str::to_owned),
            )
        } else {
            let request = catalog::Request::Create(catalog::Create::Named {
                instance_ref: instance.to_owned(),
                name: format!("wf_{}_{}", id, call.key.replace(':', "_")),
                title: Some(self.child_session_title(&id, args)),
                cwd: cwd.to_owned(),
                model: model_for_create(
                    is_codex,
                    remote_instance.is_some() || local_opencode,
                    model,
                ),
                reasoning_effort: is_codex.then(|| effort.clone()).flatten(),
                service_tier: None,
            });
            let Some(mut content) = create_port
                .call(&host.identity, request)
                .await
                .and_then(|result| result.structured_content)
            else {
                fail("create session unsupported or returned no result");
                return;
            };
            if session_ref_from_create_content(&content).is_none()
                && let Some(task_id) = content["_herder_create_task"].as_str()
                && remote_instance.is_none()
                && let Some(resolver) = &host.create_resolver
            {
                let Some(resolved) = resolver
                    .resolve_create(task_id)
                    .await
                    .and_then(|result| result.structured_content)
                else {
                    reconcile_create();
                    return;
                };
                content = resolved;
            }
            let Some((session_ref, native_id)) = session_ref_from_create_content(&content) else {
                let error = create_error_text(&content)
                    .unwrap_or_else(|| "create session returned no session_ref".into());
                // A missing create receipt is ambiguous. A new journal key would authorize another create.
                if create_effect_is_none(&content) {
                    fail(&error);
                } else {
                    reconcile_create();
                }
                return;
            };
            (session_ref, native_id)
        };
        if mutating && native_session_id.is_none() {
            fail("mutating ask has no confirmed native worker");
            return;
        }
        let native_session_id = native_session_id.unwrap_or_else(|| session_ref.clone());
        let mut active = false;
        if self
            .jobs
            .update(&id, |job| {
                if let Some(result) = job.result.as_mut().filter(|result| result.is_object()) {
                    active = job.state == JobState::Waiting
                        && result["pending"].as_array().is_some_and(|pending| {
                            pending.iter().any(|entry| entry["key"] == call.key)
                        });
                    let dispatch = &mut result["dispatch"][&call.key];
                    dispatch["session_ref"] = json!(session_ref);
                    dispatch["native_session_id"] = json!(native_session_id);
                    dispatch["child_instance"] = json!(instance);
                    dispatch["instance"] = json!(remote_instance);
                    dispatch["remote"] = json!(remote_instance.is_some());
                    dispatch["harness"] = json!(harness);
                    dispatch["model"] = json!(model);
                    dispatch["cwd"] = json!(cwd);
                    dispatch["started_at"] = json!(started_at);
                    dispatch["continued_from"] =
                        json!(prior_session.filter(|_| reuse).and(previous_key));
                }
            })
            .is_err()
            || !active
        {
            return;
        }
        if let Some(error) = wall_timeout(&call, &json!({"started_at": started_at})) {
            fail(&error);
            return;
        }
        if !is_codex && let Some(schema) = &schema {
            prompt.push_str("\n\nAnswer with ONLY one JSON object matching this schema: ");
            prompt.push_str(&schema.to_string());
        }
        let settings = (is_codex && (effort.is_some() || schema.is_some())).then(|| {
            crate::domain::turn_settings::TurnSettings {
                model: None,
                reasoning_effort: effort.clone(),
                service_tier: None,
                output_schema: schema.clone(),
            }
        });
        let request_key = format!("{id}:{}", call.key);
        let deliver = catalog::Request::Deliver(catalog::Deliver::Session {
            settings,
            session_ref: session_ref.clone(),
            message: prompt,
            attachments: None,
            mode: if reuse
                && previous["dispatched"] == true
                && previous["terminal_turn"] != true
                && previous["last_error"]
                    .as_str()
                    .is_some_and(|error| error.starts_with("idle timeout"))
            {
                catalog::DeliveryMode::Current
            } else {
                catalog::DeliveryMode::Start
            },
            request_key: request_key.clone(),
            sender: None,
            expected_turn: None,
        });
        if !self.reserve_agent_delivery(&id, &call, &native_session_id) {
            return;
        }
        let Some(result) = deliver_port.call(&host.identity, deliver).await else {
            fail("deliver unsupported");
            return;
        };
        if !mutating
            && result.is_error == Some(true)
            && result.structured_content.as_ref().is_some_and(|content| {
                content["code"] == "scope_busy" && content["effect"] == "none"
            })
        {
            let _ = self.jobs.update(&id, |job| {
                if let Some(result) = job.result.as_mut().filter(|result| result.is_object()) {
                    result["dispatch"][&call.key]["delivery_retry_at"] =
                        json!(unix_ms().saturating_add(1000));
                }
            });
            return;
        }
        if result.is_error == Some(true) && !delivery_may_have_landed(&result) {
            if mutating
                && result
                    .structured_content
                    .as_ref()
                    .is_some_and(|value| value["effect"] == "none")
            {
                self.confirm_repair_worker(&id, &call.key);
            }
            fail(&format!(
                "deliver failed: {}",
                result.structured_content.unwrap_or_default()
            ));
            return;
        }
        let needs_receipt = delivery_requires_receipt(&result);
        let turn_id = native_delivery_id(&result);
        let _ = self.jobs.update(&id, |job| {
            if job.state == JobState::Waiting
                && let Some(result) = job.result.as_mut().filter(|result| result.is_object())
            {
                let dispatch = &mut result["dispatch"][&call.key];
                let now = unix_ms();
                dispatch["dispatched"] = json!(true);
                dispatch["dispatched_at"] = json!(now);
                dispatch["last_activity_at"] = json!(now);
                dispatch["delivery_key"] = json!(request_key);
                dispatch["awaiting_receipt"] = json!(needs_receipt);
                dispatch["turn_id"] = json!(turn_id);
                dispatch["last_message_id"] = inherited["last_message_id"].clone();
                dispatch["effort"] = json!(effort);
                dispatch["is_codex"] = json!(is_codex);
                dispatch["schema_attempts"] = json!(0);
                dispatch["schema_retries"] = json!(schema_retries);
                dispatch["schema"] = json!(schema);
            }
        });
        if !is_codex && effort.is_some() {
            self.record_effort_ignored(&id, &call.key, args["instance"].as_str());
        }
    }

    fn reserve_agent_delivery(&self, id: &str, call: &PendingCall, worker: &str) -> bool {
        if call.args["mutating"] != true {
            return self
                .jobs
                .get(id)
                .ok()
                .flatten()
                .is_some_and(|job| job.state == JobState::Waiting);
        }
        let mut reserved = false;
        let persisted = self.jobs.update(id, |job| {
            if job.state == JobState::Waiting && repair_worker(job).is_none() {
                job.metadata.get_or_insert_with(|| json!({}))["repair_worker"] =
                    json!({"native_session_id": worker, "key": call.key});
                reserved = true;
            }
        });
        persisted.is_ok() && reserved
    }

    fn confirm_repair_worker(&self, id: &str, key: &str) {
        let _ = self.jobs.reconcile_metadata(id, |metadata| {
            if metadata["repair_worker"]["key"] != key {
                return false;
            }
            metadata
                .as_object_mut()
                .and_then(|object| object.remove("repair_worker"))
                .is_some()
        });
    }

    fn record_effort_ignored(&self, id: &str, key: &str, instance: Option<&str>) {
        let _ = self.jobs.update(id, |job| {
            let metadata = job.metadata.get_or_insert_with(|| json!({}));
            if !metadata["events"].is_array() {
                metadata["events"] = json!([]);
            }
            let Some(events) = metadata["events"].as_array_mut() else {
                return;
            };
            if events.iter().any(|event| {
                event["kind"] == "log"
                    && event["value"]["effort_ignored"] == true
                    && event["value"]["key"] == key
            }) {
                return;
            }
            events.push(json!({
                "kind": "log",
                "value": {"effort_ignored": true, "instance": instance, "key": key}
            }));
        });
    }

    fn fail_ask(&self, id: &str, source: &str, journal: &Journal, call: &PendingCall, error: &str) {
        self.fail_ask_with_retry(id, source, journal, call, error, true, None);
    }

    fn fail_ask_with_retry(
        &self,
        id: &str,
        source: &str,
        journal: &Journal,
        call: &PendingCall,
        error: &str,
        allow_retry: bool,
        expected: Option<&Value>,
    ) {
        let allow_retry = allow_retry && call.args["mutating"] != true;
        let class = classify(error);
        let now = unix_ms();
        let next_at = allow_retry
            .then(|| retry_at(call, class, error, now, id))
            .flatten();
        let action = if !allow_retry {
            "fail"
        } else if next_at.is_some() {
            "retry"
        } else if error.starts_with("code: unsupported_model") {
            "model_fallback"
        } else if class != AskError::Permanent || error.starts_with("schema") {
            "fallback"
        } else {
            "fail"
        };
        let class = match class {
            AskError::Transient => "transient",
            AskError::Quota => "quota",
            AskError::Permanent => "permanent",
        };
        let mut active = false;
        let saved = self.jobs.update(id, |job| {
            if expected.is_none_or(|expected| poll_matches(job, &call.key, expected))
                && job.state == JobState::Waiting
                && let Some(result) = job.result.as_mut().filter(|result| result.is_object())
            {
                active = true;
                let dispatch = &mut result["dispatch"][&call.key];
                if has_status(error, "429")
                    && let Ok(key) = serde_json::from_value::<SlotKey>(dispatch["slot"].clone())
                {
                    self.slots
                        .lock()
                        .expect("workflow slots are not poisoned")
                        .feedback(key, ModelSlots::maximum(), true);
                }
                if next_at.is_none()
                    || dispatch["dispatched"] != true
                    || dispatch["terminal_turn"] == true
                {
                    dispatch["slot"] = Value::Null;
                }
                dispatch["last_error"] = json!(error);
                dispatch["next_at"] = json!(next_at);
                if next_at.is_some() {
                    dispatch["retrying"] = json!(class);
                    dispatch["attempt"] = json!(call.args["attempt"].as_u64().unwrap_or(1));
                }
            }
        });
        if saved.is_err() || !active {
            return;
        }
        let mut failed = journal.clone();
        failed.insert(
            call.key.clone(),
            JournalValue::Err {
                ok: false,
                error: format!("workflow_ask:{}", json!({"action":action,"error":error})),
            },
        );
        if let Some(expected) = expected {
            self.spawn_advance_from_poll(
                id.to_owned(),
                source.to_owned(),
                failed,
                call.key.clone(),
                expected.clone(),
                None,
            );
        } else {
            self.spawn_advance(id.to_owned(), source.to_owned(), failed);
        }
    }

    fn record_dispatch_attempt(&self, id: &str, call: &PendingCall, slot: Value) -> bool {
        let mut admitted = false;
        self.jobs
            .update(id, |job| {
                let Some(result) = job
                    .result
                    .as_mut()
                    .filter(|result| job.state == JobState::Waiting && result.is_object())
                else {
                    return;
                };
                let previous = call.args["continue_key"].as_str();
                let attempts = result["dispatch"][&call.key]["attempts"]
                    .as_u64()
                    .unwrap_or(0);
                if attempts >= 5 {
                    return;
                }
                if let Some(key) = previous.filter(|key| result["dispatch"][key]["slot"] == slot) {
                    result["dispatch"][key]["slot"] = Value::Null;
                }
                let started_at = previous
                    .and_then(|key| result["dispatch"][key]["started_at"].as_u64())
                    .or_else(|| result["dispatch"][&call.key]["started_at"].as_u64())
                    .unwrap_or_else(unix_ms);
                let dispatch = &mut result["dispatch"][&call.key];
                dispatch["started_at"] = json!(started_at);
                dispatch["queued_for_slot"] = Value::Null;
                dispatch["slot"] = slot;
                dispatch["attempts"] = json!(attempts + 1);
                dispatch["dispatched"] = json!(false);
                admitted = true;
            })
            .is_ok()
            && admitted
    }

    fn poll_delivery_receipt(
        &self,
        id: &str,
        source: &str,
        journal: &Journal,
        call: &PendingCall,
        dispatch: &Value,
    ) {
        let Some(host) = &self.host else {
            return;
        };
        let Some(port) = (if dispatch["remote"] == true {
            FLEET.get()
        } else {
            Some(&host.deliver)
        }) else {
            return;
        };
        let idle_key = idle_delivery_pending(dispatch).then(|| {
            dispatch["idle_delivery_key"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{id}:{}:idle", call.key))
        });
        let (Some(session_ref), Some(request_key)) = (
            dispatch["session_ref"].as_str(),
            idle_key
                .as_deref()
                .or_else(|| dispatch["delivery_key"].as_str()),
        ) else {
            return;
        };
        let inflight_key = format!("receipt:{id}:{}", call.key);
        {
            let mut inflight = self
                .inflight
                .lock()
                .expect("workflow dispatch state is not poisoned");
            if inflight.contains_key(&inflight_key) {
                return;
            }
            inflight.insert(inflight_key.clone(), id.to_owned());
        }
        let application = self.clone_for_task();
        let (id, source, journal, call) = (
            id.to_owned(),
            source.to_owned(),
            journal.clone(),
            call.clone(),
        );
        let port = Arc::clone(port);
        let identity = host.identity.clone();
        let request = catalog::Request::Deliver(catalog::Deliver::Receipt {
            session_ref: session_ref.to_owned(),
            request_key: request_key.to_owned(),
            reconcile: true,
        });
        let deadline = idle_key
            .is_none()
            .then(|| delivery_receipt_deadline(&call, dispatch))
            .flatten();
        tokio::spawn(async move {
            let read = port.call(&identity, request);
            let response = match deadline {
                Some(deadline) if deadline <= unix_ms() => None,
                Some(deadline) => tokio::time::timeout(
                    Duration::from_millis(deadline.saturating_sub(unix_ms())),
                    read,
                )
                .await
                .ok()
                .flatten(),
                None => read.await,
            };
            let mut rejected_original = false;
            if let Some(content) = response.and_then(|result| result.structured_content) {
                let rejected = matches!(
                    content["state"].as_str(),
                    Some("refused" | "failed" | "rejected" | "definitely_not_sent")
                );
                let turn_id = content["native_receipt"]["native_id"]
                    .as_str()
                    .filter(|id| !id.is_empty() && !id.starts_with("queued:"));
                if let Some(idle_key) = idle_key {
                    if rejected {
                        application.settle_idle_delivery(&id, &call.key, &idle_key, None);
                    } else if turn_id.is_some() {
                        application.settle_idle_delivery(&id, &call.key, &idle_key, turn_id);
                    } else if content["found"] == false {
                        application.settle_idle_delivery(&id, &call.key, &idle_key, None);
                    }
                } else if let Some(turn_id) = turn_id.filter(|_| !rejected) {
                    let _ = application.jobs.update(&id, |job| {
                        if let Some(result) =
                            job.result.as_mut().filter(|result| result.is_object())
                        {
                            let dispatch = &mut result["dispatch"][&call.key];
                            dispatch["turn_id"] = json!(turn_id);
                            dispatch["awaiting_receipt"] = json!(false);
                            dispatch["last_activity_at"] = json!(unix_ms());
                        }
                    });
                } else if rejected {
                    rejected_original = true;
                    application.fail_ask(
                        &id,
                        &source,
                        &journal,
                        &call,
                        &format!("deliver failed: {content}"),
                    );
                }
            }
            if !rejected_original
                && deadline.is_some_and(|deadline| unix_ms() >= deadline)
                && application.ask_pending(&id, &call.key)
                && application
                    .jobs
                    .get(&id)
                    .ok()
                    .flatten()
                    .and_then(|job| job.result)
                    .is_some_and(|result| result["dispatch"][&call.key]["awaiting_receipt"] == true)
            {
                application.fail_ask_with_retry(
                    &id,
                    &source,
                    &journal,
                    &call,
                    "delivery outcome unknown: receipt deadline elapsed",
                    false,
                    None,
                );
            }
            application
                .inflight
                .lock()
                .expect("workflow dispatch state is not poisoned")
                .remove(&inflight_key);
        });
    }

    fn record_ask_read_error(
        &self,
        id: &str,
        source: &str,
        journal: &Journal,
        call: &PendingCall,
        expected: &Value,
        error: WorkflowReadError,
    ) {
        let mut exhausted = false;
        let mut active = false;
        let saved = self.jobs.update(id, |job| {
            if !poll_matches(job, &call.key, expected) {
                return;
            }
            if let Some(result) = job.result.as_mut().filter(|result| result.is_object()) {
                active = true;
                let dispatch = &mut result["dispatch"][&call.key];
                dispatch["read_error"] = json!({"code": error, "summary": error.summary()});
                if error.retryable() {
                    let now = unix_ms();
                    let started = dispatch["read_retry_started_at"].as_u64().unwrap_or(now);
                    dispatch["read_retry_started_at"] = json!(started);
                    let timeout = call.args["timeout_ms"].as_u64().unwrap_or(30_000);
                    let deadline = started.saturating_add(timeout);
                    exhausted = now >= deadline;
                    dispatch["read_retry_at"] = json!(now.saturating_add(1000).min(deadline));
                }
            }
        });
        if saved.is_ok() && active && (!error.retryable() || exhausted) {
            self.fail_ask_with_retry(
                id,
                source,
                journal,
                call,
                error.summary(),
                !exhausted,
                Some(expected),
            );
        }
    }

    fn record_ask_activity(
        &self,
        id: &str,
        key: &str,
        dispatch: &Value,
        observed: &AskObservation,
    ) -> Value {
        let expected = dispatch.clone();
        let mut dispatch = expected.clone();
        let mut changed = false;
        if let Some(activity) = &observed.activity
            && dispatch["activity"] != *activity
        {
            changed = true;
            dispatch["activity"] = json!(activity);
            dispatch["terminal_turn"] = json!(observed.terminal_turn);
            dispatch["last_activity_at"] = json!(unix_ms());
            if let Some(text) = &observed.last_assistant {
                let end = text.floor_char_boundary(text.len().min(4096));
                dispatch["last_assistant"] = json!(&text[..end]);
            }
        }
        if changed || dispatch["read_retry_started_at"].is_number() {
            let _ = self.jobs.update(id, |job| {
                if poll_matches(job, key, &expected)
                    && let Some(result) = job.result.as_mut().filter(|result| result.is_object())
                {
                    let stored = &mut result["dispatch"][key];
                    if changed {
                        for field in [
                            "activity",
                            "last_activity_at",
                            "last_assistant",
                            "terminal_turn",
                        ] {
                            if let Some(value) = dispatch.get(field) {
                                stored[field] = value.clone();
                            }
                        }
                    }
                    stored["read_retry_started_at"] = Value::Null;
                    stored["read_retry_at"] = Value::Null;
                }
            });
        }
        dispatch
    }

    fn poll_ask_timeout(
        &self,
        id: &str,
        source: &str,
        journal: &Journal,
        call: &PendingCall,
        dispatch: &Value,
        host: &Arc<WorkflowHost>,
    ) {
        let Some(error) = ask_timeout(call, dispatch) else {
            return;
        };
        if error.starts_with("wall clock") {
            self.stop_expired_ask(id, source, journal, call, dispatch, error);
            return;
        }
        if dispatch["idle_probe"] == true {
            self.fail_ask_with_retry(id, source, journal, call, &error, true, Some(dispatch));
            return;
        }
        let Some(session_ref) = dispatch["session_ref"].as_str() else {
            return;
        };
        let Some(turn_id) = dispatch["turn_id"].as_str() else {
            self.fail_ask_with_retry(
                id,
                source,
                journal,
                call,
                "idle probe requires the original turn",
                true,
                Some(dispatch),
            );
            return;
        };
        let port = if dispatch["remote"] == true {
            FLEET.get()
        } else {
            Some(&host.deliver)
        };
        let Some(port) = port.cloned() else {
            return;
        };
        let request_key = format!("{id}:{}:idle", call.key);
        let request = catalog::Request::Deliver(catalog::Deliver::Session {
            settings: None,
            session_ref: session_ref.to_owned(),
            message: "Report status and continue the same task.".into(),
            attachments: None,
            mode: catalog::DeliveryMode::Current,
            request_key: request_key.clone(),
            sender: None,
            expected_turn: Some(turn_id.to_owned()),
        });
        let receipt_guard = format!("receipt:{id}:{}", call.key);
        let mut inflight = self
            .inflight
            .lock()
            .expect("workflow dispatch state is not poisoned");
        if inflight.contains_key(&receipt_guard) {
            return;
        }
        let mut claimed = false;
        let saved = self.jobs.update(id, |job| {
            if poll_matches(job, &call.key, dispatch)
                && let Some(result) = job.result.as_mut().filter(|result| result.is_object())
            {
                let dispatch = &mut result["dispatch"][&call.key];
                if dispatch["idle_probe"] != true {
                    dispatch["idle_probe"] = json!(true);
                    dispatch["idle_delivery_key"] = json!(request_key);
                    dispatch["last_activity_at"] = json!(unix_ms());
                    claimed = true;
                }
            }
        });
        if saved.is_err() || !claimed {
            return;
        }
        inflight.insert(receipt_guard.clone(), id.to_owned());
        let application = self.clone_for_task();
        let identity = host.identity.clone();
        let (id, key) = (id.to_owned(), call.key.clone());
        tokio::spawn(async move {
            match port.call(&identity, request).await {
                None => application.settle_idle_delivery(&id, &key, &request_key, None),
                Some(result) if !delivery_requires_receipt(&result) => {
                    let turn = native_delivery_id(&result);
                    if turn.is_some() || result.is_error == Some(true) {
                        application.settle_idle_delivery(&id, &key, &request_key, turn);
                    }
                }
                _ => {}
            }
            application
                .inflight
                .lock()
                .expect("workflow dispatch state is not poisoned")
                .remove(&receipt_guard);
        });
    }

    fn settle_idle_delivery(&self, id: &str, key: &str, delivery_key: &str, turn_id: Option<&str>) {
        let _ = self.jobs.update(id, |job| {
            if job.state == JobState::Waiting
                && let Some(result) = job.result.as_mut().filter(|result| result.is_object())
            {
                let dispatch = &mut result["dispatch"][key];
                if idle_delivery_pending(dispatch) {
                    dispatch["idle_delivery_key"] = Value::Null;
                    if turn_id.is_some_and(|turn_id| dispatch["turn_id"] == turn_id) {
                        dispatch["delivery_key"] = json!(delivery_key);
                        dispatch["terminal_turn"] = json!(false);
                        dispatch["last_activity_at"] = json!(unix_ms());
                    }
                }
            }
        });
    }

    fn error(code: &str) -> CallToolResult {
        CallToolResult::structured_error(json!({"code": code, "effect": "none"}))
    }

    /// The same refusal with the reason a script author can act on, bounded to stay readable.
    fn detailed_error(code: &str, message: &str) -> CallToolResult {
        let message = message.trim();
        let end = message
            .char_indices()
            .nth(2000)
            .map_or(message.len(), |(index, _)| index);
        CallToolResult::structured_error(json!({
            "code": code,
            "effect": "none",
            "message": &message[..end],
        }))
    }
}

fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn digest(value: &[u8]) -> String {
    use sha2::{Digest, Sha256};

    Sha256::digest(value)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// One sandbox `git()` call is bounded in time; every git argument is assembled by the host.
const GIT_TIMEOUT: Duration = Duration::from_secs(20);
/// One sandbox `herder()` read is bounded in time like an MCP read of the same tool.
const HERDER_READ_TIMEOUT: Duration = Duration::from_secs(20);
const GIT_OUTPUT_LIMIT: usize = 64 * 1024;
const GIT_DIFF_DEFAULT_LIMIT: usize = 120_000;
// Ref and worktree listings grow with the repository; the herder checkout needs tens of KiB.
const GIT_LISTING_LIMIT: usize = 1024 * 1024;

fn git_command(repo: &Path, args: &[&str]) -> tokio::process::Command {
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    let mut command = tokio::process::Command::new("git");
    command
        .args([
            "--no-pager",
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.pager=cat",
            "-c",
            "core.quotepath=false",
            "-c",
            "diff.external=",
        ])
        .args(args)
        .current_dir(repo)
        .env_clear()
        .env("PATH", path)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C");
    // Dates are reported in local time: git and the host must agree on the zone.
    if let Some(zone) = std::env::var_os("TZ") {
        command.env("TZ", zone);
    }
    command
}

/// One read-only git command with bounded output. The caller bounds the whole call in time;
/// dropping it kills the child.
async fn git(repo: &Path, limit: usize, args: &[&str]) -> Result<String, String> {
    let output = git_command(repo, args)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|error| format!("git could not start: {error}"))?;
    if output.stdout.len() + output.stderr.len() > limit {
        return Err(format!(
            "git {} produced more than {} KiB",
            args[0],
            limit / 1024
        ));
    }
    if !output.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args[0],
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .to_owned())
}

async fn read_bounded<R>(mut reader: R, limit: usize) -> io::Result<(Vec<u8>, bool)>
where
    R: AsyncRead + Unpin,
{
    let mut output = Vec::with_capacity(limit.min(8192));
    let mut buffer = [0u8; 8192];
    let mut truncated = false;
    loop {
        let read = reader.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        let available = limit.saturating_sub(output.len());
        let kept = available.min(read);
        output.extend_from_slice(&buffer[..kept]);
        truncated |= kept < read;
    }
    Ok((output, truncated))
}

async fn git_diff_output(
    repo: &Path,
    args: &[&str],
    max_bytes: usize,
) -> Result<(Vec<u8>, bool), String> {
    let mut child = git_command(repo, args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| format!("git diff could not start: {error}"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "git diff stdout was not piped".to_owned())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "git diff stderr was not piped".to_owned())?;
    let (stdout, stderr) = tokio::join!(
        read_bounded(stdout, max_bytes),
        read_bounded(stderr, GIT_OUTPUT_LIMIT)
    );
    let status = child
        .wait()
        .await
        .map_err(|error| format!("git diff could not wait: {error}"))?;
    let (stdout, truncated) = stdout.map_err(|error| format!("git diff stdout failed: {error}"))?;
    let stderr = stderr
        .map_err(|error| format!("git diff stderr failed: {error}"))?
        .0;
    if !status.success() {
        return Err(format!(
            "git diff failed: {}",
            String::from_utf8_lossy(&stderr).trim()
        ));
    }
    Ok((stdout, truncated))
}

fn parse_name_status_z(names: &str) -> Vec<(String, String)> {
    let mut parts = names.split('\0').filter(|part| !part.is_empty());
    let mut rows = Vec::new();
    while let Some(status) = parts.next() {
        let path = if status.starts_with(['R', 'C']) {
            parts.next();
            parts.next()
        } else {
            parts.next()
        };
        if let Some(path) = path {
            rows.push((status.to_owned(), path.to_owned()));
        }
    }
    rows
}

fn valid_repo_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('-')
        && !Path::new(path).is_absolute()
        && !path.split('/').any(|part| part == "..")
        && !path.chars().any(char::is_control)
}

fn diff_omitted_paths(
    diff: &str,
    limit: usize,
    files: &[String],
    raw_truncated: bool,
) -> Vec<String> {
    let mut headers: Vec<(usize, String)> = diff
        .lines()
        .enumerate()
        .filter_map(|(line, text)| {
            let path = text.strip_prefix("diff --git a/")?.split_once(" b/")?.1;
            let offset = diff.lines().take(line).map(|part| part.len() + 1).sum();
            Some((offset, path.to_owned()))
        })
        .collect();
    headers.sort_by_key(|(offset, _)| *offset);
    files
        .iter()
        .filter(|file| {
            let Some((index, _)) = headers
                .iter()
                .enumerate()
                .find(|(_, (_, path))| path == *file)
            else {
                return true;
            };
            let start = headers[index].0;
            let end = headers
                .get(index + 1)
                .map(|header| header.0)
                .unwrap_or(diff.len());
            start >= limit || end > limit || (raw_truncated && index + 1 == headers.len())
        })
        .cloned()
        .collect()
}

async fn git_diff(
    repo_path: &str,
    base: &str,
    head: &str,
    files: Option<Vec<String>>,
    max_bytes: usize,
    full: bool,
) -> Result<Value, String> {
    if !valid_reference(base) || !valid_reference(head) {
        return Err("git diff refs must be valid branch or commit names".into());
    }
    if let Some(files) = &files
        && files.iter().any(|file| !valid_repo_path(file))
    {
        return Err(
            "git diff files must be repository-relative paths without '..' or options".into(),
        );
    }
    let repo = Path::new(repo_path);
    if !repo.is_dir() {
        return Err("git diff path must be an existing directory".into());
    }
    let base_ref = format!("{base}^{{commit}}");
    let head_ref = format!("{head}^{{commit}}");
    let base_commit = git(
        repo,
        GIT_OUTPUT_LIMIT,
        &["rev-parse", "--verify", &base_ref],
    )
    .await
    .map_err(|error| format!("git diff ref validation failed: {error}"))?;
    let head_commit = git(
        repo,
        GIT_OUTPUT_LIMIT,
        &["rev-parse", "--verify", &head_ref],
    )
    .await
    .map_err(|error| format!("git diff ref validation failed: {error}"))?;
    let range = format!("{base_commit}...{head_commit}");
    let mut name_args = vec!["diff", "--name-status", "-z", range.as_str()];
    let mut numstat_args = vec!["diff", "--numstat", range.as_str()];
    let context = if full {
        "--unified=999999"
    } else {
        "--unified=3"
    };
    let mut diff_args = vec![
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        context,
        range.as_str(),
    ];
    let file_args: Vec<String> = files
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|file| format!(":(literal){file}"))
        .collect();
    if !file_args.is_empty() {
        name_args.push("--");
        name_args.extend(file_args.iter().map(String::as_str));
        numstat_args.push("--");
        numstat_args.extend(file_args.iter().map(String::as_str));
        diff_args.push("--");
        diff_args.extend(file_args.iter().map(String::as_str));
    }
    let names = git(repo, GIT_OUTPUT_LIMIT, &name_args).await?;
    let stats = git(repo, GIT_OUTPUT_LIMIT, &numstat_args).await?;
    let (raw_diff, raw_truncated) = git_diff_output(repo, &diff_args, max_bytes).await?;
    let mut full_diff = String::from_utf8_lossy(&raw_diff).into_owned();
    if !full && !raw_truncated && full_diff.len() < max_bytes {
        let changed_signatures: Vec<String> = full_diff
            .lines()
            .filter_map(|line| line.strip_prefix('+'))
            .filter_map(|line| {
                let name = [
                    "fn ",
                    "function ",
                    "const ",
                    "let ",
                    "var ",
                    "class ",
                    "interface ",
                    "type ",
                    "enum ",
                    "struct ",
                    "trait ",
                ]
                .into_iter()
                .filter_map(|marker| line.split_once(marker).map(|(_, rest)| rest))
                .next()?
                .split(['(', '<', ':', '=', ' ', ';'])
                .next()?;
                (!name.is_empty()
                    && name
                        .chars()
                        .all(|character| character.is_ascii_alphanumeric() || character == '_'))
                .then(|| name.to_owned())
            })
            .collect();
        for name in changed_signatures {
            let remaining = max_bytes - full_diff.len();
            if remaining == 0 {
                break;
            }
            let grep_args = [
                "grep",
                "-n",
                "--fixed-strings",
                name.as_str(),
                head_commit.as_str(),
                "--",
            ];
            if let Ok(callsites) = git(repo, GIT_OUTPUT_LIMIT, &grep_args).await
                && !callsites.is_empty()
            {
                let lines = callsites.lines().take(30).collect::<Vec<_>>().join("\n");
                let context = format!("\n--- bounded call sites for {name} ---\n{lines}\n");
                if context.len() <= remaining {
                    full_diff.push_str(&context);
                }
            }
        }
    }
    let name_rows = parse_name_status_z(&names);
    let files_for_omission: Vec<String> = name_rows.iter().map(|(_, path)| path.clone()).collect();
    let truncated = raw_truncated || full_diff.len() > max_bytes;
    let end = if truncated {
        let mut end = max_bytes;
        while end > 0 && !full_diff.is_char_boundary(end) {
            end -= 1;
        }
        end
    } else {
        full_diff.len()
    };
    let diff = &full_diff[..end];
    let mut rows = Vec::new();
    for ((status, path), stat_line) in name_rows.iter().zip(stats.lines()) {
        let stat_parts: Vec<&str> = stat_line.split('\t').collect();
        let additions = stat_parts
            .first()
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0);
        let deletions = stat_parts
            .get(1)
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0);
        rows.push(json!({
            "path": path,
            "status": status,
            "additions": additions,
            "deletions": deletions,
        }));
    }
    Ok(json!({
        "base_commit": base_commit,
        "head_commit": head_commit,
        "files": rows,
        "diff": diff,
        "truncated": truncated,
        "omitted": if truncated { diff_omitted_paths(&full_diff, end, &files_for_omission, raw_truncated) } else { Vec::new() },
    }))
}

/// A branch or commit the sandbox may name: plain characters only, never an option or a range.
fn valid_reference(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with(['.', '-', '/'])
        && !name.contains("..")
        && !name.contains("//")
        && !name.ends_with('/')
        && !name.ends_with('.')
        && !name.ends_with(".lock")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/._-".contains(&byte))
}

struct UnmergedBranch {
    branch: String,
    remote: bool,
    committed_at: i64,
    committed: String,
    commit: String,
}

/// `outside_main`, `unique` and `equivalent` for one branch tip, each from a fixed git command.
/// `git cherry` ignores merge commits, so `unique` and `equivalent` do not count them either.
async fn branch_numbers(repo: &Path, main_commit: &str, commit: &str) -> Result<[u64; 3], String> {
    let outside = git(
        repo,
        GIT_OUTPUT_LIMIT,
        &["rev-list", "--count", &format!("{main_commit}..{commit}")],
    )
    .await?;
    let plain = git(
        repo,
        GIT_OUTPUT_LIMIT,
        &[
            "rev-list",
            "--count",
            "--no-merges",
            &format!("{main_commit}..{commit}"),
        ],
    )
    .await?;
    let fresh = git(
        repo,
        GIT_OUTPUT_LIMIT,
        &[
            "rev-list",
            "--count",
            "--no-merges",
            "--cherry-pick",
            "--right-only",
            &format!("{main_commit}...{commit}"),
        ],
    )
    .await?;
    let count = |text: String| {
        text.trim()
            .parse::<u64>()
            .map_err(|_| "git rev-list returned no count".to_owned())
    };
    let (outside, plain, fresh) = (count(outside)?, count(plain)?, count(fresh)?);
    Ok([outside, fresh, plain.saturating_sub(fresh)])
}

/// Days since 1970-01-01 of a civil date.
fn civil_day(year: i64, month: u32, day: u32) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month = i64::from(if month > 2 { month - 3 } else { month + 9 });
    let day_of_year = (153 * month + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146097 + day_of_era - 719468
}

fn civil_day_of(date: &str) -> Option<i64> {
    let (year, rest) = date.split_once('-')?;
    let (month, day) = rest.split_once('-')?;
    Some(civil_day(
        year.parse().ok()?,
        month.parse().ok()?,
        day.parse().ok()?,
    ))
}

/// Today's civil date in the process time zone, the zone git reports local dates in.
fn today_local() -> Option<(i64, u32, u32)> {
    // SAFETY: `localtime_r` writes only into the zeroed `tm` we own and reads the zone database.
    unsafe {
        let now = (unix_ms() / 1000) as libc::time_t;
        let mut local: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now, &mut local).is_null() {
            return None;
        }
        Some((
            i64::from(local.tm_year + 1900),
            (local.tm_mon + 1) as u32,
            local.tm_mday as u32,
        ))
    }
}

/// Local and remote-tracking branches of one repository whose tip is not an ancestor of `main`.
async fn git_branches(path: &str, main: &str) -> Result<Value, String> {
    if !valid_reference(main) {
        return Err(format!("main is not a valid branch name: {main}"));
    }
    let directory = Path::new(path);
    if !directory.is_absolute() || !directory.is_dir() {
        return Err(format!("path is not an existing directory: {path}"));
    }
    let repo = directory
        .canonicalize()
        .map_err(|error| format!("path is not readable: {path}: {error}"))?;
    let resolved = git(
        &repo,
        GIT_OUTPUT_LIMIT,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{main}^{{commit}}"),
        ],
    )
    .await;
    let main_commit = match resolved {
        Ok(commit) => commit,
        Err(error) if error.contains("not a git repository") => {
            return Err(format!("path is not a git repository: {}", repo.display()));
        }
        Err(_) => return Err(format!("branch {main} is not found in {}", repo.display())),
    };
    let listing = git(
        &repo,
        GIT_LISTING_LIMIT,
        &[
            "for-each-ref",
            &format!("--no-merged={main_commit}"),
            "--format=%(refname)%09%(committerdate:unix)%09%(committerdate:format-local:%Y-%m-%d)%09%(objectname)",
            "refs/heads",
            "refs/remotes",
        ],
    )
    .await?;
    let mut branches = Vec::new();
    for line in listing.lines() {
        let mut fields = line.split('\t');
        let (Some(name), Some(committed_at), Some(committed), Some(commit)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        // `origin/HEAD` only mirrors the default branch of the remote.
        if name.ends_with("/HEAD") {
            continue;
        }
        let (remote, branch) = match name.strip_prefix("refs/heads/") {
            Some(branch) => (false, branch),
            None => (true, name.strip_prefix("refs/remotes/").unwrap_or(name)),
        };
        branches.push(UnmergedBranch {
            branch: branch.to_owned(),
            remote,
            committed_at: committed_at.parse().unwrap_or(0),
            committed: committed.to_owned(),
            commit: commit.to_owned(),
        });
    }
    let (repo, main) = (repo.as_path(), main_commit.as_str());
    // Eight branches at a time keep a large repository inside the call's time limit.
    let counts: Vec<_> = branches
        .iter()
        .map(|branch| branch_numbers(repo, main, &branch.commit))
        .collect();
    let numbers: Vec<Result<[u64; 3], String>> = stream::iter(counts).buffered(8).collect().await;
    let worktrees = git(
        repo,
        GIT_LISTING_LIMIT,
        &["worktree", "list", "--porcelain"],
    )
    .await?;
    let mut worktree_of: BTreeMap<String, String> = BTreeMap::new();
    let mut worktree = None;
    for line in worktrees.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            worktree = Some(path.to_owned());
        }
        if let Some(branch) = line.strip_prefix("branch refs/heads/")
            && let Some(path) = &worktree
        {
            worktree_of.insert(branch.to_owned(), path.clone());
        }
    }
    let today = today_local().map(|(year, month, day)| civil_day(year, month, day));
    let mut report = Vec::new();
    let mut older_than_one_day = 0;
    let mut squash_only = 0;
    for (branch, numbers) in branches.into_iter().zip(numbers) {
        let [outside_main, unique, equivalent] = numbers?;
        let age_days = today
            .zip(civil_day_of(&branch.committed))
            .map_or(0, |(today, committed)| (today - committed).max(0));
        older_than_one_day += u64::from(age_days > 1);
        squash_only += u64::from(outside_main > 0 && unique == 0);
        // A remote-tracking branch is checked out through its local name.
        let local = if branch.remote {
            branch
                .branch
                .split_once('/')
                .map_or(branch.branch.as_str(), |(_, rest)| rest)
        } else {
            branch.branch.as_str()
        };
        report.push(json!({
            "branch": branch.branch,
            "remote": branch.remote,
            "age_days": age_days,
            "committed_at": branch.committed_at,
            "committed": branch.committed,
            "outside_main": outside_main,
            "unique": unique,
            "equivalent": equivalent,
            "worktree_path": worktree_of.get(local),
        }));
    }
    let summary = format!(
        "{} unmerged={} older_than_1d={older_than_one_day} squash_only={squash_only}",
        repo.display(),
        report.len()
    );
    Ok(json!({
        "repo": repo.display().to_string(),
        "main": main,
        "main_commit": main_commit,
        "branches": report,
        "summary": summary,
    }))
}

fn session_ref_from_create_content(content: &Value) -> Option<(String, Option<String>)> {
    let content = content.get("create").unwrap_or(content);
    let session_ref = content.get("session_ref")?.as_str()?.to_owned();
    let native_session_id = content["address"]["native_session_id"]
        .as_str()
        .or_else(|| content["native_session_id"].as_str())
        .or_else(|| content["address"]["nativeSessionId"].as_str())
        .map(str::to_owned);
    Some((session_ref, native_session_id))
}

fn create_effect_is_none(content: &Value) -> bool {
    content.get("effect").and_then(Value::as_str) == Some("none")
}

fn create_error_text(content: &Value) -> Option<String> {
    let object = content.as_object()?;
    let code = object.get("code").and_then(Value::as_str);
    let message = object.get("message").and_then(Value::as_str);
    let correction = object.get("correction").and_then(Value::as_str);
    if code.is_none() && message.is_none() && correction.is_none() {
        return None;
    }
    Some(
        [
            code.map(|value| format!("code: {value}")),
            message.map(|value| format!("message: {value}")),
            correction.map(|value| format!("correction: {value}")),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("; "),
    )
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

const GRAPH_OPERATIONS: &[&str] = &[
    "agent", "ask", "browser", "callback", "deliver", "fallback", "git", "herder", "http", "log",
    "mcp", "now", "phase", "retry", "review", "sleep", "wait",
];

/// A conservative inspection graph. Unknown TypeScript remains one generic
/// code node; only direct calls outside comments and literals become operation nodes.
pub fn definition_graph(name: &str, revision: u64, source: &str) -> Value {
    let mut nodes = vec![json!({
        "id":"code",
        "kind":"code",
        "label":"TypeScript code",
        "opaque":true,
    })];
    let mut edges = Vec::new();
    for (index, (operation, offset)) in direct_workflow_calls(source).into_iter().enumerate() {
        let id = format!("operation-{index}");
        nodes.push(json!({
            "id":id,
            "kind":"operation",
            "operation":operation,
            "source_offset":offset,
        }));
        edges.push(json!({"from":"code","to":id,"kind":"contains"}));
    }
    json!({
        "kind":"definition",
        "workflow":name,
        "revision":revision,
        "nodes":nodes,
        "edges":edges,
        "inspection_only":true,
    })
}

/// Runtime trace without call arguments or values. This keeps secrets and HTTP
/// material out of inspection responses while retaining exact admitted sessions.
pub fn execution_graph(run: &JobRecord) -> Value {
    let metadata = run.metadata.as_ref().unwrap_or(&Value::Null);
    let result = if run.state == JobState::Completed { metadata } else { run.result.as_ref().unwrap_or(&Value::Null) };
    let journal = result["journal"]
        .as_object()
        .or_else(|| metadata["journal"].as_object());
    let pending = result["pending"]
        .as_array()
        .or_else(|| metadata["pending"].as_array());
    let mut calls = BTreeMap::<String, String>::new();
    if let Some(journal) = journal {
        for key in journal.keys() {
            calls.insert(key.clone(), call_kind(key));
        }
    }
    if let Some(pending) = pending {
        for call in pending {
            if let (Some(key), Some(kind)) = (call["key"].as_str(), call["kind"].as_str()) {
                calls.insert(key.to_owned(), kind.to_owned());
            }
        }
    }
    let mut ordered: Vec<_> = calls.into_iter().collect();
    ordered.sort_by(|(left, _), (right, _)| {
        call_sequence(left)
            .cmp(&call_sequence(right))
            .then_with(|| left.cmp(right))
    });
    let mut nodes: Vec<Value> = Vec::new();
    let mut edges = Vec::new();
    for (index, (key, kind)) in ordered.into_iter().enumerate() {
        let dispatch = result["dispatch"]
            .get(&key)
            .or_else(|| metadata["dispatch"].get(&key));
        let mut node = json!({
            "id":format!("call:{key}"),
            "kind":kind,
            "call_key":key,
            "status":match journal.and_then(|journal| journal.get(&key)) {
                Some(receipt) if receipt["ok"] == false => "failed",
                Some(_) => "completed",
                None => "pending",
            },
        });
        if let Some(dispatch) = dispatch
            && let Some(session_ref) = dispatch["session_ref"].as_str()
        {
            node["session_ref"] = json!(session_ref);
            if let Some(native) = dispatch["native_session_id"].as_str() {
                node["native_session_id"] = json!(native);
            }
            if let Some(harness) = dispatch["harness"].as_str() {
                node["harness"] = json!(harness);
            }
            if let Some(remote) = dispatch["remote"].as_bool() {
                node["remote"] = json!(remote);
            }
        }
        if index > 0 {
            edges.push(json!({
                "from":nodes[index - 1]["id"],
                "to":node["id"],
                "kind":"observed_before",
            }));
        }
        nodes.push(node);
    }
    for (index, event) in metadata["events"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        nodes.push(json!({
            "id":format!("event-{index}"),
            "kind":event["kind"],
        }));
    }
    json!({
        "kind":"execution",
        "run_id":run.id,
        "workflow":metadata["workflow"],
        "definition_revision":metadata["definition_revision"],
        "nodes":nodes,
        "edges":edges,
        "inspection_only":true,
    })
}

fn call_sequence(key: &str) -> u64 {
    key.split(':')
        .next()
        .and_then(|value| value.parse().ok())
        .unwrap_or(u64::MAX)
}

fn call_kind(key: &str) -> String {
    key.split_once(':')
        .map_or_else(|| "code".to_owned(), |(_, kind)| kind.to_owned())
}

fn direct_workflow_calls(source: &str) -> Vec<(String, usize)> {
    let bytes = source.as_bytes();
    let mut calls = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\'' | b'"' | b'`' => {
                index = skip_quoted(bytes, index, bytes[index]);
            }
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                index += 2;
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                index += 2;
                while index + 1 < bytes.len() && !(bytes[index] == b'*' && bytes[index + 1] == b'/')
                {
                    index += 1;
                }
                index = (index + 2).min(bytes.len());
            }
            b'/' if regex_starts_at(bytes, index) => {
                index = skip_regex(bytes, index);
            }
            byte if byte == b'_' || byte == b'$' || byte.is_ascii_alphabetic() => {
                let start = index;
                index += 1;
                while index < bytes.len()
                    && (bytes[index] == b'_'
                        || bytes[index] == b'$'
                        || bytes[index].is_ascii_alphanumeric())
                {
                    index += 1;
                }
                let identifier = &source[start..index];
                let mut next = index;
                while bytes.get(next).is_some_and(u8::is_ascii_whitespace) {
                    next += 1;
                }
                if bytes.get(next) == Some(&b'(') && GRAPH_OPERATIONS.contains(&identifier) {
                    calls.push((identifier.to_owned(), start));
                } else if bytes.get(next) == Some(&b'(')
                    && matches!(identifier, "get" | "list" | "set" | "delete")
                    && source[..start].trim_end().ends_with("state.")
                {
                    calls.push((format!("state.{identifier}"), start));
                }
            }
            _ => index += 1,
        }
    }
    calls
}

fn regex_starts_at(bytes: &[u8], index: usize) -> bool {
    bytes[..index]
        .iter()
        .rev()
        .find(|byte| !byte.is_ascii_whitespace())
        .is_none_or(|byte| {
            matches!(
                byte,
                b'=' | b'(' | b'[' | b'{' | b',' | b':' | b';' | b'!' | b'&' | b'|' | b'?'
            )
        })
}

fn skip_regex(bytes: &[u8], mut index: usize) -> usize {
    index += 1;
    let mut character_class = false;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index = (index + 2).min(bytes.len()),
            b'[' => {
                character_class = true;
                index += 1;
            }
            b']' => {
                character_class = false;
                index += 1;
            }
            b'/' if !character_class => {
                index += 1;
                while bytes.get(index).is_some_and(u8::is_ascii_alphabetic) {
                    index += 1;
                }
                return index;
            }
            _ => index += 1,
        }
    }
    index
}

fn skip_quoted(bytes: &[u8], mut index: usize, quote: u8) -> usize {
    index += 1;
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            index = (index + 2).min(bytes.len());
        } else if bytes[index] == quote {
            return index + 1;
        } else {
            index += 1;
        }
    }
    index
}

fn signed_finding(job: &JobRecord) -> bool {
    job.kind == "workflow" && job.request_key.starts_with("coderabbit-fix:github:")
}
fn unstarted_finding(job: &JobRecord) -> bool {
    let metadata = job.metadata.as_ref().unwrap_or(&Value::Null);
    signed_finding(job)
        && (metadata["queued_source"].is_string()
            || (metadata["isolated_policy"].is_string()
                && metadata["native_repair_started"] != true))
}
fn publication_pending(job: &JobRecord) -> bool {
    job.metadata
        .as_ref()
        .is_some_and(|metadata| metadata["publication_pending"].is_object())
}

fn repair_worker(job: &JobRecord) -> Option<(&str, &str)> {
    let worker = job.metadata.as_ref()?.get("repair_worker")?;
    Some((
        worker["native_session_id"].as_str()?,
        worker["key"].as_str()?,
    ))
}

fn worktree_identity(path: &Value) -> Option<String> {
    let path = Path::new(path.as_str()?);
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_dir() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(format!("{}:{}", metadata.dev(), metadata.ino()))
    }
    #[cfg(not(unix))]
    {
        Some(path.canonicalize().ok()?.to_string_lossy().into_owned())
    }
}

fn same_repair_scope(job: &JobRecord, candidate: &Value) -> bool {
    if job.kind != "workflow" || !job.request_key.starts_with("coderabbit-fix:") {
        return false;
    }
    let existing = job.metadata.as_ref().unwrap_or(&Value::Null);
    let same_repo = existing["github"]["repository_id"]
        .as_u64()
        .is_some_and(|id| Some(id) == candidate["github"]["repository_id"].as_u64())
        || existing["args"]["repo"]
            .as_str()
            .zip(candidate["args"]["repo"].as_str())
            .is_some_and(|(left, right)| left.eq_ignore_ascii_case(right));
    let number = |value: &Value| value.as_u64().or_else(|| value.as_str()?.parse().ok());
    let same_pr = same_repo
        && number(&existing["args"]["pr"])
            .is_some_and(|pr| Some(pr) == number(&candidate["args"]["pr"]));
    let same_named_worktree = existing["args"]["worktree"]
        .as_str()
        .is_some_and(|path| Some(path) == candidate["args"]["worktree"].as_str());
    let identity = |metadata: &Value| {
        metadata["worktree_identity"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| worktree_identity(&metadata["args"]["worktree"]))
    };
    same_pr
        || same_named_worktree
        || identity(existing).is_some_and(|id| Some(id) == identity(candidate))
}

fn repair_conflicts(job: &JobRecord, candidate: &Value, automatic: bool) -> bool {
    (!automatic || job.state != JobState::Queued || !signed_finding(job))
        && same_repair_scope(job, candidate)
        && (!job.state.terminal()
            || (job.state == JobState::Interrupted && job.result.is_some())
            || publication_pending(job)
            || repair_worker(job).is_some())
}

fn run_view(job: &JobRecord) -> Value {
    let project = |value: &Value, keys: &[&str]| -> Value {
        value.as_object().map_or(Value::Null, |object| {
            Value::Object(
                keys.iter()
                    .filter_map(|&key| object.get(key).map(|value| (key.to_owned(), value.clone())))
                    .collect(),
            )
        })
    };
    let result = if job.state == JobState::Completed {
        // Completed results are workflow output rather than a replay snapshot.
        let mut output = job.result.clone().unwrap_or(Value::Null);
        if let Some(fields) = output.as_object_mut() {
            fields.remove("source");
        }
        output
    } else {
        job.result.as_ref().map_or(Value::Null, |result| {
            project(result, &["pending", "due_at", "cpu_ms"])
        })
    };
    let metadata = job.metadata.as_ref().map_or(Value::Null, |metadata| {
        project(
            metadata,
            &[
                "workflow",
                "workflow_name",
                "definition_revision",
                "events",
                "args",
                "pending",
                "due_at",
                "armed_waits",
                "cpu_ms",
                "cpu_limit_ms",
                "requested_cpu_limit_ms",
            ],
        )
    });
    let mut value = json!({
        "id": job.id, "kind": job.kind, "request_key": job.request_key, "state": job.state,
        "created_at_ms": job.created_at_ms, "updated_at_ms": job.updated_at_ms,
        "owner_session_id": job.owner_session_id, "progress": job.progress,
        "status_message": job.status_message, "result": result, "metadata": metadata,
        "error": job.error,
    });
    redact_sensitive_json(&mut value, None);
    value
}

fn redact_sensitive_json(value: &mut Value, parent: Option<&str>) {
    match value {
        Value::Array(values) => {
            for value in values {
                redact_sensitive_json(value, parent);
            }
        }
        Value::Object(object) => {
            if object.get("kind").and_then(Value::as_str) == Some("http")
                && let Some(args) = object.get_mut("args")
            {
                *args = json!("[REDACTED]");
            }
            if matches!(parent, Some("cookies")) {
                for value in object.values_mut() {
                    *value = json!("[REDACTED]");
                }
                return;
            }
            for (key, value) in object {
                if matches!(key.as_str(), "secretRef" | "secret_ref") {
                    continue;
                }
                let normalized = key.to_ascii_lowercase().replace('-', "_");
                if normalized.contains("password")
                    || normalized.contains("authorization")
                    || normalized.contains("api_key")
                    || normalized.ends_with("_token")
                    || normalized == "token"
                    || normalized.ends_with("_secret")
                    || (parent == Some("headers") && sensitive_header(key))
                {
                    *value = json!("[REDACTED]");
                } else {
                    redact_sensitive_json(value, Some(key));
                }
            }
        }
        _ => {}
    }
}

impl WorkflowApplication {
    fn list_runs(
        &self,
        workflow: Option<&str>,
        state: Option<&str>,
        limit: Option<u64>,
    ) -> Result<Vec<Value>, &'static str> {
        let mut runs: Vec<_> = self
            .jobs
            .list()
            .map_err(|_| "workflow_store_unavailable")?
            .into_iter()
            .filter(|job| job.kind == "workflow")
            .filter(|job| {
                workflow.is_none_or(|name| {
                    job.metadata
                        .as_ref()
                        .and_then(|metadata| metadata["workflow"].as_str())
                        .map_or_else(
                            || {
                                job.request_key
                                    .split_once(':')
                                    .is_some_and(|(saved, _)| saved == name)
                            },
                            |saved| saved == name,
                        )
                })
            })
            .filter(|job| {
                state.is_none_or(|wanted| {
                    serde_json::to_value(&job.state)
                        .ok()
                        .and_then(|value| value.as_str().map(str::to_owned))
                        .as_deref()
                        == Some(wanted)
                })
            })
            .collect();
        runs.sort_by_key(|job| std::cmp::Reverse(job.updated_at_ms));
        runs.truncate(limit.unwrap_or(100).min(500) as usize);
        Ok(runs.iter().map(run_view).collect())
    }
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
                    expected_revision,
                }) => {
                    let blocks = match self.blocks.list() {
                        Ok(blocks) => blocks,
                        Err(_) => return Some(Self::error("workflow_store_unavailable")),
                    };
                    let composed = compose_source(&blocks, &source);
                    if let Err(error) = validate_source(&composed) {
                        return Some(Self::detailed_error(
                            "workflow_compile_failed",
                            &error.to_string(),
                        ));
                    }
                    if WorkflowRepository::is_builtin_name(&name) {
                        return Some(Self::detailed_error(
                            "workflow_name_reserved",
                            &format!(
                                "names starting with `{BUILTIN_PREFIX}` belong to built-in definitions; save under another name"
                            ),
                        ));
                    }
                    match self
                        .workflows
                        .save_source_with_triggers(&name, &source, expected_revision, triggers)
                    {
                        Ok(definition) => {
                            Some(CallToolResult::structured(json!({"workflow": definition})))
                        }
                        Err(error) if error.kind() == io::ErrorKind::InvalidInput => Some(
                            Self::detailed_error(if error.to_string() == "workflow revision conflict" { "workflow_revision_conflict" } else { "workflow_invalid_definition" }, &error.to_string()),
                        ),
                        Err(_) => Some(Self::error("workflow_store_unavailable")),
                    }
                }
                catalog::Request::Workflow(catalog::Workflow::List { .. }) => self
                    .workflows
                    .list()
                    .ok()
                    // Names only: sources are tens of KB and `get` returns one.
                    .map(|workflows| {
                        let rows: Vec<Value> = workflows
                            .iter()
                            .map(|w| {
                                json!({"name": w.name, "triggers": w.triggers, "builtin": w.builtin, "source_bytes": w.source.len(), "revision":w.revision, "updated_at_ms":w.updated_at_ms})
                            })
                            .collect();
                        CallToolResult::structured(json!({"workflows": rows, "hint": "workflow get {name} returns the source"}))
                    })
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
                    Err(error) => Some(Self::detailed_error(
                        "block_compile_failed",
                        &error.to_string(),
                    )),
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
                catalog::Request::Workflow(catalog::Workflow::Run {
                    instance_ref: _,
                    name,
                    args,
                    limits,
                    request_key,
                }) => {
                    let workflow = match self.workflows.get(&name) {
                        Ok(Some(workflow)) => workflow,
                        Ok(None) => return Some(Self::error("workflow_not_found")),
                        Err(_) => return Some(Self::error("workflow_store_unavailable")),
                    };
                    let job = match self.start_selected_workflow(workflow, args, limits.and_then(|limits| limits.cpu_ms), request_key, false) {
                        Ok(job) => job,
                        Err(code) => return Some(Self::error(code)),
                    };
                    Some(CallToolResult::structured(
                        json!({"run_id": job.id, "status": job.state}),
                    ))
                }
                catalog::Request::Workflow(catalog::Workflow::Status {
                    instance_ref: _,
                    run_id,
                }) => Some(match self.jobs.get(&run_id) {
                    Ok(Some(job)) => {
                        let waits = job.metadata.as_ref().and_then(|m| m.get("armed_waits")).cloned().unwrap_or_else(|| json!([]));
                        let mut run = run_view(&job);
                        run["armed_waits"] = waits;
                        CallToolResult::structured(json!({"run": run}))
                    }
                    Ok(None) => Self::error("workflow_run_not_found"),
                    Err(_) => Self::error("workflow_store_unavailable"),
                }),
                catalog::Request::Workflow(catalog::Workflow::Cancel { run_id, .. }) => {
                    let job = self.jobs.cancel(&run_id).ok().flatten();
                    if job.as_ref().is_some_and(|job| job.state == JobState::Cancelling) {
                        self.abort(&run_id);
                    }
                    job.map(|job| CallToolResult::structured(json!({"run": run_view(&job)})))
                        .or(Some(Self::error("workflow_run_not_found")))
                },
                catalog::Request::Workflow(catalog::Workflow::Trigger { event, .. }) => {
                    match self.trigger_event(&event) {
                        Ok(runs) => Some(CallToolResult::structured(json!({
                            "runs":runs.iter().map(run_view).collect::<Vec<_>>()
                        }))),
                        Err(code) => Some(Self::error(code)),
                    }
                }
                catalog::Request::Workflow(catalog::Workflow::Delete {
                    name, revision, ..
                }) => match self.workflows.delete(&name, revision) {
                    Ok(workflow) => Some(CallToolResult::structured(json!({"workflow":workflow}))),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        Some(Self::error("workflow_not_found"))
                    }
                    Err(error) if error.kind() == io::ErrorKind::InvalidInput => Some(
                        Self::detailed_error("workflow_revision_conflict", &error.to_string()),
                    ),
                    Err(_) => Some(Self::error("workflow_store_unavailable")),
                },
                catalog::Request::Workflow(catalog::Workflow::Revisions { name, .. }) => self
                    .workflows
                    .revisions(&name)
                    .ok()
                    .map(|revisions| CallToolResult::structured(json!({"revisions":revisions})))
                    .or(Some(Self::error("workflow_store_unavailable"))),
                catalog::Request::Workflow(catalog::Workflow::Runs {
                    name, state, limit, ..
                }) => match self.list_runs(name.as_deref(), state.as_deref(), limit) {
                    Ok(runs) => Some(CallToolResult::structured(json!({"runs":runs}))),
                    Err(code) => Some(Self::error(code)),
                },
                catalog::Request::Workflow(catalog::Workflow::Automations { name, .. }) => self
                    .workflows
                    .list_automations(name.as_deref())
                    .ok()
                    .map(|automations| {
                        CallToolResult::structured(json!({"automations":automations}))
                    })
                    .or(Some(Self::error("workflow_store_unavailable"))),
                catalog::Request::Workflow(catalog::Workflow::AutomationUpdate {
                    automation_ref,
                    revision,
                    enabled,
                    ..
                }) => match self
                    .workflows
                    .set_automation(&automation_ref, revision, enabled)
                {
                    Ok(automation) => {
                        Some(CallToolResult::structured(json!({"automation":automation})))
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        Some(Self::error("workflow_automation_not_found"))
                    }
                    Err(error) if error.kind() == io::ErrorKind::InvalidInput => Some(
                        Self::detailed_error(
                            "workflow_automation_revision_conflict",
                            &error.to_string(),
                        ),
                    ),
                    Err(_) => Some(Self::error("workflow_store_unavailable")),
                },
                catalog::Request::Workflow(catalog::Workflow::StateList { name, .. }) => self
                    .workflows
                    .list_state(&name)
                    .ok()
                    .map(|state| CallToolResult::structured(json!({"state":state})))
                    .or(Some(Self::error("workflow_store_unavailable"))),
                catalog::Request::Workflow(catalog::Workflow::StateSet {
                    name,
                    key,
                    value,
                    secret,
                    metadata,
                    revision,
                    request_key,
                    ..
                }) => {
                    let record_receipt = request_key.is_some();
                    let writer_key = request_key.unwrap_or_else(|| {
                        format!(
                            "api:{}",
                            digest(
                                serde_json::to_string(&(&name, &key, &value, secret, &metadata, revision))
                                    .expect("state input serializes")
                                    .as_bytes()
                            )
                        )
                    });
                    match self.workflows.set_state_for_revision(
                        &name,
                        &key,
                        value,
                        secret,
                        metadata,
                        revision,
                        None,
                        &writer_key,
                        None,
                        record_receipt,
                    ) {
                        Ok(state) => Some(CallToolResult::structured(json!({"state":state}))),
                        Err(error) if error.kind() == io::ErrorKind::InvalidInput => Some(
                            Self::detailed_error(
                                "workflow_state_revision_conflict",
                                &error.to_string(),
                            ),
                        ),
                        Err(_) => Some(Self::error("workflow_store_unavailable")),
                    }
                }
                catalog::Request::Workflow(catalog::Workflow::StateDelete {
                    name,
                    key,
                    revision,
                    ..
                }) => match self.workflows.delete_state(&name, &key, revision) {
                    Ok(state) => Some(CallToolResult::structured(json!({"state":state}))),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        Some(Self::error("workflow_state_not_found"))
                    }
                    Err(error) if error.kind() == io::ErrorKind::InvalidInput => Some(
                        Self::detailed_error(
                            "workflow_state_revision_conflict",
                            &error.to_string(),
                        ),
                    ),
                    Err(_) => Some(Self::error("workflow_store_unavailable")),
                },
                catalog::Request::Workflow(catalog::Workflow::Graph {
                    name, run_id, ..
                }) => match (name, run_id) {
                    (Some(name), None) => self
                        .workflows
                        .get(&name)
                        .ok()
                        .flatten()
                        .map(|workflow| {
                            CallToolResult::structured(json!({
                                "graph":definition_graph(
                                    &workflow.name,
                                    workflow.revision,
                                    &workflow.source
                                )
                            }))
                        })
                        .or(Some(Self::error("workflow_not_found"))),
                    (None, Some(run_id)) => self
                        .jobs
                        .get(&run_id)
                        .ok()
                        .flatten()
                        .filter(|run| run.kind == "workflow")
                        .map(|run| {
                            CallToolResult::structured(json!({"graph":execution_graph(&run)}))
                        })
                        .or(Some(Self::error("workflow_run_not_found"))),
                    _ => Some(Self::error("workflow_graph_target_required")),
                },
                catalog::Request::Workflow(catalog::Workflow::VerifiedCodeRabbit {
                    repository_id, comment_id, delivery, args,
                }) => {
                    #[cfg(not(target_os = "linux"))]
                    let result: Result<JobRecord, _> = {
                        let _ = (repository_id, comment_id, delivery, args);
                        Err("coderabbit_isolated_repair_disabled")
                    };
                    #[cfg(target_os = "linux")]
                    let result = self.admit_finding(repository_id, comment_id, delivery, args);
                    match result {
                        Ok(job) => Some(CallToolResult::structured(json!({"run_id": job.id, "status": job.state}))),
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
const __c = (kind, args, key = `${__sequence.value++}:${kind}`) => {
  const raw = JSON.parse(__call(key, kind, JSON.stringify(args)));
  if (raw.done) return raw.ok === false ? Promise.reject(raw.error) : Promise.resolve(raw.value);
  return new Promise(() => {});
};
globalThis.REVIEW_SCHEMA = {
  type: "object",
  additionalProperties: false,
  required: ["verdict", "findings"],
  properties: {
    verdict: { enum: ["approve", "request_changes"] },
    findings: {
      type: "array",
      items: {
        type: "object",
        additionalProperties: false,
        required: ["file", "line", "severity", "message", "fix"],
        properties: {
          file: { type: "string" },
          line: { type: "integer", minimum: 1 },
          severity: { enum: ["blocker", "major", "minor"] },
          message: { type: "string" },
          fix: { type: "string" }
        }
      }
    }
  }
};
const agent = (harness, model) => ({ ask: (prompt, options = {}) => harness === "deepseek" && (options.tools || options.finalSchema) ? __c("agent.ask", { harness, model, prompt, options }) : ask(prompt, { ...options, harness, model }) });
const sleep = value => __c("sleep", { value });
const wait = condition => __c("wait", condition);
const mcp = (target, tool, args) => __c("mcp", { target, tool, args });
const git = operation => __c("git", operation);
const herder = (tool, args) => __c("herder", { tool, args });
const http = request => __c("http", request);
const browser = (target, tool, args) => __c("browser", { target, tool, args });
const state = {
  get: key => __c("state.get", { key }),
  list: () => __c("state.list", {}),
  set: (key, value, options = {}) => __c("state.set", { key, value, ...options }),
  delete: (key, revision) => __c("state.delete", { key, revision }),
};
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
const ask = async (prompt, options = {}, schemaConstraint) => {
  const askKey = __stableAskKeys ? `${__sequence.value++}:agent.ask` : null;
  const steps = options.route && options.route.length ? options.route : [options];
  const mutating = options.mutating === true;
  const route = mutating ? steps.slice(0, 1) : steps;
  let previous = null;
  let lastError;
  const legacyErrors = [];
  for (const [index, step] of route.entries()) {
    for (let attempt = 1; ; attempt++) {
      const key = askKey === null
        ? `${__sequence.value++}:agent.ask`
        : index === 0 && attempt === 1 ? askKey : `${askKey}:${index}:${attempt}`;
      try {
        const value = await __c("agent.ask", {
          harness: step.harness ?? null, model: step.model ?? null, instance: step.instance ?? null,
          cwd: step.cwd ?? null, prompt, timeout_ms: mutating ? null : step.timeoutMs ?? options.timeoutMs ?? null,
          max_ms: mutating ? null : step.maxMs ?? options.maxMs ?? null, effort: step.effort ?? options.effort ?? null,
          options_effort: options.effort ?? null, schema: options.schema ?? null, schema_constraint: schemaConstraint,
          schema_retries: step.schemaRetries ?? options.schemaRetries ?? 2,
          retries: step.retries ?? options.retries ?? null, backoff_ms: step.backoffMs ?? options.backoffMs ?? null,
          attempt, has_fallback: index + 1 < route.length, continue_key: previous,
          ...(mutating ? { mutating: true } : {})
        }, key);
        if (legacyErrors.length) await log({ ask: "recovered", instance: step.instance ?? null, model: step.model ?? null, attempt, after: legacyErrors });
        return value;
      } catch (error) {
        previous = key;
        lastError = String(error);
        if (lastError.startsWith("workflow_ask:")) {
          const failure = JSON.parse(lastError.slice("workflow_ask:".length));
          lastError = failure.error;
          if (mutating) throw new Error(lastError);
          if (failure.action === "retry") continue;
          if (failure.action === "fail") throw new Error(lastError);
          if (failure.action === "model_fallback" && !/^gpt-/i.test(route[index + 1]?.model ?? "")) throw new Error(lastError);
        } else if (askKey === null) {
          // Raw errors predate stable keys and consumed sleep/log journal entries.
          previous = null;
          legacyErrors.push(`${step.instance ? step.instance + "/" : ""}${step.model ?? "default"}#${attempt}: ${lastError}`);
          if (!mutating && attempt <= (step.retries ?? options.retries ?? 0)) {
            const backoffMs = step.backoffMs ?? options.backoffMs ?? 0;
            if (backoffMs > 0) await sleep(backoffMs * attempt);
            continue;
          }
        } else if (mutating || !lastError.startsWith("schema")) {
          throw new Error(lastError);
        }
        break;
      }
    }
  }
  throw new Error(legacyErrors.length ? `ask failed on every route step: ${legacyErrors.join("; ")}` : lastError);
};
const mergeReviews = reviews => {
  const findings = reviews.flatMap(review => review.findings || []);
  const requestsChanges = reviews.some(review => review.verdict === "request_changes");
  return { verdict: findings.length || requestsChanges ? "request_changes" : "approve", findings };
};
const REVIEW_SCHEMA = {
  type: "object",
  additionalProperties: false,
  required: ["verdict", "findings"],
  properties: {
    verdict: { enum: ["approve", "request_changes"] },
    findings: {
      type: "array",
      items: {
        type: "object",
        additionalProperties: false,
        required: ["file", "line", "severity", "message", "fix"],
        properties: {
          file: { type: "string" },
          line: { type: "integer" },
          severity: { enum: ["blocker", "major", "minor"] },
          message: { type: "string" },
          fix: { type: "string" }
        }
      }
    }
  }
};
const review = async ({ path, base, head, files, focus, acceptance, route, schema, mode = "bounded" }) => {
  if (mode !== "bounded" && mode !== "full") throw new Error(`unsupported review mode: ${mode}`);
  const selected = files && files.length ? files : undefined;
  const diff = await git({ op: "diff", path, base, head, files: selected, max_bytes: 120000, full: mode === "full" });
  const reviewRoute = (route ?? [{ model: "gpt-6.2-sol" }]).map(step =>
    mode === "full" && step.effort == null ? { ...step, effort: "high" } : step
  );
  const additionalConstraints = schema == null ? "" : ` Also satisfy these constraints: ${JSON.stringify(schema)}`;
  const askOne = async part => {
    if (part.truncated) {
      throw new Error(`${mode} review input is truncated for ${part.files.map(file => file.path).join(", ")}`);
    }
    const result = await ask(
      `Worktree: ${path}\nReview ONLY these ${mode === "full" ? "touched files" : "diff hunks"}: ${part.files.map(file => file.path).join(", ")}\n\n${part.diff}\n\nFocus: ${focus}\nAcceptance: ${acceptance}\nDo not change anything or explore other files. You may open only the listed files for context. Return the review schema object.${additionalConstraints}`,
      { schema: globalThis.REVIEW_SCHEMA, route: reviewRoute.map(step =>
        step.cwd == null && step.instance == null ? { ...step, cwd: path } : step
      ) },
      schema ?? undefined
    );
    const allowed = new Set(part.files.map(file => file.path));
    const dropped = result.findings.filter(finding => !allowed.has(finding.file));
    if (dropped.length) await log({ review: "dropped_out_of_scope_findings", files: dropped.map(finding => finding.file) });
    const findings = result.findings.filter(finding => allowed.has(finding.file));
    return {
      verdict: result.verdict === "request_changes" || findings.length ? "request_changes" : "approve",
      findings,
    };
  };
  if (!diff.truncated) return askOne(diff);
  const parts = [];
  for (const file of diff.files) {
    const part = await git({ op: "diff", path, base: diff.base_commit, head: diff.head_commit, files: [file.path], max_bytes: 120000, full: mode === "full" });
    parts.push({ files: [file], diff: part.diff, truncated: part.truncated });
  }
  return mergeReviews(await Promise.all(parts.map(askOne)));
};
globalThis.Date = undefined;
globalThis.fetch = undefined;
globalThis.setTimeout = undefined;
globalThis.setInterval = undefined;
globalThis.clearTimeout = undefined;
globalThis.clearInterval = undefined;
Math.random = undefined;
"#;

/// One replay step: `args` is what `main` receives; a missing journal entry suspends the step.
pub fn run_step(source: &str, journal: &Journal, args: &Value) -> StepResult {
    run_step_with_ask_keys(source, journal, args, true)
}

fn run_step_with_ask_keys(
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
    )
}
fn run_step_interruptible(
    source: &str,
    journal: &Journal,
    args: &Value,
    stable_ask_keys: bool,
    cancelled: Arc<AtomicBool>,
    cpu: Option<(u64, Arc<AtomicU64>)>,
) -> StepResult {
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
        ctx.globals()
            .set("__stableAskKeys", stable_ask_keys)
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
            PRELUDE,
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
    match result {
        Err(error) => StepResult::Failed(error),
        Ok((Some(error), _)) => StepResult::Failed(error),
        Ok((None, Some(value))) => StepResult::Completed(value),
        // No result and nothing pending means main returned undefined: the run is complete.
        Ok((None, None)) => {
            let pending = state
                .lock()
                .expect("workflow host state is not poisoned")
                .pending
                .clone();
            if pending.is_empty() {
                StepResult::Completed(Value::Null)
            } else {
                StepResult::Suspended(pending)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::identity::{PrincipalId, VerifiedPrincipal};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn run_view_excludes_internal_replay_and_unknown_fields() {
        let job = JobRecord {
            id: "run".into(),
            kind: "workflow".into(),
            request_key: "key".into(),
            state: JobState::Waiting,
            created_at_ms: 1,
            updated_at_ms: 2,
            owner_session_id: None,
            progress: 10,
            status_message: None,
            error: None,
            result: Some(
                json!({"source":"code", "journal":{"0:mcp":{"value":"secret-result"}}, "pending":[], "future_private":"secret-future"}),
            ),
            metadata: Some(
                json!({"workflow":"example", "source":"code", "journal":{"0:mcp":{"value":"secret-metadata"}}, "events":[], "future_private":"secret-future"}),
            ),
        };
        let original = job.clone();
        let view = run_view(&job);
        let text = view.to_string();
        assert!(!text.contains("secret-"), "{text}");
        assert!(view["result"].get("journal").is_none());
        assert!(view["metadata"].get("journal").is_none());
        assert_eq!(view["metadata"]["workflow"], "example");
        assert_eq!(view["result"]["pending"], json!([]));
        assert_eq!(job, original);

        let completed = JobRecord {
            state: JobState::Completed,
            result: Some(json!({"answer": 42, "source": "secret-source"})),
            ..job
        };
        let view = run_view(&completed);
        assert_eq!(view["result"], json!({"answer": 42}));
        assert!(view["metadata"].get("journal").is_none());
    }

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
            run_step(source, &journal, &Value::Null),
            StepResult::Suspended(vec![PendingCall {
                key: "0:now".into(),
                kind: "now".into(),
                args: json!({})
            },])
        );
        add(&mut journal, "0:now", json!(1));
        assert_eq!(
            run_step(source, &journal, &Value::Null),
            StepResult::Suspended(vec![PendingCall {
                key: "1:mcp".into(),
                kind: "mcp".into(),
                args: json!({"target":"target","tool":"one","args":{}})
            },])
        );
        add(&mut journal, "1:mcp", json!(2));
        assert_eq!(
            run_step(source, &journal, &Value::Null),
            StepResult::Suspended(vec![PendingCall {
                key: "2:sleep".into(),
                kind: "sleep".into(),
                args: json!({"value":10})
            },])
        );
        add(&mut journal, "2:sleep", Value::Null);
        assert_eq!(
            run_step(source, &journal, &Value::Null),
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
            run_step(source, &journal, &Value::Null),
            StepResult::Completed(json!([1, 2, null, 4, 5]))
        );
    }

    #[test]
    fn resource_source_contract_is_exposed_without_enabling_it() {
        let source = "export const on = { resource: { target: 'bezbrowser', uri: 'bezbrowser://chat/inbox/browser' } }; export default async function main() { return await wait({ kind: 'mcpResource', target: 'bezbrowser', uri: 'bezbrowser://chat/inbox/browser' }); }";
        let trigger = workflow_triggers_from_source(source).unwrap();
        assert_eq!(
            serde_json::to_value(&trigger[0]).unwrap()["resource"]["target"],
            "bezbrowser"
        );
        assert_eq!(
            serde_json::to_value(&trigger[0]).unwrap()["resource"]["uri"],
            "bezbrowser://chat/inbox/browser"
        );
        assert!(
            workflow_triggers_from_source("export const on = { resource: { target: 'x' } };")
                .is_none()
        );
        validate_source(source).unwrap();
        assert!(validate_source("export default async function main() { const request: WorkflowResourceWait = { kind: 'mcpResource', target: 1, uri: 'x' }; return wait(request); }").is_err());
        let dir = tempfile::tempdir().unwrap();
        let blocks = BlockRepository::open(dir.path().join("blocks.json"))
            .unwrap()
            .list()
            .unwrap();
        for name in ["resource.wait", "bezbrowser.waitInbox"] {
            let block = blocks.iter().find(|block| block.name == name).unwrap();
            validate_fragment(&block_declaration(&block.signature).unwrap(), &block.source)
                .unwrap();
        }
        let generic = blocks
            .iter()
            .find(|block| block.name == "resource.wait")
            .unwrap();
        assert!(generic.source.contains("mcpResource"));
        let example = builtin_workflows()
            .into_iter()
            .find(|workflow| workflow.name == "example.bezbrowser-inbox")
            .unwrap();
        validate_source(&compose_source(&blocks, &example.source)).unwrap();
        let schema = schemars::schema_for!(catalog::WorkflowTrigger);
        let schema = serde_json::to_value(schema).unwrap();
        assert!(schema.to_string().contains("WorkflowResourceTrigger"));
        assert!(
            builtin_workflows()
                .iter()
                .any(|workflow| workflow.name == "example.bezbrowser-inbox"
                    && workflow.triggers.is_none())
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
                resource: None,
            }])
        );
    }

    #[test]
    fn definition_crud_keeps_exact_revisions_and_separate_automations() {
        let directory = tempfile::tempdir().unwrap();
        let repository = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
        let first_source = "export const on = { webhook: { source: 'github', event: 'push' } };\nexport default async function main() { return '  exact  '; }\n";
        let first = repository
            .save_source("release", first_source, None)
            .unwrap();
        assert_eq!(first.source, first_source);
        assert_eq!(first.revision, 1);
        let automation = repository
            .list_automations(Some("release"))
            .unwrap()
            .remove(0);
        assert!(automation.enabled);
        assert_eq!(automation.workflow, "release");

        repository
            .set_automation(&automation.automation_ref, automation.revision, false)
            .unwrap();
        let second_source = "export default async function main() { return 'changed'; }\n";
        let second = repository
            .save_source("release", second_source, Some(first.revision))
            .unwrap();
        assert_eq!(second.revision, 2);
        assert_eq!(repository.revisions("release").unwrap().len(), 2);
        assert_eq!(
            repository
                .save_source("release", second_source, Some(second.revision))
                .unwrap()
                .revision,
            second.revision
        );
        assert_eq!(repository.revisions("release").unwrap().len(), 2);
        assert!(
            repository
                .list_automations(Some("release"))
                .unwrap()
                .is_empty()
        );
        assert!(repository.save_source("release", "bad", Some(1)).is_err());

        repository.delete("release", second.revision).unwrap();
        assert!(repository.get("release").unwrap().is_none());
        assert_eq!(
            repository.revisions("release").unwrap()[0].source,
            first_source
        );
    }

    #[test]
    fn cron_automation_claim_survives_restart_and_fires_once() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("workflows.json");
        let repository = WorkflowRepository::open(&path).unwrap();
        repository
            .save_source(
                "scheduled",
                "export const on = { cron: '* * * * *' };\nexport default async function main() { return 'ok'; }",
                None,
            )
            .unwrap();
        let automation = repository
            .list_automations(Some("scheduled"))
            .unwrap()
            .remove(0);
        let due = automation.next_fire_at_ms.unwrap();
        drop(repository);

        let reopened = WorkflowRepository::open(path).unwrap();
        let claimed = reopened.claim_due_cron(due).unwrap();
        assert_eq!(claimed.len(), 1);
        let occurrence = &claimed[0];
        assert_eq!(occurrence.automation_ref, automation.automation_ref);
        assert_eq!(occurrence.scheduled_at_ms, due);
        let jobs = JobRegistry::open(directory.path().join("jobs.json")).unwrap();
        reopened.admit_cron(occurrence, &jobs, |_| Some(cron_test_run(occurrence))).unwrap();
        assert!(reopened.claim_due_cron(due).unwrap().is_empty());
    }

    #[test]
    fn legacy_typescript_array_migrates_and_probe_leaves_store_unchanged() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("owner.workflows.json");
        let legacy = br#"[{"name":"demo","source":"export default async function main() {}","updatedAt":"2026-12-10T00:00:00.000Z"}]"#;
        fs::write(&path, legacy).unwrap();
        WorkflowRepository::check_store(&path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), legacy);
        assert!(!path.with_extension("workflows.lock").exists());

        let repository = WorkflowRepository::open(&path).unwrap();
        let definition = repository.get("demo").unwrap().unwrap();
        assert_eq!(definition.updated_at_ms, 1796860800000);
        let migrated = fs::read(&path).unwrap();
        assert!(serde_json::from_slice::<Vec<serde_json::Value>>(&migrated).is_err());
        WorkflowRepository::check_store(&path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), migrated);
    }

    #[test]
    fn upgraded_store_refuses_legacy_rust_writers() {
        #[derive(Deserialize)]
        struct LegacyFile {
            #[serde(default)]
            workflows: Vec<WorkflowDefinition>,
        }
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("owner.workflows.json");
        fs::write(&path, br#"{"workflows":[],"state_revisions":{"demo":3}}"#).unwrap();
        let repository = WorkflowRepository::open(&path).unwrap();
        let legacy = serde_json::from_slice::<LegacyFile>(&fs::read(&path).unwrap());
        assert!(legacy.map(|file| file.workflows).is_err());
        assert_eq!(repository.read().unwrap().state_revisions.get("demo"), Some(&3));
    }

    #[cfg(unix)]
    #[test]
    fn workflow_store_and_lock_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("owner.workflows.json");
        let lock = path.with_extension("workflows.lock");
        fs::write(&path, br#"{"workflows":[]}"#).unwrap();
        fs::write(&lock, []).unwrap();
        for file in [&path, &lock] {
            fs::set_permissions(file, fs::Permissions::from_mode(0o666)).unwrap();
        }
        let repository = WorkflowRepository::open(&path).unwrap();
        repository.save_source("demo", "export default async function main() {}", None).unwrap();
        for file in [&path, &lock] {
            assert_eq!(fs::metadata(file).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn reordering_triggers_preserves_the_disabled_schedule() {
        let directory = tempfile::tempdir().unwrap();
        let repo = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
        let source = "export default async function main() { return 1; }";
        let triggers = |first, second| serde_json::from_value(json!([{"cron":first}, {"cron":second}])).unwrap();
        let first = repo.save_source_with_triggers("sample", source, None, Some(triggers("1 * * * *", "2 * * * *"))).unwrap();
        let old = repo.list_automations(Some("sample")).unwrap().into_iter().find(|row| row.trigger.cron.as_deref() == Some("1 * * * *")).unwrap();
        repo.set_automation(&old.automation_ref, old.revision, false).unwrap();
        repo.save_source_with_triggers("sample", source, Some(first.revision), Some(triggers("2 * * * *", "1 * * * *"))).unwrap();
        let rows = repo.list_automations(Some("sample")).unwrap();
        assert_eq!(rows.len(), 2);
        for row in rows {
            assert_eq!(row.enabled, row.trigger.cron.as_deref() == Some("2 * * * *"));
        }
    }

    #[test]
    fn legacy_cron_requires_explicit_activation() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("workflows.json");
        fs::write(&path, json!({"workflows":[{
            "name":"sample", "source":"export const on = {cron: '* * * * *'}; export default async function main() {}", "builtin":false
        }]}).to_string()).unwrap();
        let repo = WorkflowRepository::open(path).unwrap();
        let row = repo.list_automations(Some("sample")).unwrap().remove(0);
        assert!(!row.enabled);
        assert_eq!(row.next_fire_at_ms, None);
        assert!(repo.set_automation(&row.automation_ref, row.revision, true).unwrap().next_fire_at_ms.is_some());
    }

    #[test]
    fn legacy_mixed_trigger_keeps_webhook_without_arming_cron() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("workflows.json");
        fs::write(&path, json!({"workflows":[{
            "name":"sample", "source":"export const on = {cron: '* * * * *', webhook: {provider: 'github', event: 'push'}}; async function main() {}", "builtin":false
        }]}).to_string()).unwrap();
        let repo = WorkflowRepository::open(path.clone()).unwrap();
        let row = repo.list_automations(Some("sample")).unwrap().remove(0);
        assert!(row.trigger.webhook.is_some());
        assert!(row.enabled);
        assert_eq!(row.next_fire_at_ms, None);
        assert_eq!(repo.webhook_workflows(&json!({"source":"github","event":"push"})).unwrap().len(), 1);
        let repo = WorkflowRepository::open(path).unwrap();
        assert_eq!(repo.list_automations(Some("sample")).unwrap(), vec![row.clone()]);
        let definition = repo.get("sample").unwrap().unwrap();
        repo.save_source("sample", &definition.source.replace("* * * * *", "*/5 * * * *"), Some(definition.revision)).unwrap();
        let edited = repo.list_automations(Some("sample")).unwrap().remove(0);
        assert_eq!(edited.next_fire_at_ms, None);
        assert!(repo.set_automation(&edited.automation_ref, edited.revision, true).unwrap().next_fire_at_ms.is_some());
    }

    #[tokio::test]
    async fn cron_and_manual_admissions_are_disjoint() {
        let directory = tempfile::tempdir().unwrap();
        let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let source = "export const on = {cron: '* * * * *'}; async function main() { return 42; }";
        app.workflows.save_source("sample", source, Some(0)).unwrap();
        let mut file = app.workflows.read().unwrap();
        let due = unix_ms();
        file.automations[0].next_fire_at_ms = Some(due);
        app.workflows.write(&file).unwrap();
        let occurrence = app.workflows.claim_due_cron(due).unwrap().remove(0);
        let event = occurrence.event();
        let manual = app.admit_workflow_run("sample".into(), source.into(), event.clone(), None, None, None).unwrap();
        app.tick_cron_automations();
        let automation = app.workflows.list_automations(Some("sample")).unwrap().remove(0);
        let cron_id = automation.last_run_id.unwrap();
        assert_ne!(cron_id, manual.id);
        assert_eq!(app.admit_workflow_run("sample".into(), source.into(), event, None, None, None).unwrap().id, manual.id);
        assert_eq!(terminal(&app, &cron_id).await.result, Some(json!(42)));
        assert_eq!(terminal(&app, &manual.id).await.result, Some(json!(42)));
    }

    #[test]
    fn legacy_definition_is_migrated_to_revision_and_automation_records() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("workflows.json");
        fs::write(
            &path,
            serde_json::to_vec(&json!({"workflows":[{
                "name":"legacy-hook",
                "source":"export const on = { webhook: { source: 'test', event: 'push' } };\nexport default async function main() { return 'ok'; }",
                "triggers":[{"webhook":{"source":"test","event":"push"},"cron":null}],
                "builtin":false
            }]}))
            .unwrap(),
        )
        .unwrap();

        let repository = WorkflowRepository::open(path).unwrap();
        assert_eq!(repository.revisions("legacy-hook").unwrap().len(), 1);
        assert_eq!(
            repository
                .list_automations(Some("legacy-hook"))
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn state_is_revisioned_idempotent_and_redacted_after_reopen() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("workflows.json");
        let repository = WorkflowRepository::open(&path).unwrap();
        let first = repository
            .set_state(
                "release",
                "cursor",
                json!({"sha":"abc"}),
                false,
                Some(json!({"source":"github"})),
                None,
                Some("run-1"),
                "run-1:0:state.set",
            )
            .unwrap();
        let replay = repository
            .set_state(
                "release",
                "cursor",
                json!({"sha":"abc"}),
                false,
                Some(json!({"source":"github"})),
                None,
                Some("run-1"),
                "run-1:0:state.set",
            )
            .unwrap();
        assert_eq!(replay.revision, first.revision);
        repository
            .set_state(
                "release",
                "token",
                json!("never-return-this"),
                true,
                None,
                None,
                Some("run-2"),
                "run-2:0:state.set",
            )
            .unwrap();

        let reopened = WorkflowRepository::open(path).unwrap();
        let state = reopened.list_state("release").unwrap();
        assert_eq!(state[0].value, Some(json!({"sha":"abc"})));
        assert_eq!(state[0].last_writer_run.as_deref(), Some("run-1"));
        assert_eq!(state[1].value, None);
        assert!(state[1].redacted);
        assert!(state[1].secret_ref.is_some());
        assert!(
            !serde_json::to_string(&state)
                .unwrap()
                .contains("never-return-this")
        );
    }

    #[tokio::test]
    async fn invalid_cron_is_not_reported_as_revision_conflict() {
        let directory = tempfile::tempdir().unwrap();
        let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let response = app.call(&principal(), catalog::Request::Workflow(catalog::Workflow::Save { instance_ref:None, name:"invalid".into(), source:"export const on = {cron:'invalid'}; async function main() {}".into(), triggers:None, expected_revision:Some(0) })).await.unwrap();
        assert_eq!(response.structured_content.unwrap()["code"], "workflow_invalid_definition");
    }

    #[tokio::test]
    async fn manual_run_attempts_are_distinct_but_retries_are_idempotent() {
        let directory = tempfile::tempdir().unwrap();
        let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let source = "async function main() { return 1; }";
        let first = app.start_run_with_request_key("sample".into(), source.into(), json!({}), None, Some("attempt-1".into())).unwrap();
        let retry = app.start_run_with_request_key("sample".into(), source.into(), json!({}), None, Some("attempt-1".into())).unwrap();
        let next = app.start_run_with_request_key("sample".into(), source.into(), json!({}), None, Some("attempt-2".into())).unwrap();
        assert_eq!(first.id, retry.id);
        assert_ne!(first.id, next.id);
        assert!(app.start_run_with_request_key("sample".into(), source.into(), json!({"changed":true}), None, Some("attempt-1".into())).is_err());
    }

    #[tokio::test]
    async fn webhook_disabled_after_selection_cannot_admit_a_run() {
        let directory = tempfile::tempdir().unwrap();
        let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let source = "export const on = { webhook: { source: 'test', event: 'push' } }; async function main() {}";
        app.workflows.save_source("sample", source, Some(0)).unwrap();
        let event = json!({"source":"test","event":"push"});
        let selected = app.workflows.webhook_workflows(&event).unwrap().remove(0);
        let automation = app.workflows.list_automations(Some("sample")).unwrap().remove(0);
        app.workflows.set_automation(&automation.automation_ref, automation.revision, false).unwrap();
        assert_eq!(app.start_selected_workflow(selected, event, None, None, true).unwrap_err(), "workflow_webhook_disabled");
    }

    #[tokio::test]
    async fn webhook_uses_one_definition_and_trigger_snapshot() {
        let directory = tempfile::tempdir().unwrap();
        let repo = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
        let source = "export const on = {webhook:{source:'test',event:'push'}}; async function main() { return 'old'; }";
        let first = repo.save_source("sample", source, Some(0)).unwrap();
        let snapshot = repo.webhook_workflows(&json!({"source":"test","event":"push"})).unwrap();
        repo.save_source("sample", "export const on = {webhook:{source:'test',event:'release'}}; async function main() { return 'new'; }", Some(first.revision)).unwrap();
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot[0].source, source);
        assert!(repo.webhook_workflows(&json!({"source":"test","event":"push"})).unwrap().is_empty());
    }

    #[tokio::test]
    async fn admitted_workflow_without_snapshot_recovers_after_restart() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("owner.db");
        let app = WorkflowApplication::open(&database).unwrap();
        let source = compile_workflow("async function main() { return 42; }").unwrap();
        let run = app.jobs.admit("workflow", "admitted", None, Some(json!({"workflow":"sample","source":source,"args":null,"stable_ask_keys":true})), |_| false).unwrap().0;
        drop(app);
        let reopened = WorkflowApplication::open(&database).unwrap();
        reopened.tick();
        let result = terminal(&reopened, &run.id).await;
        assert_eq!(result.state, JobState::Completed);
        assert_eq!(result.result, Some(json!(42)));
    }

    #[tokio::test]
    async fn redaction_handles_many_occurrences_with_absent_patterns() {
        let text = "a".repeat(262_144);
        let result = response_redactor(&["a".into(), "not-present".into()])(text);
        assert!(result.len() <= HTTP_RESPONSE_LIMIT);
        assert!(!result.contains('a'));
    }

    #[tokio::test]
    async fn decoded_json_never_exposes_escaped_secret() {
        let directory = tempfile::tempdir().unwrap();
        let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let run = app.jobs.admit("workflow", "escaped", None, Some(json!({"workflow":"sample"})), |_| false).unwrap().0;
        let response = RawHttpResponse { status:200, headers:BTreeMap::new(), cookies:vec![], text:r#"{"echo":"\u0073ecret"}"#.into(), secrets:vec!["secret".into()] };
        assert!(!app.project_http_response(&run.id, "0:http", None, response).unwrap().to_string().contains("secret"));
    }

    #[tokio::test]
    async fn recreated_automation_rejects_stale_revision() {
        let directory = tempfile::tempdir().unwrap();
        let repo = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
        let source = "export const on = {cron: '* * * * *'}; async function main() {}";
        let first = repo.save_source("sample", source, Some(0)).unwrap();
        let automation = repo.list_automations(Some("sample")).unwrap().remove(0);
        repo.delete("sample", first.revision).unwrap();
        repo.save_source("sample", source, Some(0)).unwrap();
        assert!(repo.set_automation(&automation.automation_ref, automation.revision, false).is_err());
    }

    #[tokio::test]
    async fn deleted_state_revision_and_receipt_survive_restart() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("owner.db");
        let app = WorkflowApplication::open(&database).unwrap();
        let run = app.jobs.admit("workflow", "deletion", None, Some(json!({"workflow":"sample"})), |_| false).unwrap().0;
        let first = app.workflows.set_state("sample", "cursor", json!(1), false, None, Some(0), None, "set-1").unwrap();
        let call = PendingCall { key:"0:state.delete".into(), kind:"state.delete".into(), args:json!({"key":"cursor","revision":first.revision}) };
        assert_eq!(app.execute_state(&run.id, &call).unwrap(), Value::Null);
        drop(app);
        let reopened = WorkflowApplication::open(&database).unwrap();
        assert_eq!(reopened.execute_state(&run.id, &call).unwrap(), Value::Null);
        let next = reopened.workflows.set_state("sample", "cursor", json!(2), false, None, Some(0), None, "set-2").unwrap();
        assert!(next.revision > first.revision);
        assert!(reopened.workflows.delete_state("sample", "cursor", first.revision).is_err());
        assert!(reopened.workflows.delete_state("sample", "absent", 1).is_err());
    }

    #[tokio::test]
    async fn credentials_require_https_before_dispatch() {
        for field in ["headers", "cookies", "body", "query"] {
            let mut input = json!({"url":"http://example.com/"});
            input[field] = match field {
                "headers" => json!({"authorization":"bearer"}),
                "cookies" => json!({"sid":"cookie"}),
                "body" => json!({"secretRef":"test"}),
                _ => json!({"key":{"secretRef":"test"}}),
            };
            let request = serde_json::from_value(input).unwrap();
            assert!(materialize_http_request(request, |_| Ok("secret".into()), false).is_err(), "{field}");
        }
    }

    #[tokio::test]
    async fn safe_http_retries_timeout_but_mutation_does_not() {
        for (method, expected) in [("GET", 2), ("POST", 1)] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let mut sockets = Vec::new();
                while let Ok(Ok((socket, _))) = tokio::time::timeout(Duration::from_millis(250), listener.accept()).await { sockets.push(socket); }
                sockets.len()
            });
            let request = serde_json::from_value(json!({"url":format!("http://{address}/"),"method":method,"retries":1,"timeoutMs":50})).unwrap();
            let _ = execute_http_request(request, |_| Err("unused".into()), true).await;
            assert_eq!(server.await.unwrap(), expected, "{method}");
        }
    }

    #[test]
    fn workflow_local_state_name_does_not_collide_with_facade() {
        let compiled = compile_workflow("const state = 17; export default async function main() { return state; }").unwrap();
        assert_eq!(run_step(&compiled, &Journal::new(), &Value::Null), StepResult::Completed(json!(17)));
        let compiled = compile_workflow("export default async function main() { return await state.get('key'); }").unwrap();
        assert!(matches!(run_step(&compiled, &Journal::new(), &Value::Null), StepResult::Suspended(_)));
    }

    #[test]
    fn completed_execution_graph_uses_engine_journal() {
        let run = JobRecord { id:"run".into(), kind:"workflow".into(), request_key:"key".into(), state:JobState::Completed, created_at_ms:1, updated_at_ms:2, owner_session_id:None, progress:100, status_message:None, result:Some(json!({"journal":{}})), metadata:Some(json!({"journal":{"0:http":{"ok":true,"value":null},"1:http":{"ok":false,"error":"HTTP transport failed"}},"workflow":"sample"})), error:None };
        assert_eq!(execution_graph(&run)["nodes"][0]["kind"], "http");
        assert_eq!(execution_graph(&run)["nodes"][1]["status"], "failed");
    }

    #[tokio::test]
    async fn legacy_invalid_cron_does_not_prevent_owner_startup() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("workflows.json");
        fs::write(&path, serde_json::to_vec(&json!({"workflows":[{"name":"legacy","source":"async function main() {}","triggers":[{"cron":"invalid","webhook":null}],"revision":1,"updated_at_ms":1,"builtin":false}]})).unwrap()).unwrap();
        let repository = WorkflowRepository::open(path).unwrap();
        assert!(repository.get("legacy").unwrap().is_some());
        let automation = &repository.list_automations(Some("legacy")).unwrap()[0];
        assert!(!automation.enabled);
        assert!(automation.next_fire_at_ms.is_none());
        assert!(automation.diagnostic.as_deref().is_some_and(|message| message.contains("cron")));
    }

    #[tokio::test]
    async fn cron_due_is_not_lost_before_run_admission() {
        let directory = tempfile::tempdir().unwrap();
        let repo = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
        let source = "export const on = {cron: '* * * * *'}; async function main() {}";
        repo.save_source("sample", source, Some(0)).unwrap();
        let scheduled = repo.list_automations(Some("sample")).unwrap()[0].next_fire_at_ms.unwrap();
        assert_eq!(repo.claim_due_cron(scheduled).unwrap().len(), 1);
        assert_eq!(repo.claim_due_cron(scheduled).unwrap().len(), 1);
    }

    fn cron_test_run(occurrence: &CronOccurrence) -> JobRecord {
        JobRecord {
            id: "run".into(),
            kind: "workflow".into(),
            request_key: "key".into(),
            state: JobState::Completed,
            created_at_ms: 1,
            updated_at_ms: 1,
            owner_session_id: None,
            progress: 100,
            status_message: None,
            result: None,
            metadata: Some(json!({
                "args": occurrence.event(),
                "definition_revision": occurrence.definition_revision,
                "cron_automation_revision": occurrence.automation_revision,
            })),
            error: None,
        }
    }

    #[tokio::test]
    async fn cron_tick_admits_and_acknowledges_the_same_occurrence_once() {
        let directory = tempfile::tempdir().unwrap();
        let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let source = "export const on = {cron: '* * * * *'}; async function main() { return 42; }";
        app.workflows.save_source("sample", source, Some(0)).unwrap();
        let mut file = app.workflows.read().unwrap();
        let due = unix_ms();
        file.automations[0].next_fire_at_ms = Some(due);
        app.workflows.write(&file).unwrap();

        app.tick_cron_automations();
        app.tick_cron_automations();
        let jobs = app.jobs.list().unwrap();
        assert_eq!(jobs.len(), 1);
        let automation = app.workflows.list_automations(Some("sample")).unwrap().remove(0);
        assert_eq!(automation.last_fired_at_ms, Some(due));
        assert_eq!(automation.last_run_id.as_deref(), Some(jobs[0].id.as_str()));
        assert_eq!(terminal(&app, &jobs[0].id).await.result, Some(json!(42)));
    }

    #[test]
    fn cron_claim_is_fenced_against_concurrent_definition_edit() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("workflows.json");
        let repo = WorkflowRepository::open(path.clone()).unwrap();
        let source = "export const on = {cron: '* * * * *'}; async function main() {}";
        let definition = repo.save_source("sample", source, Some(0)).unwrap();
        let due = repo.list_automations(Some("sample")).unwrap()[0].next_fire_at_ms.unwrap();
        let (claimed, edited) = std::sync::mpsc::sync_channel(0);
        let writer = std::thread::spawn(move || {
            edited.recv().unwrap();
            WorkflowRepository::open(path).unwrap()
                .save_source("sample", &format!("{source}\n// edited"), Some(definition.revision))
                .unwrap();
        });
        let occurrence = repo.claim_due_cron(due).unwrap().remove(0);
        claimed.send(()).unwrap();
        writer.join().unwrap();
        let jobs = JobRegistry::open(directory.path().join("jobs.json")).unwrap();
        repo.admit_cron(&occurrence, &jobs, |_| panic!("admitted edited source")).unwrap();
        let edited_occurrence = repo.claim_due_cron(due).unwrap().remove(0);
        repo.admit_cron(&edited_occurrence, &jobs, |_| Some(cron_test_run(&occurrence))).unwrap();
        assert_eq!(repo.list_automations(Some("sample")).unwrap()[0].last_run_id, None);

        let path = repo.path.clone();
        let (claimed, disabled) = std::sync::mpsc::sync_channel(0);
        let writer = std::thread::spawn(move || {
            let (automation_ref, revision): (String, u64) = disabled.recv().unwrap();
            WorkflowRepository::open(path).unwrap()
                .set_automation(&automation_ref, revision, false).unwrap();
        });
        claimed.send((edited_occurrence.automation_ref.clone(), edited_occurrence.automation_revision)).unwrap();
        writer.join().unwrap();
        repo.admit_cron(&edited_occurrence, &jobs, |_| panic!("admitted disabled automation")).unwrap();
        assert_eq!(repo.list_automations(Some("sample")).unwrap()[0].last_run_id, None);
    }

    #[tokio::test]
    async fn tick_recovers_durable_queued_run_once() {
        let directory = tempfile::tempdir().unwrap();
        let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let source = compile_workflow("export default async function main() { return 42; }").unwrap();
        let run = app.jobs.admit("workflow", "queued-fixture", None, Some(json!({
            "workflow": "sample", "args": null, "source": source,
        })), |_| false).unwrap().0;
        app.tick();
        app.tick();
        assert_eq!(terminal(&app, &run.id).await.result, Some(json!(42)));
        assert_eq!(app.jobs.list().unwrap().len(), 1);
    }

    #[test]
    fn state_receipt_rejects_changed_payload_after_reopen() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("owner.db");
        let app = WorkflowApplication::open(&path).unwrap();
        let original = app.workflows.set_state("sample", "cursor", json!(1), false, None, None, None, "key").unwrap();
        drop(app);
        let app = WorkflowApplication::open(&path).unwrap();
        assert_eq!(app.workflows.set_state("sample", "cursor", json!(1), false, None, None, None, "key").unwrap().revision, original.revision);
        let changed = app.workflows.set_state("sample", "cursor", json!(2), false, None, None, None, "key");
        assert_eq!(changed.unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn state_receipt_without_fingerprint_is_a_conflict() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("owner.db");
        let app = WorkflowApplication::open(&path).unwrap();
        app.workflows.set_state("sample", "cursor", json!(1), false, None, None, None, "key").unwrap();
        let mut file = app.workflows.read().unwrap();
        file.state_receipt_fingerprints.clear();
        app.workflows.write(&file).unwrap();
        drop(app);
        let app = WorkflowApplication::open(&path).unwrap();
        let replay = app.workflows.set_state("sample", "cursor", json!(2), false, None, None, None, "key");
        assert_eq!(replay.unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }

    #[tokio::test]
    async fn cron_restart_recovers_admission_before_ack_after_definition_edit() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("owner.db");
        let app = WorkflowApplication::open(&database).unwrap();
        let source = "export const on = {cron: '* * * * *'}; async function main() { return 42; }";
        let definition = app.workflows.save_source("sample", source, Some(0)).unwrap();
        let due = unix_ms();
        let mut file = app.workflows.read().unwrap();
        file.automations[0].next_fire_at_ms = Some(due);
        app.workflows.write(&file).unwrap();
        let occurrence = app.workflows.claim_due_cron(due).unwrap().remove(0);
        app.workflows.admit_cron(&occurrence, &app.jobs, |_| None).unwrap();
        drop(app);
        let app = WorkflowApplication::open(&database).unwrap();
        assert_eq!(app.workflows.claim_due_cron(due).unwrap().len(), 1);
        assert!(app.jobs.list().unwrap().is_empty());

        // Persist only the job, as if the process exited before spawn and cron acknowledgement.
        let event = occurrence.event();
        let request_key = format!("sample:{}", digest(event.to_string().as_bytes()));
        let run = app.jobs.admit("workflow", request_key, None, Some(json!({
            "workflow": "sample", "args": event, "source": compile_workflow(source).unwrap(),
            "definition_revision": definition.revision,
            "cron_automation_revision": occurrence.automation_revision,
        })), |_| false).unwrap().0;
        app.record(&run.id, JobState::Completed, None, Some(json!(42)), json!({"args": event}));
        drop(app);

        let reopened = WorkflowApplication::open(&database).unwrap();
        reopened.workflows.save_source("sample", &source.replace("42", "99"), Some(definition.revision)).unwrap();
        reopened.tick();
        reopened.tick();
        let automation = reopened.workflows.list_automations(Some("sample")).unwrap().remove(0);
        assert_eq!(automation.last_fired_at_ms, Some(due));
        assert_eq!(automation.last_run_id.as_deref(), Some(run.id.as_str()));
        assert_eq!(reopened.jobs.list().unwrap().len(), 1);
        assert_eq!(terminal(&reopened, &run.id).await.result, Some(json!(42)));
        let manual = reopened.admit_workflow_run("sample".into(), source.into(), event, None, None, None).unwrap();
        assert_ne!(manual.id, run.id);
        assert_eq!(terminal(&reopened, &manual.id).await.result, Some(json!(42)));
    }

    #[test]
    fn cron_explicit_triggers_survive_source_edits_and_restart() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("workflows.json");
        let repo = WorkflowRepository::open(path.clone()).unwrap();
        let source = "export const on = {cron: '* * * * *'}; async function main() {}";
        let triggers = workflow_triggers_from_source(source);
        let definition = repo.save_source_with_triggers("sample", source, Some(0), triggers.clone()).unwrap();
        let before = repo.list_automations(Some("sample")).unwrap();
        drop(repo);

        let repo = WorkflowRepository::open(path).unwrap();
        let edited = repo.save_source("sample", "async function main() { return 42; }", Some(definition.revision)).unwrap();
        assert_eq!(edited.triggers, triggers);
        assert_eq!(repo.list_automations(Some("sample")).unwrap(), before);
        let cleared = repo.save_source_with_triggers("sample", source, Some(edited.revision), Some(vec![])).unwrap();
        repo.save_source("sample", &format!("{source}\n// edit"), Some(cleared.revision)).unwrap();
        assert!(repo.list_automations(Some("sample")).unwrap().is_empty());
    }

    #[tokio::test]
    async fn immediate_effect_retries_failed_intent_and_receipt_writes_without_redispatch() {
        let directory = tempfile::tempdir().unwrap();
        let mut app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let writes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let attempts = Arc::clone(&writes);
        app.immediate_test_write = Some(Arc::new(move || !matches!(attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst), 0 | 2)));
        let effects = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = Arc::clone(&effects);
        app.immediate_test_effect = Some(Arc::new(move || { count.fetch_add(1, std::sync::atomic::Ordering::SeqCst); }));
        let source = "async function main() { return await http({url:'https://example.com'}); }";
        let run = app.start_run("test".into(), source.into(), Value::Null).unwrap();
        let done = terminal(&app, &run.id).await;
        assert_eq!(done.state, JobState::Completed);
        assert_eq!(effects.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(writes.load(std::sync::atomic::Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn save_preserves_explicit_mcp_triggers() {
        let directory = tempfile::tempdir().unwrap();
        let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let trigger = catalog::WorkflowTrigger { cron: Some("0 9 * * *".into()), webhook: None, resource: None };
        let response = app.call(&principal(), catalog::Request::Workflow(catalog::Workflow::Save { instance_ref: None, name: "explicit".into(), source: "async function main() {}".into(), triggers: Some(vec![trigger.clone()]), expected_revision: Some(0) })).await.unwrap();
        assert_ne!(response.is_error, Some(true));
        assert_eq!(app.workflows.get("explicit").unwrap().unwrap().triggers, Some(vec![trigger]));
        assert_eq!(app.workflows.list_automations(Some("explicit")).unwrap().len(), 1);
    }

    #[tokio::test]
    async fn http_cookie_response_value_is_redacted_from_body_and_headers() {
        let directory = tempfile::tempdir().unwrap();
        let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let run = app.jobs.admit("workflow", "cookie-test", None, Some(json!({"workflow":"sample"})), |_| false).unwrap().0;
        let response = RawHttpResponse { status: 200, headers: BTreeMap::from([("x-echo".into(), vec!["cookie-secret".into()])]), cookies: vec![("sid".into(), "cookie-secret".into())], text: "{\"cookie\":\"cookie-secret\"}".into(), secrets: vec![] };
        let projected = app.project_http_response(&run.id, "0:http", None, response).unwrap();
        assert!(!projected.to_string().contains("cookie-secret"));
        assert_eq!(projected["cookies"], json!([]));
        assert!(app.workflows.list_state("sample").unwrap().is_empty());
    }

    #[test]
    fn http_grant_uses_the_existing_mcp_state_dto() {
        let request = catalog::dispatch("workflow_state_set", json!({
            "name":"sample", "key":"auth", "value":"credential", "secret":true,
            "metadata":{"httpOrigin":"https://example.com"},
        })).unwrap();
        let catalog::Request::Workflow(catalog::Workflow::StateSet { name, key, value, secret, metadata, .. }) = request.request else {
            panic!("expected workflow state set");
        };
        let directory = tempfile::tempdir().unwrap();
        let repo = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
        let state = repo.set_state(&name, &key, value, secret, metadata, None, None, "grant").unwrap();
        assert!(state.value.is_none());
        let reference = state.secret_ref.unwrap();
        assert_eq!(repo.resolve_secret(&name, "https://example.com", &reference, 1).unwrap().as_deref(), Some("credential"));
        assert!(repo.resolve_secret(&name, "https://example.com:8443", &reference, 1).unwrap().is_none());
    }

    #[tokio::test]
    async fn http_cookies_are_isolated_by_run() {
        let directory = tempfile::tempdir().unwrap();
        let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let definition = app.workflows.save_source("sample", "async function main() {}", Some(0)).unwrap();
        let origin = "https://example.com";
        let mut refs = Vec::new();
        for value in ["first", "second"] {
            let run = app.jobs.admit("workflow", value, None, Some(json!({"workflow":"sample","definition_revision":definition.revision})), |_| false).unwrap().0;
            let response = RawHttpResponse { status: 200, headers: BTreeMap::new(), cookies: vec![("sid".into(), value.into())], text: String::new(), secrets: vec![] };
            refs.push(app.project_http_response(&run.id, "0:http", Some(origin), response).unwrap()["cookies"][0]["value"]["secretRef"].as_str().unwrap().to_owned());
        }
        assert_ne!(refs[0], refs[1]);
        let identity = ("sample".into(), definition.revision);
        assert_eq!(app.resolve_secret_ref(&identity, origin, &refs[0]).unwrap(), "first");
        assert_eq!(app.resolve_secret_ref(&identity, origin, &refs[1]).unwrap(), "second");
        assert!(app.resolve_secret_ref(&("other".into(), definition.revision), origin, &refs[0]).is_err());
        assert!(app.resolve_secret_ref(&identity, "https://other.example", &refs[0]).is_err());
        assert!(app.resolve_secret_ref(&identity, origin, "env:PATH").is_err());
        app.workflows.delete("sample", definition.revision).unwrap();
        assert!(app.resolve_secret_ref(&identity, origin, &refs[0]).is_err());
    }

    #[tokio::test]
    async fn state_set_rejects_invalid_expected_revision() {
        let directory = tempfile::tempdir().unwrap();
        let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let run = app.jobs.admit("workflow", "revision-test", None, Some(json!({"workflow":"sample"})), |_| false).unwrap().0;
        let call = PendingCall { key: "0:state.set".into(), kind: "state.set".into(), args: json!({"key":"cursor","value":1,"expectedRevision":-1}) };
        assert!(app.execute_state(&run.id, &call).is_err());
        assert!(app.workflows.list_state("sample").unwrap().is_empty());
    }

    #[tokio::test]
    async fn deleted_workflow_recreation_never_reuses_revision() {
        let directory = tempfile::tempdir().unwrap();
        let repo = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
        let first = repo.save_source("sample", "async function main() {}", Some(0)).unwrap();
        repo.delete("sample", first.revision).unwrap();
        let next = repo.save_source("sample", "async function main() {}", Some(0)).unwrap();
        assert!(next.revision > first.revision);
        assert!(repo.delete("sample", first.revision).is_err());
    }

    #[tokio::test]
    async fn selected_workflow_cannot_admit_after_same_source_recreation() {
        let directory = tempfile::tempdir().unwrap();
        let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let source = "async function main() { return 42; }";
        let selected = app.workflows.save_source("sample", source, Some(0)).unwrap();
        app.workflows.delete("sample", selected.revision).unwrap();
        let current = app.workflows.save_source("sample", source, Some(0)).unwrap();
        assert!(app.start_selected_workflow(selected, Value::Null, None, None, false).is_err());
        assert!(app.jobs.list().unwrap().is_empty());
        let run = app.start_selected_workflow(current, Value::Null, None, None, false).unwrap();
        assert_eq!(terminal(&app, &run.id).await.state, JobState::Completed);
    }
    #[test]
    fn state_receipt_survives_later_write_and_restart() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("workflows.json");
        let repo = WorkflowRepository::open(&path).unwrap();
        let first = repo.set_state("sample", "cursor", json!(1), false, None, None, None, "request-1").unwrap();
        repo.set_state("sample", "cursor", json!(2), false, None, None, None, "request-2").unwrap();
        let repo = WorkflowRepository::open(&path).unwrap();
        let replay = repo.set_state("sample", "cursor", json!(1), false, None, None, None, "request-1").unwrap();
        assert_eq!(replay, first);
        assert_eq!(repo.list_state("sample").unwrap()[0].value, Some(json!(2)));
    }
    #[test]
    fn recreated_workflow_does_not_inherit_state() {
        let directory = tempfile::tempdir().unwrap();
        let repo = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
        let first = repo.save_source("sample", "async function main() {}", Some(0)).unwrap();
        repo.set_state("sample", "cursor", json!(1), false, None, None, None, "request-1").unwrap();
        repo.delete("sample", first.revision).unwrap();
        repo.save_source("sample", "async function main() {}", Some(0)).unwrap();
        assert!(repo.list_state("sample").unwrap().is_empty());
        repo.set_state("sample", "cursor", json!(2), false, None, None, None, "request-1").unwrap();
        assert!(repo.set_state_for_revision("sample", "cursor", json!(3), false, None, None, Some("old"), "old-write", Some(first.revision), true).is_err());
        let current = repo.list_state("sample").unwrap()[0].revision;
        assert!(repo.delete_state_for_revision("sample", "cursor", current, Some("old-delete"), Some(first.revision)).is_err());
        assert_eq!(repo.list_state("sample").unwrap()[0].value, Some(json!(2)));
    }

    #[test]
    fn resumed_http_credential_lookup_requires_the_original_definition_lifetime() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("owner.db");
        let app = WorkflowApplication::open(&database).unwrap();
        let origin = "https://example.com";
        let source = "async function main() {}";
        let original = app.workflows.save_source("sample", source, Some(0)).unwrap();
        let grant = |value| {
            app.workflows.set_state("sample", "credential", json!(value), true,
                Some(json!({"httpOrigin":origin})), None, None, value).unwrap().secret_ref.unwrap()
        };
        let reference = grant("fake-original");
        app.workflows.delete("sample", original.revision).unwrap();
        let replacement = app.workflows.save_source("sample", source, Some(0)).unwrap();
        assert_eq!(grant("fake-replacement"), reference);
        let admit = |key, metadata| {
            app.jobs.admit("workflow", key, None, Some(metadata), |_| false).unwrap().0.id
        };
        let old = admit("old", json!({"workflow":"sample","definition_revision":original.revision}));
        let legacy = admit("legacy", json!({"workflow":"sample"}));
        let current = admit("current", json!({"workflow":"sample","definition_revision":replacement.revision}));
        drop(app);
        let app = WorkflowApplication::open(&database).unwrap();
        let resolve = |id: &str| {
            let identity = app.workflow_identity_for_run(id)?;
            app.resolve_secret_ref(&identity, origin, &reference)
        };
        assert!(resolve(&old).is_err());
        assert!(resolve(&legacy).is_err());
        assert_eq!(resolve(&current).unwrap(), "fake-replacement");
    }

    #[test]
    fn resumed_state_reads_require_the_original_definition_lifetime() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("owner.db");
        let app = WorkflowApplication::open(&database).unwrap();
        let source = "async function main() {}";
        let original = app.workflows.save_source("sample", source, Some(0)).unwrap();
        let admit = |key, metadata| {
            app.jobs.admit("workflow", key, None, Some(metadata), |_| false).unwrap().0.id
        };
        let old = admit("old", json!({"workflow":"sample","definition_revision":original.revision}));
        let legacy = admit("legacy", json!({"workflow":"sample"}));
        app.workflows.delete("sample", original.revision).unwrap();
        let replacement = app.workflows.save_source("sample", source, Some(0)).unwrap();
        let current = admit("current", json!({"workflow":"sample","definition_revision":replacement.revision}));
        app.workflows.save_source("sample", source, Some(replacement.revision)).unwrap();
        app.workflows.set_state("sample", "cursor", json!(42), false, None, None, None, "fake-write").unwrap();
        drop(app);
        let app = WorkflowApplication::open(&database).unwrap();
        for kind in ["state.get", "state.list"] {
            let call = PendingCall { key: format!("0:{kind}"), kind: kind.into(), args: json!({"key":"cursor"}) };
            assert!(app.execute_state(&old, &call).is_err(), "{kind} accepted a deleted lifetime");
            assert!(app.execute_state(&legacy, &call).is_err(), "{kind} accepted a legacy run");
            assert!(!app.execute_state(&current, &call).unwrap().is_null());
        }
    }

    #[tokio::test]
    async fn state_replay_keeps_the_original_write_key_after_restart() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("owner.db");
        let mut app = WorkflowApplication::open(&database).unwrap();
        let raw_source = "async function main() { const key = await state.get('pointer'); await state.set(String(key), 42); }";
        let definition = app.workflows.save_source("sample", raw_source, Some(0)).unwrap();
        let source = compile_workflow(raw_source).unwrap();
        let pointer = |app: &WorkflowApplication, key: &str| {
            app.workflows.set_state("sample", "pointer", json!(key), false, None, None, None, key).unwrap();
        };
        pointer(&app, "original");
        app.immediate_test_effect = Some(Arc::new(|| panic!("simulated crash after state write")));
        let run = app.jobs.admit("workflow", "state-replay", None, Some(json!({"workflow":"sample", "source":source, "definition_revision":definition.revision})), |_| false).unwrap().0;
        app.jobs.update(&run.id, |job| job.state = JobState::Running).unwrap();
        let task_app = app.clone_for_task();
        let id = run.id.clone();
        assert!(tokio::spawn(async move { task_app.advance(id, source, Journal::new()).await }).await.is_err());
        assert_eq!(app.workflows.state_value("sample", "original", definition.revision).unwrap(), Some(json!(42)));
        drop(app);
        let reopened = WorkflowApplication::open(&database).unwrap();
        pointer(&reopened, "replacement");
        reopened.tick();
        assert_eq!(terminal(&reopened, &run.id).await.state, JobState::Completed);
        assert_eq!(reopened.workflows.state_value("sample", "replacement", definition.revision).unwrap(), None);
    }

    #[test]
    fn cookie_capture_overflow_preserves_the_entire_store() {
        let directory = tempfile::tempdir().unwrap();
        let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let definition = app.workflows.save_source("sample", "async function main() {}", Some(0)).unwrap();
        let origin = "https://example.com";
        let run = app.jobs.admit("workflow", "cookie-overflow", None, Some(json!({
            "workflow": "sample", "definition_revision": definition.revision,
        })), |_| false).unwrap().0;
        for index in 0..63 {
            app.workflows.set_state("sample", &format!("__http_cookie/fixture/{index}"), json!("existing"), true,
                Some(json!({"httpOrigin": origin, "definitionRevision": definition.revision})), None, None, "fixture").unwrap();
        }
        let before = fs::read(&app.workflows.path).unwrap();
        let response = RawHttpResponse { status: 200, headers: Default::default(), text: String::new(), secrets: Vec::new(),
            cookies: vec![("first".into(), "one".into()), ("second".into(), "two".into())] };
        assert!(app.project_http_response(&run.id, "call", Some(origin), response).is_err());
        assert_eq!(fs::read(&app.workflows.path).unwrap(), before);
    }

    #[tokio::test]
    async fn immediate_effect_intent_without_receipt_fails_closed_on_restart() {
        for kind in ["http", "browser"] {
            let directory = tempfile::tempdir().unwrap();
            let database = directory.path().join("owner.db");
            let mut app = WorkflowApplication::open(&database).unwrap();
            let source = if kind == "http" { "async function main() { await http({url:'https://example.com'}); }" } else { "async function main() { await browser('test','effect',{}); }" };
            let compiled = compile_workflow(source).unwrap();
            let StepResult::Suspended(pending) = run_step(&compiled, &Journal::new(), &Value::Null) else { panic!("expected call") };
            let key = pending[0].key.clone();
            let effects = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let counter = Arc::clone(&effects);
            app.immediate_test_effect = Some(Arc::new(move || {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                panic!("simulated crash after external effect");
            }));
            let run = app.jobs.admit("workflow", kind, None, Some(json!({"workflow":"sample"})), |_| false).unwrap().0;
            app.jobs.update(&run.id, |job| {
                job.state = JobState::Running;
                job.result = Some(json!({"source":compiled,"journal":{},"pending":pending,"dispatch":{}}));
            }).unwrap();
            let task_app = app.clone_for_task();
            let task_id = run.id.clone();
            let task_source = compiled.clone();
            assert!(tokio::spawn(async move { task_app.advance(task_id, task_source, Journal::new()).await }).await.is_err());
            assert_eq!(effects.load(std::sync::atomic::Ordering::SeqCst), 1);
            assert_eq!(app.jobs.get(&run.id).unwrap().unwrap().result.unwrap()["dispatch"][&key]["immediate_intent"], true);
            drop(app);
            let mut reopened = WorkflowApplication::open(&database).unwrap();
            let counter = Arc::clone(&effects);
            reopened.immediate_test_effect = Some(Arc::new(move || { counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst); }));
            let writes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let attempts = Arc::clone(&writes);
            reopened.immediate_test_write = Some(Arc::new(move || attempts.fetch_add(1, Ordering::SeqCst) != 0));
            reopened.tick();
            let done = terminal(&reopened, &run.id).await;
            assert_eq!(done.state, JobState::Failed);
            assert!(done.error.unwrap_or_default().contains("outcome unknown"), "{kind}");
            assert_eq!(effects.load(std::sync::atomic::Ordering::SeqCst), 1, "{kind} was re-dispatched");
            assert_eq!(writes.load(Ordering::SeqCst), 2);
        }
    }

    #[tokio::test]
    async fn tick_recovers_saved_immediate_receipt_without_repeating_effect() {
        for kind in ["http", "browser"] {
            let directory = tempfile::tempdir().unwrap();
            let database = directory.path().join("owner.db");
            let app = WorkflowApplication::open(&database).unwrap();
            let source = if kind == "http" { "async function main() { await http({url:'https://example.com'}); return 42; }" } else { "async function main() { await browser('test','effect',{}); return 42; }" };
            let compiled = compile_workflow(source).unwrap();
            let StepResult::Suspended(pending) = run_step(&compiled, &Journal::new(), &Value::Null) else { panic!("expected call") };
            let key = pending[0].key.clone();
            let run = app.jobs.admit("workflow", kind, None, Some(json!({"workflow":"sample"})), |_| false).unwrap().0;
            app.jobs.update(&run.id, |job| {
                job.state = JobState::Running;
                job.result = Some(json!({"source":compiled,"journal":{key.clone():{"ok":true,"value":null}},"pending":pending,"dispatch":{key.clone():{"immediate_intent":true}}}));
            }).unwrap();
            drop(app);
            let mut reopened = WorkflowApplication::open(&database).unwrap();
            let effects = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let counter = Arc::clone(&effects);
            reopened.immediate_test_effect = Some(Arc::new(move || { counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst); }));
            reopened.tick();
            let done = terminal(&reopened, &run.id).await;
            assert_eq!(done.state, JobState::Completed, "{kind}: {done:?}");
            assert_eq!(done.result, Some(json!(42)));
            assert_eq!(effects.load(std::sync::atomic::Ordering::SeqCst), 0, "{kind} was re-dispatched");
        }
    }

    #[test]
    fn workflow_state_write_respects_cross_process_lock() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("workflows.json");
        let repository = WorkflowRepository::open(&path).unwrap();
        let lock = fs::File::create(path.with_extension("workflows.lock")).unwrap();
        lock.lock().unwrap();
        std::thread::scope(|scope| {
            let (send, receive) = std::sync::mpsc::channel();
            scope.spawn(move || {
                send.send(repository.set_state("sample", "cursor", json!(1), false, None, Some(0), None, "test")).unwrap();
            });
            let while_locked = receive.recv_timeout(Duration::from_millis(300));
            lock.unlock().unwrap();
            assert!(matches!(while_locked, Err(std::sync::mpsc::RecvTimeoutError::Timeout)));
            receive.recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
        });
    }

    #[test]
    fn compiler_rejects_invalid_source_with_non_normalized_temp_path() {
        let directory = tempfile::tempdir().unwrap();
        fs::create_dir(directory.path().join("nested")).unwrap();
        let source = directory.path().join("nested/../workflow.ts");
        let facade = directory.path().join("facade.d.ts");
        fs::write(&source, "export default async function main() { const n: number = 'bad'; return n; }").unwrap();
        fs::write(&facade, FACADE_DTS).unwrap();
        let output = Command::new("node").arg("-e").arg(TYPESCRIPT_DRIVER)
            .arg(typescript_module().unwrap()).arg(source).arg(facade).output().unwrap();
        assert!(!output.status.success());
    }

    #[tokio::test]
    async fn immediate_effect_receipt_is_durable_before_next_wait() {
        for kind in ["http", "browser"] {
            let directory = tempfile::tempdir().unwrap();
            let database = directory.path().join("owner.db");
            let mut app = WorkflowApplication::open(&database).unwrap();
            let source = if kind == "http" { "async function main() { await http({url:'https://example.com'}); await sleep(60000); }" } else { "async function main() { await browser('test','effect',{}); await sleep(60000); }" };
            let compiled = compile_workflow(source).unwrap();
            let effects = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let counter = Arc::clone(&effects);
            app.immediate_test_effect = Some(Arc::new(move || { counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst); }));
            let run = app.jobs.admit("workflow", kind, None, Some(json!({"workflow":"sample"})), |_| false).unwrap().0;
            app.jobs.update(&run.id, |job| { job.state = JobState::Running; }).unwrap();
            app.advance(run.id.clone(), compiled.clone(), Journal::new()).await;
            let stored = app.jobs.get(&run.id).unwrap().unwrap();
            assert_eq!(stored.state, JobState::Waiting);
            let journal: Journal = serde_json::from_value(stored.result.unwrap()["journal"].clone()).unwrap();
            assert_eq!(journal.len(), 1);
            drop(app);
            let mut reopened = WorkflowApplication::open(&database).unwrap();
            let counter = Arc::clone(&effects);
            reopened.immediate_test_effect = Some(Arc::new(move || { counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst); }));
            reopened.jobs.resume_interrupted(&run.id).unwrap();
            reopened.jobs.update(&run.id, |job| { job.state = JobState::Running; }).unwrap();
            reopened.advance(run.id.clone(), compiled, journal).await;
            assert_eq!(effects.load(std::sync::atomic::Ordering::SeqCst), 1, "{kind} was re-dispatched");
        }
    }

    #[tokio::test]
    async fn runtime_state_replays_once_and_survives_owner_restart() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("owner.db");
        let application = WorkflowApplication::open(&database).unwrap();
        let source = r#"export default async function main(args: { value: number }) {
            await state.set("cursor", { value: args.value }, { metadata: { source: "test" } });
            return await state.get("cursor");
        }"#;
        application
            .workflows
            .save_source("stateful", source, None)
            .unwrap();
        let run = application
            .start_run("stateful".into(), source.into(), json!({"value":7}))
            .unwrap();
        let done = terminal(&application, &run.id).await;
        assert_eq!(done.result, Some(json!({"value":7})));
        let replay = application
            .start_run("stateful".into(), source.into(), json!({"value":7}))
            .unwrap();
        assert_eq!(replay.id, run.id);
        assert_eq!(
            application.workflows.list_state("stateful").unwrap()[0].revision,
            1
        );
        drop(application);

        let reopened = WorkflowApplication::open(&database).unwrap();
        let state = reopened.workflows.list_state("stateful").unwrap();
        assert_eq!(state[0].value, Some(json!({"value":7})));
        assert_eq!(state[0].last_writer_run.as_deref(), Some(run.id.as_str()));
    }

    #[test]
    fn web_ui_default_workflow_compiles_against_facade() {
        let screen = include_str!("../../../src/web-ui/workflow-screen.tsx");
        let source = screen.split_once("const NEW_WORKFLOW_SOURCE = `").unwrap().1.split_once('`').unwrap().0;
        validate_source(source).unwrap();
    }

    #[test]
    fn graph_is_honest_about_opaque_code_and_exposes_admitted_child_ref() {
        let source = r#"
            export default async function main() {
                const misleading = "ask('not a call')";
                const matcher = /http(fake)/;
                const response = await http({ url: "https://example.com" });
                return response.status + misleading.length + matcher.source.length;
            }
        "#;
        let graph = definition_graph("sample", 3, source);
        assert_eq!(graph["nodes"][0]["kind"], "code");
        assert_eq!(
            graph["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|node| node["operation"] == "http")
                .count(),
            1
        );
        assert!(
            graph["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .all(|node| node["operation"] != "ask")
        );

        let run = JobRecord {
            id: "run-1".into(),
            kind: "workflow".into(),
            request_key: "sample:digest".into(),
            state: JobState::Waiting,
            created_at_ms: 1,
            updated_at_ms: 2,
            owner_session_id: None,
            progress: 0,
            status_message: None,
            result: Some(json!({
                "journal": {},
                "pending": [{"key":"0:agent.ask","kind":"agent.ask","args":{}}],
                "dispatch": {"0:agent.ask":{"session_ref":"codex://host/thread-7","native_session_id":"thread-7","harness":"codex","remote":false}}
            })),
            metadata: Some(json!({
                "workflow":"sample",
                "definition_revision":3,
                "events":[{"key":"1:log","kind":"log","value":{"token":"never-in-graph"}}]
            })),
            error: None,
        };
        let trace = execution_graph(&run);
        assert_eq!(trace["nodes"][0]["session_ref"], "codex://host/thread-7");
        assert_eq!(trace["nodes"][0]["native_session_id"], "thread-7");
        assert_eq!(trace["nodes"][0]["harness"], "codex");
        assert_eq!(trace["nodes"][0]["remote"], false);
        assert!(!trace.to_string().contains("never-in-graph"));
    }

    #[test]
    fn http_and_browser_are_native_journalled_primitives() {
        let source = r#"async function main() {
            const page = await http({ method: "GET", url: "https://example.com", retries: 1 });
            return browser("shell:server-100", "browser_status", { action: "list", page });
        }"#;
        assert!(validate_source(source).is_ok());
        assert_eq!(
            run_step(source, &Journal::new(), &Value::Null),
            StepResult::Suspended(vec![PendingCall {
                key: "0:http".into(),
                kind: "http".into(),
                args: json!({"method":"GET","url":"https://example.com","retries":1})
            }])
        );
        assert!(validate_http_url("http://127.0.0.1/admin").is_err());
        assert!(validate_http_url("file:///etc/passwd").is_err());
        assert_eq!(
            browser_mcp_request("browser_status", json!({"action":"list"})),
            (
                "mcp_call",
                json!({"ref":"bezbrowser","name":"browser_status","arguments":{"action":"list"}})
            )
        );
    }

    #[tokio::test]
    async fn http_304_is_returned_without_redirect() {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0; 4096];
            let _ = socket.read(&mut buf).await;
            socket.write_all(b"HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n").await.unwrap();
        });
        let request = serde_json::from_value(json!({"url":format!("http://{address}/")})).unwrap();
        assert_eq!(execute_http_request(request, |_| Err("unused".into()), true).await.unwrap().status, 304);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn redaction_never_expands_inserted_markers() {
        let secrets = vec!["E".to_owned(); 3];
        assert_eq!(response_redactor(&secrets)("E".into()), "[REDACTED]");
    }

    #[tokio::test]
    async fn http_mutations_do_not_retry_ambiguous_responses() {
        use tokio::io::AsyncWriteExt;
        for method in ["POST", "PUT", "PATCH", "DELETE"] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let mut count = 0;
                while let Ok(Ok((mut socket, _))) = tokio::time::timeout(Duration::from_millis(300), listener.accept()).await {
                    count += 1;
                    let mut buf = [0; 4096];
                    let _ = socket.read(&mut buf).await;
                    let _ = socket.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                }
                count
            });
            let request = serde_json::from_value(json!({"url":format!("http://{address}/"),"method":method,"retries":1})).unwrap();
            let _ = execute_http_request(request, |_| Err("unused".into()), true).await;
            assert_eq!(server.await.unwrap(), 1, "{method}");
        }
    }

    #[tokio::test]
    async fn http_cross_origin_redirect_never_forwards_secrets() {
        use tokio::io::AsyncWriteExt;
        for credential in ["body", "custom", "authorization", "cookie"] {
            let source = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let destination = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let target = destination.local_addr().unwrap();
            let destination_task = tokio::spawn(async move {
                if let Ok(Ok((mut socket, _))) = tokio::time::timeout(Duration::from_secs(2), destination.accept()).await {
                    let mut buf = [0; 8192];
                    let _ = socket.read(&mut buf).await;
                    let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                    true
                } else { false }
            });
            let address = source.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut socket, _) = source.accept().await.unwrap();
                let mut buf = [0; 8192];
                let _ = socket.read(&mut buf).await.unwrap();
                socket.write_all(format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{target}/leak\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
            });
            let mut input = json!({"url":format!("http://{address}/"),"method":"POST"});
            match credential {
                "body" => input["body"] = json!({"secretRef":"test"}),
                "custom" => input["headers"] = json!({"x-custom":{"secretRef":"test"}}),
                "authorization" => input["headers"] = json!({"authorization":"secret"}),
                _ => input["cookies"] = json!({"session":"secret"}),
            }
            let request = materialize_http_request(serde_json::from_value(input).unwrap(), |_| Ok("secret".into()), true).unwrap();
            let outcome = tokio::time::timeout(Duration::from_secs(5), execute_http_attempt(&request, true)).await.unwrap();
            server.await.unwrap();
            assert!(outcome.is_err(), "{credential}");
            assert!(!destination_task.await.unwrap(), "{credential} was forwarded");
        }
    }

    #[tokio::test]
    async fn http_retries_bounds_sizes_and_redacts_headers_cookies_and_secret_echoes() {
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let observed = Arc::new(Mutex::new(Vec::<String>::new()));
        let server_observed = Arc::clone(&observed);
        let server = tokio::spawn(async move {
            for attempt in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = vec![0; 8192];
                let read = socket.read(&mut request).await.unwrap();
                server_observed
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&request[..read]).into_owned());
                let response = if attempt == 0 {
                    "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()
                } else {
                    let body = r#"{"echo":"top\"secret","ok":true}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nX-Api-Key: top-secret\r\nX-Safe: visible\r\nSet-Cookie: sid=cookie-secret; Path=/\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                };
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let request: WorkflowHttpRequest = serde_json::from_value(json!({
            "method":"GET",
            "url":format!("http://{address}/resource"),
            "query":{"token":{"secretRef":"query"}},
            "headers":{"Authorization":{"secretRef":"auth"}},
            "cookies":{"session":{"secretRef":"cookie"}},
            "body":{"credential":{"secretRef":"body"}},
            "retries":1,
            "redirects":0,
            "maxResponseBytes":1024,
        }))
        .unwrap();
        let raw = execute_http_request(
            request,
            |reference| {
                Ok(match reference {
                    "query" => "query-secret",
                    "auth" => "auth-secret",
                    "cookie" => "cookie-secret",
                    "body" => "top\"secret",
                    _ => return Err("unknown test secret".into()),
                }
                .into())
            },
            true,
        )
        .await
        .unwrap();
        server.await.unwrap();
        assert_eq!(raw.status, 200);
        assert_eq!(observed.lock().unwrap().len(), 2);
        let sent = observed.lock().unwrap()[1].clone();
        assert!(sent.contains("token=query-secret"), "{sent}");
        assert!(sent.contains("authorization: auth-secret"), "{sent}");
        assert!(sent.contains("cookie: session=cookie-secret"), "{sent}");

        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        application.workflows.save_source("sample", "async function main() {}", Some(0)).unwrap();
        let run = application
            .jobs
            .admit(
                "workflow",
                "http-redaction",
                None,
                Some(json!({"workflow":"sample","definition_revision":1})),
                |_| false,
            )
            .unwrap()
            .0;
        let projected = application
            .project_http_response(&run.id, "0:http", Some("https://example.com"), raw)
            .unwrap();
        let serialized = projected.to_string();
        assert!(!serialized.contains("top\\\"secret"), "{serialized}");
        assert!(!serialized.contains("cookie-secret"), "{serialized}");
        assert_eq!(projected["headers"]["x-api-key"], json!(["[REDACTED]"]));
        assert_eq!(projected["headers"]["x-safe"], json!(["visible"]));
        assert!(projected["cookies"][0]["value"]["secretRef"].is_string());
        assert_eq!(projected["json"]["echo"], "[REDACTED]");

        let oversized: WorkflowHttpRequest = serde_json::from_value(json!({
            "url":"https://example.com",
            "body":"x".repeat(HTTP_REQUEST_LIMIT + 1),
        }))
        .unwrap();
        assert!(
            materialize_http_request(oversized, |_| Err("unused".into()), false)
                .err()
                .unwrap()
                .contains("exceeds 1 MiB")
        );
        let too_many_retries: WorkflowHttpRequest = serde_json::from_value(json!({
            "url":"https://example.com",
            "retries":HTTP_RETRY_LIMIT + 1,
        }))
        .unwrap();
        assert!(
            materialize_http_request(too_many_retries, |_| Err("unused".into()), false).is_err()
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 1024];
            let _ = socket.read(&mut request).await.unwrap();
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\n12345",
                )
                .await
                .unwrap();
        });
        let bounded: WorkflowHttpRequest = serde_json::from_value(json!({
            "url":format!("http://{address}/large"),
            "maxResponseBytes":4,
        }))
        .unwrap();
        assert_eq!(
            execute_http_request(bounded, |_| Err("unused".into()), true)
                .await
                .err()
                .unwrap(),
            "HTTP response exceeds configured size limit"
        );
        server.await.unwrap();
    }

    #[test]
    fn wait_timer_is_a_durable_pending_call() {
        let source =
            "async function main() { await wait({ kind: 'timer', delayMs: 10 }); return 1; }";
        assert_eq!(
            run_step(source, &Journal::new(), &Value::Null),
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
            revision: 0,
            updated_at_ms: 0,
            builtin: false,
        };
        let definition = repository.save(definition).unwrap();
        assert_eq!(repository.get("pong").unwrap(), Some(definition.clone()));
        let reopened = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
        let saved: Vec<_> = reopened
            .list()
            .unwrap()
            .into_iter()
            .filter(|item| !item.builtin)
            .collect();
        assert_eq!(saved, vec![definition]);
    }

    #[test]
    fn repository_rejects_javascript_parse_errors_before_persisting() {
        let directory = tempfile::tempdir().unwrap();
        let repository = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
        let result = repository.save(WorkflowDefinition {
            name: "broken".into(),
            source: "async function main( {".into(),
            triggers: None,
            revision: 0,
            updated_at_ms: 0,
            builtin: false,
        });
        assert!(result.is_err());
        assert!(
            repository.list().unwrap().iter().all(|item| item.builtin),
            "only built-in definitions are listed"
        );
    }

    #[test]
    fn workflow_save_serializes_independent_repository_handles() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("owner.workflows.json");
        let repositories = [WorkflowRepository::open(&path).unwrap(), WorkflowRepository::open(&path).unwrap()];
        let lock = fs::File::create(path.with_extension("workflows.lock")).unwrap();
        lock.lock().unwrap();
        std::thread::scope(|scope| {
            let (saved, finished) = std::sync::mpsc::channel();
            for (name, repository) in ["first", "second"].into_iter().zip(repositories) {
                let saved = saved.clone();
                scope.spawn(move || {
                    let result = repository.save(WorkflowDefinition {
                        name: name.into(),
                        source: "export default async function main() {}".into(),
                        triggers: None,
                        revision: 0,
                        updated_at_ms: 0,
                        builtin: false,
                    });
                    saved.send(result).unwrap();
                });
            }
            let while_locked = finished.recv_timeout(std::time::Duration::from_secs(2));
            lock.unlock().unwrap();
            assert!(matches!(
                while_locked,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ));
            for _ in 0..2 {
                finished.recv().unwrap().unwrap();
            }
        });
        let repository = WorkflowRepository::open(path).unwrap();
        assert!(repository.get("first").unwrap().is_some());
        assert!(repository.get("second").unwrap().is_some());
    }

    #[tokio::test]
    async fn shared_workflow_tick_only_resumes_its_owner_and_codex_resumes_legacy() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("owner.db");
        let mut codex = hosted(directory.path(), Arc::new(FakeReads));
        let mut opencode = hosted(directory.path(), Arc::new(FakeReads));
        let codex_app = Arc::get_mut(&mut codex).unwrap();
        Arc::get_mut(codex_app.host.as_mut().unwrap())
            .unwrap()
            .instance_ref = "codex".into();
        let opencode_app = Arc::get_mut(&mut opencode).unwrap();
        Arc::get_mut(opencode_app.host.as_mut().unwrap())
            .unwrap()
            .instance_ref = "opencode".into();
        opencode_app.owns_legacy_jobs = false;
        let run = codex
            .start_run(
                "owned".into(),
                "export default async function main() { await sleep(0); return 'owned'; }".into(),
                json!({}),
            )
            .unwrap();
        let legacy = codex.jobs.start("workflow", "legacy", None).unwrap();
        codex
            .advance(
                legacy.id.clone(),
                "async function main() { await sleep(0); return 'legacy'; }".into(),
                Journal::new(),
            )
            .await;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while codex.jobs.get(&run.id).unwrap().unwrap().state != JobState::Waiting {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        for (id, owner) in [(&run.id, Some("codex")), (&legacy.id, None)] {
            let stored = WorkflowApplication::read_job(&database, id)
                .unwrap()
                .unwrap();
            assert_eq!(WorkflowApplication::job_owner(&stored), owner);
            opencode.tick();
            assert_eq!(opencode.jobs.get(id).unwrap().unwrap(), stored);
        }
        codex.tick();
        assert_eq!(terminal(&codex, &run.id).await.result, Some(json!("owned")));
        assert_eq!(
            terminal(&codex, &legacy.id).await.result,
            Some(json!("legacy"))
        );
    }

    #[test]
    fn workflow_registry_path_is_shared_with_workflow_engine() {
        let database = Path::new("/var/lib/herder/owner.db");
        assert_eq!(
            WorkflowApplication::workflow_jobs_path(database),
            database.with_extension("workflow-jobs.json")
        );
    }

    #[test]
    fn opening_owner_exposes_builtin_block_without_persisting_or_compiling_it() {
        let directory = tempfile::tempdir().unwrap();
        let db = directory.path().join("owner.db");
        let app = WorkflowApplication::open(&db).unwrap();
        assert_eq!(
            app.blocks.get("github.waitCI").unwrap(),
            Some(github_wait_ci())
        );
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
            if let Some(record) = application.jobs.get(&job.id).unwrap()
                && record.state == JobState::Completed
            {
                assert_eq!(record.result, Some(json!(7)));
                assert_eq!(record.metadata.as_ref().unwrap()["journal"], json!({}));
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("workflow did not complete using the saved block");
    }

    #[tokio::test]
    async fn legacy_signed_finding_cannot_run_saved_javascript() {
        let directory = tempfile::tempdir().unwrap();
        let db = directory.path().join("owner.db");
        let app = WorkflowApplication::open(&db).unwrap();
        let source = "// coderabbit-fix: verified-comment-v2\nglobalThis.main = async function main() { return 'legacy javascript ran'; };";
        let (old_job, _) = app
            .jobs
            .admit(
                "workflow",
                "coderabbit-fix:github:1:31",
                None,
                Some(json!({"args":{"repo":"owner/repo","pr":17},"queued_source":source})),
                |_| false,
            )
            .unwrap();
        app.tick();
        let record = app.jobs.get(&old_job.id).unwrap().unwrap();
        assert_eq!(record.state, JobState::Failed);
        assert!(record.result.is_none());
    }

    #[tokio::test]
    async fn verified_findings_wait_durably_for_the_active_repair() {
        let directory = tempfile::tempdir().unwrap();
        let db = directory.path().join("owner.db");
        let app = WorkflowApplication::open(&db).unwrap();
        let args = json!({"repo": "owner/repo", "pr": 17, "worktree": "/dedicated"});
        let admit = |app: &WorkflowApplication, comment, delivery: &str| {
            let metadata = json!({"args":args,"isolated_policy":"pin","github":{"comment_id":comment,"delivery":delivery}});
            app.jobs
                .admit(
                    "workflow",
                    format!("coderabbit-fix:github:1:{comment}"),
                    None,
                    Some(metadata),
                    |_| false,
                )
                .unwrap()
                .0
        };
        let first = admit(&app, 31, "first");
        let second = admit(&app, 32, "second");
        assert_eq!(second.state, JobState::Queued);
        assert_eq!(admit(&app, 32, "fresh delivery").id, second.id);
        drop(app);

        let wait_tools = WorkflowApplication::open_jobs(&db).unwrap();
        assert_eq!(
            wait_tools.get(&second.id).unwrap().unwrap().state,
            JobState::Queued
        );
        let app = WorkflowApplication::open(&db).unwrap();
        assert_eq!(
            app.jobs.get(&second.id).unwrap().unwrap().state,
            JobState::Queued
        );
        app.tick();
        assert_eq!(
            app.jobs.get(&first.id).unwrap().unwrap().state,
            JobState::Queued
        );
        assert_eq!(
            app.jobs.get(&second.id).unwrap().unwrap().state,
            JobState::Queued
        );
        assert_eq!(app.jobs.list().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn resource_wait_persists_and_only_reads_on_notification() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Fake {
            reads: AtomicUsize,
            receiver: Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<()>>>,
        }
        impl WorkflowResourceTransport for Fake {
            fn subscribe<'a>(
                &'a self,
                _: &'a str,
                uri: &'a str,
            ) -> ResourceFuture<'a, ResourceSubscription<'a>> {
                Box::pin(async move {
                    Ok(ResourceSubscription {
                        accepted_uris: vec![uri.into()],
                        id: "fixture".into(),
                        notifications: self.receiver.lock().unwrap().take().unwrap(),
                        read: Box::new(|| {
                            Box::pin(async {
                                let n = self.reads.fetch_add(1, Ordering::SeqCst);
                                Ok((n > 0).then(|| json!("ready")))
                            })
                        }),
                    })
                })
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("owner.db");
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        let fake = Arc::new(Fake {
            reads: AtomicUsize::new(0),
            receiver: Mutex::new(Some(receiver)),
        });
        let app = WorkflowApplication::open(&database)
            .unwrap()
            .with_resource_transport(fake.clone());
        let job = app.jobs.start("workflow", "resource-test", None).unwrap();
        app.advance(job.id.clone(), "async function main() { return await wait({kind:'mcpResource',target:'fixture',uri:'fixture://inbox'}); }".into(), Journal::new()).await;
        assert_eq!(
            app.jobs.get(&job.id).unwrap().unwrap().state,
            JobState::Waiting
        );
        app.tick();
        for _ in 0..100 {
            if fake.reads.load(Ordering::SeqCst) == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(fake.reads.load(Ordering::SeqCst), 1);
        for _ in 0..3 {
            app.tick();
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(fake.reads.load(Ordering::SeqCst), 1);
        let reopened = WorkflowApplication::open(&database).unwrap();
        assert_eq!(
            reopened.jobs.get(&job.id).unwrap().unwrap().state,
            JobState::Waiting
        );
        sender.send(()).unwrap();
        for _ in 0..100 {
            if app.jobs.get(&job.id).unwrap().unwrap().state == JobState::Completed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let saved = app.jobs.get(&job.id).unwrap().unwrap();
        assert_eq!(saved.state, JobState::Completed);
        assert_eq!(saved.result, Some(json!("ready")));
        assert_eq!(
            saved.metadata.unwrap()["journal"]["0:wait"]["value"],
            "ready"
        );
        let recovered = WorkflowApplication::open(&database).unwrap();
        let saved = recovered.jobs.get(&job.id).unwrap().unwrap();
        assert_eq!(saved.state, JobState::Completed);
        assert_eq!(saved.result, Some(json!("ready")));
    }
    #[tokio::test]
    async fn resource_disconnect_reconciles_and_cancel_closes_stream() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Fake {
            reads: AtomicUsize,
            streams: Mutex<std::collections::VecDeque<tokio::sync::mpsc::UnboundedReceiver<()>>>,
        }
        impl WorkflowResourceTransport for Fake {
            fn subscribe<'a>(
                &'a self,
                _: &'a str,
                uri: &'a str,
            ) -> ResourceFuture<'a, ResourceSubscription<'a>> {
                Box::pin(async move {
                    Ok(ResourceSubscription {
                        id: "private-id".into(),
                        accepted_uris: vec![uri.into()],
                        notifications: self.streams.lock().unwrap().pop_front().ok_or("offline")?,
                        read: Box::new(|| {
                            Box::pin(async {
                                self.reads.fetch_add(1, Ordering::SeqCst);
                                Ok(None)
                            })
                        }),
                    })
                })
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let (first_tx, first_rx) = tokio::sync::mpsc::unbounded_channel();
        let (second_tx, second_rx) = tokio::sync::mpsc::unbounded_channel();
        let fake = Arc::new(Fake {
            reads: AtomicUsize::new(0),
            streams: Mutex::new([first_rx, second_rx].into()),
        });
        let app = WorkflowApplication::open(&dir.path().join("owner.db"))
            .unwrap()
            .with_resource_transport(fake.clone());
        let job = app.jobs.start("workflow", "reconnect", None).unwrap();
        app.advance(job.id.clone(), "async function main() { return await wait({kind:'mcpResource',target:'fixture',uri:'fixture://inbox'}); }".into(), Journal::new()).await;
        app.tick();
        for _ in 0..100 {
            if fake.reads.load(Ordering::SeqCst) == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(fake.reads.load(Ordering::SeqCst), 1);
        assert_eq!(
            app.jobs.get(&job.id).unwrap().unwrap().metadata.unwrap()["armed_waits"][0]["status"],
            "active"
        );
        drop(first_tx);
        for _ in 0..100 {
            if app.jobs.get(&job.id).unwrap().unwrap().metadata.unwrap()["armed_waits"][0]["status"]
                == "reconnecting"
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        app.tick();
        for _ in 0..100 {
            if fake.reads.load(Ordering::SeqCst) == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(fake.reads.load(Ordering::SeqCst), 2);
        let status =
            app.jobs.get(&job.id).unwrap().unwrap().metadata.unwrap()["armed_waits"].to_string();
        assert!(!status.contains("private-id") && !status.contains("fixture"));
        app.jobs.cancel(&job.id).unwrap();
        app.tick();
        for _ in 0..100 {
            if second_tx.is_closed() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(second_tx.is_closed());
    }
    #[tokio::test]
    async fn disabled_resource_wait_returns_an_error_without_a_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let app = WorkflowApplication::open(&dir.path().join("owner.db")).unwrap();
        let job = app
            .jobs
            .start("workflow", "disabled-resource", None)
            .unwrap();
        app.advance(job.id.clone(), "async function main() { return await wait({kind:'mcpResource',target:'fixture',uri:'fixture://inbox'}); }".into(), Journal::new()).await;
        app.tick();
        for _ in 0..100 {
            let saved = app.jobs.get(&job.id).unwrap().unwrap();
            if saved.state == JobState::Failed {
                assert_eq!(
                    saved.metadata.unwrap()["journal"]["0:wait"]["error"],
                    "resource waits are disabled"
                );
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("disabled resource wait remained suspended");
    }

    #[tokio::test]
    async fn answered_resource_position_stops_while_job_remains_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let app = WorkflowApplication::open(&dir.path().join("owner.db")).unwrap();
        let job = app
            .jobs
            .start("workflow", "resource-position", None)
            .unwrap();
        app.advance(job.id.clone(), "async function main() { return await wait({kind:'mcpResource',target:'fixture',uri:'fixture://inbox'}); }".into(), Journal::new()).await;
        app.jobs
            .update(&job.id, |job| {
                assert_eq!(job.state, JobState::Waiting);
                job.result.as_mut().unwrap()["journal"]["0:wait"] =
                    json!({"ok":false,"error":"resource wait deadline exceeded"});
            })
            .unwrap();
        tokio::time::timeout(
            Duration::from_millis(100),
            app.wait_resource_stopped(&job.id, "0:wait"),
        )
        .await
        .unwrap();
        app.jobs
            .update(&job.id, |job| {
                job.result.as_mut().unwrap()["pending"][0]["key"] = json!("1:wait");
            })
            .unwrap();
        assert!(
            tokio::time::timeout(
                Duration::from_millis(25),
                app.wait_resource_stopped(&job.id, "1:wait")
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn resource_deadline_and_status_survive_registry_restart() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("owner.db");
        let app = WorkflowApplication::open(&db).unwrap();
        let job = app.jobs.start("workflow", "deadline", None).unwrap();
        let deadline = unix_ms() + 100;
        let source = format!(
            "async function main() {{ try {{ await wait({{kind:'mcpResource',target:'fixture',uri:'fixture://inbox',deadlineMs:{deadline}}}); }} catch (e) {{ return 'expired'; }} }}"
        );
        app.advance(job.id.clone(), source, Journal::new()).await;
        let saved = app.jobs.get(&job.id).unwrap().unwrap();
        assert_eq!(
            saved.metadata.as_ref().unwrap()["armed_waits"][0]["deadline_ms"],
            deadline
        );
        assert!(
            !saved.metadata.as_ref().unwrap()["armed_waits"]
                .to_string()
                .contains("fixture")
        );
        drop(app);
        tokio::time::sleep(Duration::from_millis(150)).await;
        let reopened = WorkflowApplication::open(&db).unwrap();
        reopened.tick();
        for _ in 0..100 {
            if reopened.jobs.get(&job.id).unwrap().unwrap().state == JobState::Completed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let saved = reopened.jobs.get(&job.id).unwrap().unwrap();
        assert_eq!(saved.state, JobState::Completed);
        assert_eq!(saved.result, Some(json!("expired")));
        assert_eq!(
            saved.metadata.unwrap()["journal"]["0:wait"]["error"],
            "resource wait deadline exceeded"
        );
    }
    #[tokio::test]
    async fn resource_journal_answer_survives_restart_before_continuation() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("owner.db");
        let app = WorkflowApplication::open(&database).unwrap();
        let job = app.jobs.start("workflow", "resource-replay", None).unwrap();
        app.advance(job.id.clone(), "async function main() { return await wait({kind:'mcpResource',target:'fixture',uri:'fixture://inbox'}); }".into(), Journal::new()).await;
        app.jobs
            .update(&job.id, |job| {
                job.result.as_mut().unwrap()["journal"]["0:wait"] =
                    json!({"ok":true,"value":"saved"});
            })
            .unwrap();
        drop(app);
        let reopened = WorkflowApplication::open(&database).unwrap();
        reopened.tick();
        for _ in 0..100 {
            if reopened.jobs.get(&job.id).unwrap().unwrap().state == JobState::Completed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let saved = reopened.jobs.get(&job.id).unwrap().unwrap();
        assert_eq!(saved.state, JobState::Completed);
        assert_eq!(saved.result, Some(json!("saved")));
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
        let call = PendingCall {
            key: "0:agent.ask".into(),
            kind: "agent.ask".into(),
            args: json!({}),
        };
        let slot = json!(["instance", "model"]);
        assert!(!application.record_dispatch_attempt(&job.id, &call, slot.clone()));
        application
            .jobs
            .update(&job.id, |job| {
                job.state = JobState::Waiting;
                job.result = Some(json!({"dispatch": {"0:agent.ask": {}}}));
            })
            .unwrap();
        for _ in 0..5 {
            assert!(application.record_dispatch_attempt(&job.id, &call, slot.clone()));
        }
        assert!(!application.record_dispatch_attempt(&job.id, &call, slot));
        assert_eq!(first_dispatch(&application, &job.id)["attempts"], 5);
    }

    #[tokio::test]
    async fn workflow_model_slots_queue_and_recover_with_aimd() {
        struct ControlledTurns(std::sync::atomic::AtomicBool);
        impl WorkflowCompletionReader for ControlledTurns {
            fn completion(
                &self,
                native: &str,
                _: Option<&str>,
            ) -> Result<Option<WorkflowCompletion>, String> {
                if native == "native-0" {
                    return Err("429".into());
                }
                Ok(
                    (native == "native-1" && self.0.load(Ordering::SeqCst)).then(|| {
                        WorkflowCompletion {
                            message_id: "final".into(),
                            text: "done".into(),
                        }
                    }),
                )
            }
        }

        let directory = tempfile::tempdir().unwrap();
        let child = Arc::new(RetryingChild::default());
        let turns = Arc::new(ControlledTurns(false.into()));
        let application = retry_host(directory.path(), &child, turns.clone());
        let key = ("test-instance".to_owned(), "sol".to_owned());
        application
            .slots
            .lock()
            .unwrap()
            .limits
            .insert(key.clone(), 2);
        let start = |name: &str, model| {
            application.start_run(
                name.into(),
                format!("async function main() {{ return await ask('work', {{ model: '{model}', retries: 0 }}); }}"),
                Value::Null,
            ).unwrap()
        };
        let throttled = start("throttled", "sol");
        assert_eq!(
            terminal_with_ticks(&application, &throttled.id).await.state,
            JobState::Failed
        );
        assert_eq!(application.slots.lock().unwrap().limits[&key], 1);

        let first = start("first", "sol");
        wait_for_dispatch(&application, &first.id, "dispatched").await;
        let second = start("second", "sol");
        let other = start("other", "terra");
        wait_for_dispatch(&application, &second.id, "queued_for_slot").await;
        wait_for_dispatch(&application, &other.id, "dispatched").await;
        let queued_at = application
            .jobs
            .get(&second.id)
            .unwrap()
            .unwrap()
            .updated_at_ms;
        tokio::time::sleep(Duration::from_millis(10)).await;
        application.tick();
        assert_eq!(
            application
                .jobs
                .get(&second.id)
                .unwrap()
                .unwrap()
                .updated_at_ms,
            queued_at
        );
        assert_eq!(
            first_dispatch(&application, &second.id)["queued_for_slot"],
            true
        );
        assert_ne!(first_dispatch(&application, &second.id)["dispatched"], true);

        turns.0.store(true, Ordering::SeqCst);
        assert_eq!(
            terminal_with_ticks(&application, &first.id).await.state,
            JobState::Completed
        );
        assert_eq!(
            application.slots.lock().unwrap().limits[&key],
            2.min(ModelSlots::maximum())
        );
        wait_for_dispatch(&application, &second.id, "dispatched").await;
    }

    #[test]
    fn failed_workflow_record_clears_suspended_pending_calls() {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let job = application
            .jobs
            .start("workflow", "pending-test", None)
            .unwrap();
        application
            .jobs
            .update(&job.id, |job| {
                job.result = Some(json!({"pending": [{"kind": "agent.ask"}]}));
            })
            .unwrap();
        application.record(
            &job.id,
            JobState::Failed,
            Some("create session rejected".into()),
            None,
            json!({}),
        );
        let saved = application.jobs.get(&job.id).unwrap().unwrap();
        assert_eq!(saved.state, JobState::Failed);
        assert_eq!(saved.error.as_deref(), Some("create session rejected"));
        assert_eq!(saved.result.unwrap()["pending"], json!([]));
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

    struct CountingDeliver(Arc<AtomicUsize>, Option<std::time::Duration>);

    impl ApplicationPort for CountingDeliver {
        fn call<'a>(
            &'a self,
            _: &'a ConnectionIdentity,
            _: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                self.0.fetch_add(1, Ordering::SeqCst);
                if let Some(delay) = self.1 {
                    tokio::time::sleep(delay).await;
                }
                Some(CallToolResult::structured(json!({"outcome": "confirmed"})))
            })
        }
    }

    struct NoCompletion;

    struct SlowCompletion;

    struct HeldCompletion(Arc<AtomicBool>, Arc<AtomicBool>);
    impl WorkflowCompletionReader for HeldCompletion {
        fn completion(
            &self,
            _: &str,
            _: Option<&str>,
        ) -> Result<Option<WorkflowCompletion>, String> {
            self.0.store(true, Ordering::SeqCst);
            while !self.1.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(Some(WorkflowCompletion {
                message_id: "old".into(),
                text: "late".into(),
            }))
        }
    }

    impl WorkflowCompletionReader for SlowCompletion {
        fn completion(
            &self,
            _: &str,
            _: Option<&str>,
        ) -> Result<Option<WorkflowCompletion>, String> {
            std::thread::sleep(Duration::from_millis(500));
            Ok(None)
        }
    }

    impl WorkflowCompletionReader for NoCompletion {
        fn completion(
            &self,
            _: &str,
            _: Option<&str>,
        ) -> Result<Option<WorkflowCompletion>, String> {
            Ok(None)
        }
    }

    struct SequenceCompletion(Arc<Mutex<std::collections::VecDeque<String>>>);

    impl WorkflowCompletionReader for SequenceCompletion {
        fn completion(
            &self,
            _: &str,
            _: Option<&str>,
        ) -> Result<Option<WorkflowCompletion>, String> {
            Ok(self
                .0
                .lock()
                .expect("sequence completion is not poisoned")
                .pop_front()
                .map(|text| WorkflowCompletion {
                    message_id: text.clone(),
                    text,
                }))
        }
    }

    struct CursorAwareCompletion(Arc<Mutex<Vec<Option<String>>>>);

    impl WorkflowCompletionReader for CursorAwareCompletion {
        fn completion(
            &self,
            _: &str,
            last_message_id: Option<&str>,
        ) -> Result<Option<WorkflowCompletion>, String> {
            self.0
                .lock()
                .expect("cursor-aware completion is not poisoned")
                .push(last_message_id.map(str::to_owned));
            let (message_id, text) = match last_message_id {
                None => ("answer-1", r#"{"wrong":true}"#),
                Some("answer-1") => ("answer-2", r#"{"ok":true}"#),
                _ => return Ok(None),
            };
            Ok(Some(WorkflowCompletion {
                message_id: message_id.into(),
                text: text.into(),
            }))
        }
    }

    struct FakeChild(Arc<AtomicUsize>);

    impl ApplicationPort for FakeChild {
        fn call<'a>(
            &'a self,
            _: &'a ConnectionIdentity,
            request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                self.0.fetch_add(1, Ordering::SeqCst);
                let result = match request {
                    catalog::Request::Create(catalog::Create::Named { .. }) => {
                        json!({"session_ref":"child-session","native_session_id":"child-native"})
                    }
                    catalog::Request::Deliver(catalog::Deliver::Session {
                        request_key,
                        expected_turn,
                        ..
                    }) => {
                        if request_key.ends_with(":idle") {
                            assert_eq!(expected_turn.as_deref(), Some("turn-1"));
                            json!({"outcome":"confirmed","native_receipt_id":"probe-turn"})
                        } else {
                            json!({"outcome":"confirmed"})
                        }
                    }
                    _ => json!({"outcome":"confirmed"}),
                };
                Some(CallToolResult::structured(result))
            })
        }
    }

    struct RecordingChild(Arc<Mutex<Vec<Value>>>);

    impl ApplicationPort for RecordingChild {
        fn call<'a>(
            &'a self,
            _: &'a ConnectionIdentity,
            request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                match request {
                    catalog::Request::Create(catalog::Create::Named {
                        model,
                        reasoning_effort,
                        ..
                    }) => self
                        .0
                        .lock()
                        .expect("recording child is not poisoned")
                        .push(json!({"kind":"create","model":model,"effort":reasoning_effort})),
                    catalog::Request::Deliver(catalog::Deliver::Session {
                        settings,
                        session_ref,
                        request_key,
                        ..
                    }) => self
                        .0
                        .lock()
                        .expect("recording child is not poisoned")
                        .push(json!({
                            "kind":"deliver",
                            "session_ref":session_ref,
                            "request_key":request_key,
                            "effort":settings.and_then(|settings| settings.reasoning_effort)
                        })),
                    _ => {}
                }
                Some(CallToolResult::structured(json!({
                    "session_ref":"recorded-session",
                    "native_session_id":"recorded-native",
                    "outcome":"confirmed"
                })))
            })
        }
    }

    struct RefusingSchemaCorrectionChild(Arc<Mutex<Vec<Value>>>);

    impl ApplicationPort for RefusingSchemaCorrectionChild {
        fn call<'a>(
            &'a self,
            _: &'a ConnectionIdentity,
            request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                match request {
                    catalog::Request::Create(catalog::Create::Named { model, .. }) => {
                        self.0
                            .lock()
                            .expect("refusing child is not poisoned")
                            .push(json!({"kind":"create","model":model}));
                        Some(CallToolResult::structured(json!({
                            "session_ref":"refusing-session",
                            "native_session_id":"refusing-native"
                        })))
                    }
                    catalog::Request::Deliver(catalog::Deliver::Session {
                        request_key, ..
                    }) => {
                        let refuses_correction = request_key.ends_with(":schema:1");
                        self.0
                            .lock()
                            .expect("refusing child is not poisoned")
                            .push(json!({"kind":"deliver","request_key":request_key}));
                        if refuses_correction {
                            Some(CallToolResult::structured_error(json!({
                                "code":"delivery_refused",
                                "effect":"none"
                            })))
                        } else {
                            Some(CallToolResult::structured(json!({
                                "outcome":"confirmed"
                            })))
                        }
                    }
                    _ => Some(CallToolResult::structured(json!({"outcome":"confirmed"}))),
                }
            })
        }
    }

    fn principal() -> ConnectionIdentity {
        ConnectionIdentity::new(
            Caller::Principal(VerifiedPrincipal {
                id: PrincipalId("owner".into()),
            }),
            None,
        )
    }

    fn hosted(directory: &Path, deliver: Arc<dyn ApplicationPort>) -> Arc<WorkflowApplication> {
        Arc::new(
            WorkflowApplication::open(&directory.join("owner.db"))
                .unwrap()
                .with_host(WorkflowHost {
                    identity: principal(),
                    create: deliver.clone(),
                    create_resolver: None,
                    deliver,
                    mcp: None,
                    callback: None,
                    reader: Arc::new(NoCompletion),
                    instance_ref: "test-instance".into(),
                    cwd: directory.to_string_lossy().into_owned(),
                    reads: OnceLock::new(),
                }),
        )
    }

    /// Wait until the run reaches a terminal state and return its record.
    async fn terminal(application: &WorkflowApplication, id: &str) -> JobRecord {
        for _ in 0..1000 {
            if let Some(job) = application.jobs.get(id).unwrap()
                && job.state.terminal()
            {
                return job;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!(
            "run did not finish: {:?}",
            application.jobs.get(id).unwrap()
        );
    }

    async fn terminal_with_ticks(application: &WorkflowApplication, id: &str) -> JobRecord {
        for _ in 0..1000 {
            application.tick();
            if let Some(job) = application.jobs.get(id).unwrap()
                && job.state.terminal()
            {
                return job;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!(
            "run did not finish: {:?}",
            application.jobs.get(id).unwrap()
        );
    }

    #[tokio::test]
    async fn run_args_and_trigger_events_reach_main() {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let job = application
            .start_run(
                "echo-args".into(),
                "export default async function main(args: { repos: string[] }) {\n  return { count: args.repos.length, first: args.repos[0] };\n}".into(),
                json!({"repos": ["a", "b"]}),
            )
            .unwrap();
        let done = terminal(&application, &job.id).await;
        assert_eq!(done.state, JobState::Completed, "{done:?}");
        assert_eq!(done.result, Some(json!({"count": 2, "first": "a"})));

        let string_job = application
            .start_run(
                "string-args".into(),
                "export default async function main(args: { first: string }) { return { first: args.first }; }"
                    .into(),
                json!(r#"{"first":"decoded"}"#),
            )
            .unwrap();
        let string_done = terminal(&application, &string_job.id).await;
        assert_eq!(string_done.state, JobState::Completed, "{string_done:?}");
        assert_eq!(string_done.result, Some(json!({"first": "decoded"})));

        let saved = application
            .call(
                &principal(),
                catalog::Request::Workflow(catalog::Workflow::Save {
                    instance_ref: None,
                    name: "hooked".into(),
                    source: "export const on = { webhook: { source: \"test\" } };\nexport default async function main(event: { payload: { id: number } }) {\n  const t = await now();\n  return { id: event.payload.id, t };\n}".into(),
                    triggers: None,
                    expected_revision: None,
                }),
            )
            .await
            .unwrap();
        assert_ne!(saved.is_error, Some(true), "{saved:?}");
        let runs = application
            .trigger_event(&json!({"source":"test","event":"push","payload":{"id":7}}))
            .unwrap();
        let done = terminal(&application, &runs[0].id).await;
        assert_eq!(done.state, JobState::Completed, "{done:?}");
        assert_eq!(done.result.unwrap()["id"], json!(7));
        let automation = application
            .workflows
            .list_automations(Some("hooked"))
            .unwrap()
            .remove(0);
        application
            .workflows
            .set_automation(&automation.automation_ref, automation.revision, false)
            .unwrap();
        assert!(
            application
                .trigger_event(&json!({"source":"test","event":"push","payload":{"id":8}}))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            application
                .list_runs(Some("hooked"), None, None)
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn structured_ask_corrects_in_the_same_child_session() {
        let directory = tempfile::tempdir().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let answers = Arc::new(Mutex::new(std::collections::VecDeque::from([
            r#"{"wrong":true}"#.to_owned(),
            r#"{"ok":true}"#.to_owned(),
        ])));
        let application = Arc::new(
            WorkflowApplication::open(&directory.path().join("owner.db"))
                .unwrap()
                .with_host(WorkflowHost {
                    identity: principal(),
                    create: Arc::new(RecordingChild(Arc::clone(&requests))),
                    create_resolver: None,
                    deliver: Arc::new(RecordingChild(Arc::clone(&requests))),
                    mcp: None,
                    callback: None,
                    reader: Arc::new(SequenceCompletion(answers)),
                    instance_ref: "test-instance".into(),
                    cwd: directory.path().to_string_lossy().into_owned(),
                    reads: OnceLock::new(),
                }),
        );
        let job = application
            .start_run(
                "structured".into(),
                r#"export default async function main() {
                    return await ask("return json", { schema: {
                        type: "object", additionalProperties: false, required: ["ok"],
                        properties: { ok: { type: "boolean" } }
                    }, route: [{ model: "gpt-6.1-terra", harness: "codex" }] });
                }"#
                .into(),
                Value::Null,
            )
            .unwrap();
        let done = terminal_with_ticks(&application, &job.id).await;
        assert_eq!(done.state, JobState::Completed, "{done:?}");
        assert_eq!(done.result, Some(json!({"ok": true})));
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 3, "create, initial, correction");
        assert_eq!(requests[1]["session_ref"], json!("recorded-session"));
        assert_eq!(requests[2]["session_ref"], json!("recorded-session"));
        assert!(
            requests[1]["request_key"]
                .as_str()
                .unwrap()
                .ends_with(":0:agent.ask")
        );
        assert!(
            requests[2]["request_key"]
                .as_str()
                .unwrap()
                .ends_with(":0:agent.ask:schema:1")
        );
    }

    #[tokio::test]
    async fn non_codex_dispatch_omits_unsupported_create_options() {
        let directory = tempfile::tempdir().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let child = Arc::new(RecordingChild(Arc::clone(&requests)));
        let application = Arc::new(
            WorkflowApplication::open(&directory.path().join("owner.db"))
                .unwrap()
                .with_host(WorkflowHost {
                    identity: principal(),
                    create: child.clone(),
                    create_resolver: None,
                    deliver: child,
                    mcp: None,
                    callback: None,
                    reader: Arc::new(NoCompletion),
                    instance_ref: "test-instance".into(),
                    cwd: directory.path().to_string_lossy().into_owned(),
                    reads: OnceLock::new(),
                }),
        );
        let _job = application
            .start_run(
                "non-codex-options".into(),
                "export default async function main() { return await ask('x', { route: [{ model: 'gpt-6.1-terra', harness: 'opencode', effort: 'low' }] }); }".into(),
                Value::Null,
            )
            .unwrap();
        for _ in 0..100 {
            application.tick();
            if requests.lock().unwrap().len() >= 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let requests = requests.lock().unwrap();
        assert_eq!(requests[0]["model"], Value::Null);
        assert_eq!(requests[0]["effort"], Value::Null);
        assert_eq!(requests[1]["effort"], Value::Null);
    }

    #[tokio::test]
    async fn dispatch_carries_default_and_step_effort_to_create_and_deliver() {
        let directory = tempfile::tempdir().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let child = Arc::new(RecordingChild(Arc::clone(&requests)));
        let application = Arc::new(
            WorkflowApplication::open(&directory.path().join("owner.db"))
                .unwrap()
                .with_host(WorkflowHost {
                    identity: principal(),
                    create: child.clone(),
                    create_resolver: None,
                    deliver: child,
                    mcp: None,
                    callback: None,
                    reader: Arc::new(NoCompletion),
                    instance_ref: "test-instance".into(),
                    cwd: directory.path().to_string_lossy().into_owned(),
                    reads: OnceLock::new(),
                }),
        );
        for (source, expected) in [
            (
                "async function main() { return await ask('x', { route: [{ model: 'gpt-6.1-terra' }] }); }",
                "high",
            ),
            (
                "async function main() { return await ask('x', { route: [{ model: 'gpt-6.1-terra', effort: 'light' }] }); }",
                "low",
            ),
        ] {
            let job = application
                .jobs
                .start("workflow", format!("effort-{expected}"), None)
                .unwrap();
            application
                .advance(job.id.clone(), source.into(), Journal::new())
                .await;
            for _ in 0..100 {
                application.tick();
                if requests.lock().unwrap().len() >= if expected == "high" { 2 } else { 4 } {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        }
        let requests = requests.lock().unwrap();
        assert_eq!(
            requests[0],
            json!({"kind":"create","model":"gpt-6.1-terra","effort":"high"})
        );
        assert_eq!(requests[1]["effort"], json!("high"));
        assert_eq!(
            requests[2],
            json!({"kind":"create","model":"gpt-6.1-terra","effort":"low"})
        );
        assert_eq!(requests[3]["effort"], json!("low"));
    }

    #[tokio::test]
    async fn schema_mismatch_after_two_corrections_falls_back_to_the_next_route() {
        let directory = tempfile::tempdir().unwrap();
        let deliveries = Arc::new(AtomicUsize::new(0));
        let answers = Arc::new(Mutex::new(std::collections::VecDeque::from([
            r#"{"wrong":1}"#.to_owned(),
            r#"{"wrong":2}"#.to_owned(),
            r#"{"wrong":3}"#.to_owned(),
            r#"{"ok":true}"#.to_owned(),
        ])));
        let application = Arc::new(
            WorkflowApplication::open(&directory.path().join("owner.db"))
                .unwrap()
                .with_host(WorkflowHost {
                    identity: principal(),
                    create: Arc::new(FakeChild(Arc::clone(&deliveries))),
                    create_resolver: None,
                    deliver: Arc::new(FakeChild(Arc::clone(&deliveries))),
                    mcp: None,
                    callback: None,
                    reader: Arc::new(SequenceCompletion(answers)),
                    instance_ref: "test-instance".into(),
                    cwd: directory.path().to_string_lossy().into_owned(),
                    reads: OnceLock::new(),
                }),
        );
        let job = application
            .start_run(
                "schema-fallback".into(),
                r#"export default async function main() {
                    return await ask("return json", { schema: {
                        type: "object", additionalProperties: false, required: ["ok"],
                        properties: { ok: { type: "boolean" } }
                    }, route: [{ model: "gpt-6.1-terra", harness: "codex" }, { model: "gpt-6.2-sol", harness: "codex" }] });
                }"#
                .into(),
                Value::Null,
            )
            .unwrap();
        let done = terminal_with_ticks(&application, &job.id).await;
        assert_eq!(done.state, JobState::Completed, "{done:?}");
        assert_eq!(done.result, Some(json!({"ok": true})));
        assert_eq!(deliveries.load(Ordering::SeqCst), 7);
    }

    #[tokio::test]
    async fn refused_schema_correction_falls_back_to_the_next_route() {
        let directory = tempfile::tempdir().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let answers = Arc::new(Mutex::new(std::collections::VecDeque::from([
            r#"{"wrong":true}"#.to_owned(),
            r#"{"ok":true}"#.to_owned(),
        ])));
        let application = Arc::new(
            WorkflowApplication::open(&directory.path().join("owner.db"))
                .unwrap()
                .with_host(WorkflowHost {
                    identity: principal(),
                    create: Arc::new(RefusingSchemaCorrectionChild(Arc::clone(&requests))),
                    create_resolver: None,
                    deliver: Arc::new(RefusingSchemaCorrectionChild(Arc::clone(&requests))),
                    mcp: None,
                    callback: None,
                    reader: Arc::new(SequenceCompletion(answers)),
                    instance_ref: "test-instance".into(),
                    cwd: directory.path().to_string_lossy().into_owned(),
                    reads: OnceLock::new(),
                }),
        );
        let job = application
            .start_run(
                "schema-refusal-fallback".into(),
                r#"export default async function main() {
                    return await ask("return json", { schema: {
                        type: "object", additionalProperties: false, required: ["ok"],
                        properties: { ok: { type: "boolean" } }
                    }, route: [{ model: "gpt-6.1-terra", harness: "codex" }, { model: "gpt-6.2-sol", harness: "codex" }] });
                }"#
                .into(),
                Value::Null,
            )
            .unwrap();
        let done = terminal_with_ticks(&application, &job.id).await;
        assert_eq!(done.state, JobState::Completed, "{done:?}");
        assert_eq!(done.result, Some(json!({"ok": true})));
        let creates = requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request["kind"] == "create")
            .map(|request| request["model"].clone())
            .collect::<Vec<_>>();
        assert_eq!(creates, vec![json!("gpt-6.1-terra"), json!("gpt-6.2-sol")]);
    }

    #[tokio::test]
    async fn dispatch_success_or_failure_cannot_overwrite_a_requested_stop() {
        struct StopOnDelivery(Arc<JobRegistry>, String, bool);
        impl ApplicationPort for StopOnDelivery {
            fn call<'a>(
                &'a self,
                _: &'a ConnectionIdentity,
                request: catalog::Request,
            ) -> ApplicationFuture<'a> {
                Box::pin(async move {
                    if matches!(request, catalog::Request::Deliver(_)) {
                        self.0.cancel(&self.1).unwrap();
                        return Some(if self.2 {
                            CallToolResult::structured(json!({"outcome":"confirmed"}))
                        } else {
                            CallToolResult::structured_error(
                                json!({"code":"refused","effect":"none"}),
                            )
                        });
                    }
                    Some(CallToolResult::structured(
                        json!({"session_ref":"worker","address":{"native_session_id":"native"}}),
                    ))
                })
            }
        }
        for delivered in [true, false] {
            let directory = tempfile::tempdir().unwrap();
            let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
            let job = app
                .jobs
                .start("workflow", "stop-dispatch-race", None)
                .unwrap();
            app.jobs
                .update(&job.id, |job| job.state = JobState::Waiting)
                .unwrap();
            let child = Arc::new(StopOnDelivery(app.jobs.clone(), job.id.clone(), delivered));
            let host = Arc::new(WorkflowHost {
                identity: principal(),
                create: child.clone(),
                deliver: child,
                create_resolver: None,
                reader: Arc::new(SequenceCompletion(Arc::new(Mutex::new(Default::default())))),
                mcp: None,
                callback: None,
                instance_ref: "fixture".into(),
                cwd: "/tmp/worktree".into(),
                reads: OnceLock::new(),
            });
            let call = PendingCall {
                key: "0:agent.ask".into(),
                kind: "agent.ask".into(),
                args: json!({"prompt":"fixture","mutating":true}),
            };
            app.jobs
                .update(&job.id, |job| {
                    job.result = Some(json!({"pending": [&call], "dispatch": {}}));
                })
                .unwrap();
            app.dispatch_agent(job.id.clone(), String::new(), Journal::new(), call, host)
                .await;
            let stopped = app.jobs.get(&job.id).unwrap().unwrap();
            assert_eq!(stopped.state, JobState::Cancelling, "delivered={delivered}");
            assert_eq!(
                repair_worker(&stopped).is_some(),
                delivered,
                "delivered={delivered}"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_mutating_worker_fences_an_aliased_worktree_until_confirmed() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("checkout");
        let alias = directory.path().join("alias");
        let other_path = directory.path().join("other");
        fs::create_dir(&path).unwrap();
        fs::create_dir(&other_path).unwrap();
        std::os::unix::fs::symlink(&path, &alias).unwrap();
        let answers = Arc::new(Mutex::new(std::collections::VecDeque::new()));
        let child = Arc::new(FakeChild(Arc::new(AtomicUsize::new(0))));
        let app = WorkflowApplication::open(&directory.path().join("owner.db"))
            .unwrap()
            .with_host(WorkflowHost {
                identity: principal(),
                create: child.clone(),
                deliver: child,
                create_resolver: None,
                reader: Arc::new(SequenceCompletion(answers.clone())),
                mcp: None,
                callback: None,
                instance_ref: "fixture".into(),
                cwd: "/tmp/worktree".into(),
                reads: OnceLock::new(),
            });
        let metadata = json!({"args":{"repo":"owner/repo","pr":2,"worktree":path},
            "repair_worker":{"native_session_id":"worker","key":"2:agent.ask"}});
        let (job, _) = app
            .jobs
            .admit(
                "workflow",
                "coderabbit-fix:previous",
                None,
                Some(metadata),
                |_| false,
            )
            .unwrap();
        app.jobs
            .update(&job.id, |job| job.state = JobState::Failed)
            .unwrap();
        let candidate =
            json!({"args":{"repo":"owner/repo","pr":3,"worktree":alias},"isolated_policy":"pin"});
        let failed = app.jobs.get(&job.id).unwrap().unwrap();
        assert!(repair_conflicts(&failed, &candidate, true));
        assert!(repair_conflicts(&failed, &candidate, false));
        let mut alternative = candidate.clone();
        alternative["args"]["worktree"] = json!(format!("{}/", path.display()));
        assert!(repair_conflicts(&failed, &alternative, false));
        alternative["args"]["worktree"] = json!(other_path);
        assert!(!repair_conflicts(&failed, &alternative, false));
        let (queued, _) = app
            .jobs
            .admit(
                "workflow",
                "coderabbit-fix:github:1:3",
                None,
                Some(candidate.clone()),
                |_| false,
            )
            .unwrap();
        app.tick();
        assert_eq!(
            app.jobs.get(&queued.id).unwrap().unwrap().state,
            JobState::Queued
        );
        answers.lock().unwrap().push_back("done".into());
        app.tick();
        let confirmed = app.jobs.get(&job.id).unwrap().unwrap();
        assert_eq!(confirmed.updated_at_ms, failed.updated_at_ms);
        assert_eq!(confirmed.state, JobState::Failed);
        assert!(!repair_conflicts(&confirmed, &candidate, true));
        assert_eq!(
            app.jobs.get(&queued.id).unwrap().unwrap().state,
            JobState::Queued
        );
    }

    #[tokio::test]
    async fn overlapping_remote_answers_keep_both_journal_entries() {
        let directory = tempfile::tempdir().unwrap();
        let application = hosted(directory.path(), Arc::new(FakeChild(Arc::default())));
        let source =
            "async function main() { return await Promise.all([ask('first'), ask('second')]); }";
        let initial = Journal::new();
        let StepResult::Suspended(pending) = run_step(source, &initial, &Value::Null) else {
            panic!("both asks should be pending");
        };
        let job = application
            .jobs
            .start("workflow", "parallel", None)
            .unwrap();
        application
            .jobs
            .update(&job.id, |job| {
                job.state = JobState::Waiting;
                job.result =
                    Some(json!({"source": source, "journal": initial, "pending": pending}));
            })
            .unwrap();

        // Both remote polls started before either answer was stored.
        let settle = |index: usize| {
            let call = &pending[index];
            let completion = WorkflowCompletion {
                message_id: format!("message-{index}"),
                text: index.to_string(),
            };
            let dispatch = json!({"remote": true});
            let application = &application;
            let id = &job.id;
            let initial = &initial;
            async move {
                application
                    .settle_agent_answer(
                        id,
                        source,
                        initial,
                        call,
                        &dispatch,
                        &completion,
                        application.host.as_ref().unwrap().clone(),
                    )
                    .await;
            }
        };
        settle(0).await;
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let stored = application.jobs.get(&job.id).unwrap().unwrap();
                if stored.state == JobState::Waiting {
                    assert_eq!(stored.result.unwrap()["journal"]["0:agent.ask"]["value"], 0);
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        settle(1).await;
        let done = tokio::time::timeout(Duration::from_secs(2), terminal(&application, &job.id))
            .await
            .expect("both remote answers should complete the workflow");
        assert_eq!(done.state, JobState::Completed);
        assert_eq!(done.result.unwrap(), json!([0, 1]));
    }

    #[tokio::test]
    async fn schema_correction_does_not_reopen_a_cancelling_workflow() {
        let directory = tempfile::tempdir().unwrap();
        let child = Arc::new(RecordingChild(Arc::new(Mutex::new(Vec::new()))));
        let application = Arc::new(
            WorkflowApplication::open(&directory.path().join("owner.db"))
                .unwrap()
                .with_host(WorkflowHost {
                    identity: principal(),
                    create: child.clone(),
                    create_resolver: None,
                    deliver: child.clone(),
                    mcp: None,
                    callback: None,
                    reader: Arc::new(NoCompletion),
                    instance_ref: "test-instance".into(),
                    cwd: directory.path().to_string_lossy().into_owned(),
                    reads: OnceLock::new(),
                }),
        );
        let call = PendingCall {
            key: "0:agent.ask".into(),
            kind: "agent.ask".into(),
            args: json!({}),
        };
        let dispatch = json!({
            "session_ref": "recorded-session",
            "schema": {"type":"object","required":["ok"]},
            "schema_attempts": 0,
            "schema_retries": 2
        });
        let job = application
            .jobs
            .start("workflow", "cancelling", None)
            .unwrap();
        application
            .jobs
            .update(&job.id, |job| {
                job.result = Some(json!({
                    "pending": [call],
                    "dispatch": {"0:agent.ask": dispatch}
                }));
                job.state = JobState::Waiting;
            })
            .unwrap();
        application.jobs.cancel(&job.id).unwrap();
        let dispatch = json!({
            "session_ref": "recorded-session",
            "schema": {"type":"object","required":["ok"]},
            "schema_attempts": 0,
            "schema_retries": 2
        });
        application
            .settle_agent_answer(
                &job.id,
                "source",
                &Journal::new(),
                &PendingCall {
                    key: "0:agent.ask".into(),
                    kind: "agent.ask".into(),
                    args: json!({}),
                },
                &dispatch,
                &WorkflowCompletion {
                    message_id: "answer-1".into(),
                    text: r#"{"wrong":true}"#.into(),
                },
                application.host.as_ref().unwrap().clone(),
            )
            .await;
        assert!(child.0.lock().unwrap().is_empty());
        assert_eq!(
            application.jobs.get(&job.id).unwrap().unwrap().state,
            JobState::Cancelling
        );
    }

    #[tokio::test]
    async fn main_without_return_completes_with_null() {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let job = application
            .start_run(
                "quiet".into(),
                "export default async function main() {\n  await log(\"done\");\n}".into(),
                Value::Null,
            )
            .unwrap();
        let done = terminal(&application, &job.id).await;
        assert_eq!(done.state, JobState::Completed, "{done:?}");
        // JSON null and an absent result read the same; the run is complete either way.
        assert!(done.result.is_none());
        assert_eq!(done.metadata.unwrap()["events"][0]["value"], json!("done"));
    }

    #[tokio::test]
    async fn unsupported_wait_kind_fails_with_an_explanation() {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let job = application
            .start_run(
                "wait-session".into(),
                "export default async function main() {\n  await wait({ kind: \"session\", session_ref: \"session:x\" });\n  return 1;\n}".into(),
                Value::Null,
            )
            .unwrap();
        let done = terminal(&application, &job.id).await;
        assert_eq!(done.state, JobState::Failed, "{done:?}");
        let error = done.error.unwrap();
        assert!(
            error.contains('\'') && error.contains("session") && error.contains("timer"),
            "{error}"
        );
    }

    #[test]
    fn readable_child_titles_keep_meaning_and_omit_job_ids() {
        assert_eq!(
            child_title("review", Some("development"), "ignored"),
            "review · development"
        );
        assert_eq!(
            child_title("review", None, "Fix, the tests!\nextra"),
            "review · Fix the tests"
        );
        assert_eq!(
            child_title(
                "review",
                None,
                "one two three four five six seven eight nine ten"
            ),
            "review · one two three four five six seven eight"
        );
        let title = child_title(
            "a-very-long-workflow-name-that-should-be-shortened-significantly",
            Some("development"),
            "ignored",
        );
        assert!(title.chars().count() <= 60 && title.ends_with("development"));
        assert!(!child_title("job-abcd", None, "job-123 fix").contains("job-"));
    }

    #[tokio::test]
    async fn opt_in_cpu_budget_stops_spinning_workflow() {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let job = application
            .start_run_with_limit(
                "budget".into(),
                "export default async function main() { while (true) {} }".into(),
                Value::Null,
                Some(30),
            )
            .unwrap();
        let done = terminal(&application, &job.id).await;
        assert_eq!(done.state, JobState::Failed);
        assert!(done.error.unwrap().starts_with("cpu_budget_exceeded:"));
    }
    #[tokio::test]
    async fn manual_retry_uses_requested_cpu_budget() {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let start = |limit| application.admit_workflow_run(
            "budget-retry".into(),
            "export const limits = { cpuMs: 30 }; export default async function main() { while (true) {} }".into(),
            Value::Null, limit, Some("retry".into()), None,
        );
        let job = start(None).unwrap();
        assert_eq!(terminal(&application, &job.id).await.state, JobState::Failed);
        assert_eq!(start(None).unwrap().id, job.id);
        assert_eq!(start(Some(30)).unwrap_err(), "workflow_request_key_conflict");
    }
    #[tokio::test]
    async fn exported_cpu_budget_stops_spinning_workflow() {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let job = application.start_run("exported-budget".into(), "export const limits = { cpuMs: 30 }; export default async function main() { while (true) {} }".into(), Value::Null).unwrap();
        let done = terminal(&application, &job.id).await;
        assert_eq!(done.state, JobState::Failed);
        assert!(done.error.unwrap().starts_with("cpu_budget_exceeded:"));
    }
    #[tokio::test]
    async fn exported_cpu_budget_interrupts_top_level_loop() {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let job = application.start_run("exported-top-level-budget".into(), "export const limits = { cpuMs: 30 }; while (true) {} export default async function main() { return 1; }".into(), Value::Null).unwrap();
        let done = terminal(&application, &job.id).await;
        assert_eq!(done.state, JobState::Failed);
        assert!(done.error.unwrap().starts_with("cpu_budget_exceeded:"));
    }
    #[tokio::test]
    async fn cpu_budget_does_not_count_time_spent_waiting() {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let job = application
            .start_run_with_limit(
                "waiting-budget".into(),
                "export default async function main() { await sleep(300); return 42; }".into(),
                Value::Null,
                Some(100),
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            application.tick();
            let current = application.jobs.get(&job.id).unwrap().unwrap();
            if current.state.terminal() {
                assert_eq!(current.state, JobState::Completed, "{current:?}");
                break;
            }
            assert!(Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn cancellation_stops_open_child_and_records_outcome() {
        let directory = tempfile::tempdir().unwrap();
        let stops = Arc::new(AtomicUsize::new(0));
        let port: Arc<dyn ApplicationPort> = Arc::new(CountingDeliver(stops.clone(), None));
        let application = hosted(directory.path(), port.clone());
        application.attach_reads(port);
        let job = application
            .jobs
            .start("workflow", "cancel-child", None)
            .unwrap();
        application
            .jobs
            .update(&job.id, |job| {
                job.state = JobState::Waiting;
                job.result = Some(
                    json!({"pending":[{"key":"0:agent.ask", "kind":"agent.ask", "args":{}}],
                "dispatch":{"0:agent.ask":{"session_ref":"session:child"}}, "journal":{}}),
                );
            })
            .unwrap();
        application.jobs.cancel(&job.id).unwrap();
        application.tick();
        let done = terminal(&application, &job.id).await;
        assert_eq!(done.state, JobState::Cancelled);
        assert_eq!(stops.load(Ordering::SeqCst), 1);
        assert_eq!(done.metadata.unwrap()["events"][0]["kind"], "cancel");
    }

    #[tokio::test]
    async fn stale_poll_cannot_resume_cancelled_or_resolved_workflow() {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let dispatch = json!({"native_session_id":"child", "session_ref":"session:child"});
        let mut answer = Journal::new();
        answer.insert(
            "0:agent.ask".into(),
            JournalValue::Ok {
                ok: true,
                value: json!("late"),
            },
        );
        for resolved in [false, true] {
            let job = application
                .jobs
                .start("workflow", format!("stale-{resolved}"), None)
                .unwrap();
            application.jobs.update(&job.id, |job| {
                job.state = JobState::Waiting;
                job.result = Some(json!({"journal": if resolved {json!({"0:agent.ask":{"ok":true,"value":"first"}})} else {json!({})},
                    "pending":[{"key":"0:agent.ask", "kind":"agent.ask", "args":{}}],
                    "dispatch":{"0:agent.ask":dispatch}}));
            }).unwrap();
            if !resolved {
                application.jobs.cancel(&job.id).unwrap();
            }
            application.spawn_advance_from_poll(
                job.id.clone(),
                "async function main() {}".into(),
                answer.clone(),
                "0:agent.ask".into(),
                dispatch.clone(),
                Some("late".into()),
            );
            let after = application.jobs.get(&job.id).unwrap().unwrap();
            assert_eq!(
                after.state,
                if resolved {
                    JobState::Waiting
                } else {
                    JobState::Cancelling
                }
            );
        }
    }

    #[tokio::test]
    async fn stale_reader_result_is_discarded_after_child_changes() {
        let directory = tempfile::tempdir().unwrap();
        let started = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let port: Arc<dyn ApplicationPort> =
            Arc::new(CountingDeliver(Arc::new(AtomicUsize::new(0)), None));
        let application = WorkflowApplication::open(&directory.path().join("owner.db"))
            .unwrap()
            .with_host(WorkflowHost {
                identity: principal(),
                create: port.clone(),
                create_resolver: None,
                deliver: port,
                mcp: None,
                callback: None,
                reader: Arc::new(HeldCompletion(started.clone(), release.clone())),
                instance_ref: "test".into(),
                cwd: directory.path().to_string_lossy().into_owned(),
                reads: OnceLock::new(),
            });
        let job = application
            .jobs
            .start("workflow", "stale-reader", None)
            .unwrap();
        let call = PendingCall {
            key: "0:agent.ask".into(),
            kind: "agent.ask".into(),
            args: json!({}),
        };
        let dispatch = json!({"native_session_id":"old", "session_ref":"child", "dispatched":true});
        application
            .jobs
            .update(&job.id, |job| {
                job.state = JobState::Waiting;
                job.result = Some(
                    json!({"pending":[call], "dispatch":{"0:agent.ask":dispatch}, "journal":{}}),
                );
            })
            .unwrap();
        assert!(poll_matches(
            &application.jobs.get(&job.id).unwrap().unwrap(),
            &call.key,
            &dispatch
        ));
        application.poll_local(
            &job.id,
            "async function main() {}",
            &Journal::new(),
            &call,
            &dispatch,
            "old",
        );
        tokio::time::timeout(Duration::from_secs(2), async {
            while !started.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        application
            .jobs
            .update(&job.id, |job| {
                job.result.as_mut().unwrap()["dispatch"]["0:agent.ask"]["native_session_id"] =
                    json!("new")
            })
            .unwrap();
        release.store(true, Ordering::SeqCst);
        tokio::time::timeout(Duration::from_secs(2), async {
            while application
                .inflight
                .lock()
                .unwrap()
                .contains_key(&format!("poll:{}:0:agent.ask", job.id))
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let after = application.jobs.get(&job.id).unwrap().unwrap();
        assert_eq!(after.state, JobState::Waiting);
        assert!(!poll_matches(&after, &call.key, &dispatch));
        assert_eq!(after.result.unwrap()["journal"], json!({}));
    }
    #[tokio::test]
    async fn spinner_status_and_cancel_remain_responsive() {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let job = application.jobs.start("workflow", "spinner", None).unwrap();
        application.spawn_advance(
            job.id.clone(),
            "async function main() { while (true) {} }".into(),
            Journal::new(),
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        let status = application
            .call(
                &principal(),
                catalog::Request::Workflow(catalog::Workflow::Status {
                    instance_ref: None,
                    run_id: job.id.clone(),
                }),
            )
            .await
            .unwrap();
        assert_ne!(status.is_error, Some(true));
        application
            .call(
                &principal(),
                catalog::Request::Workflow(catalog::Workflow::Cancel {
                    instance_ref: None,
                    run_id: job.id.clone(),
                }),
            )
            .await
            .unwrap();
        application.tick();
        assert_eq!(
            terminal(&application, &job.id).await.state,
            JobState::Cancelled
        );
    }

    #[tokio::test]
    async fn completion_poll_does_not_block_tick() {
        let directory = tempfile::tempdir().unwrap();
        let port: Arc<dyn ApplicationPort> =
            Arc::new(CountingDeliver(Arc::new(AtomicUsize::new(0)), None));
        let application = WorkflowApplication::open(&directory.path().join("owner.db"))
            .unwrap()
            .with_host(WorkflowHost {
                identity: principal(),
                create: port.clone(),
                create_resolver: None,
                deliver: port,
                mcp: None,
                callback: None,
                reader: Arc::new(SlowCompletion),
                instance_ref: "test".into(),
                cwd: directory.path().to_string_lossy().into_owned(),
                reads: OnceLock::new(),
            });
        let job = application.jobs.start("workflow", "poll", None).unwrap();
        application
            .jobs
            .update(&job.id, |job| {
                job.state = JobState::Waiting;
                job.result = Some(json!({"source":"async function main() {}", "journal":{},
                "pending":[{"key":"0:agent.ask", "kind":"agent.ask", "args":{}}],
                "dispatch":{"0:agent.ask":{"dispatched":true,"native_session_id":"child"}}}));
            })
            .unwrap();
        let start = std::time::Instant::now();
        application.tick();
        assert!(
            start.elapsed() < Duration::from_millis(250),
            "poll blocked tick: {:?}",
            start.elapsed()
        );
    }

    #[tokio::test]
    async fn cancellation_interrupts_a_synchronous_step() {
        let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&cancelled);
        let task = tokio::task::spawn_blocking(move || {
            run_step_interruptible(
                "async function main() { while (true) {} }",
                &Journal::new(),
                &Value::Null,
                true,
                flag,
                None,
            )
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
        let result = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("step did not stop")
            .unwrap();
        assert!(matches!(result, StepResult::Failed(_)));
    }

    #[tokio::test]
    async fn long_synchronous_workflow_does_not_block_another_run() {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let slow = application.jobs.start("workflow", "slow", None).unwrap();
        let fast = application.jobs.start("workflow", "fast", None).unwrap();
        let started = std::time::Instant::now();
        application.spawn_advance(slow.id.clone(), "async function main() { let n = 0; for (let i = 0; i < 20000000; i++) n += i; return n; }".into(), Journal::new());
        tokio::task::yield_now().await;
        application.spawn_advance(
            fast.id.clone(),
            "async function main() { return 42; }".into(),
            Journal::new(),
        );
        let done = terminal(&application, &fast.id).await;
        assert_eq!(done.state, JobState::Completed);
        let slow_record = application.jobs.get(&slow.id).unwrap().unwrap();
        assert_eq!(slow_record.state, JobState::Running, "{slow_record:?}");
        assert!(
            started.elapsed() < Duration::from_millis(600),
            "fast run was blocked for {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn waiting_workflow_without_snapshot_fails() {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let job = application
            .jobs
            .start("workflow", "missing-snapshot", None)
            .unwrap();
        application
            .jobs
            .update(&job.id, |job| job.state = JobState::Waiting)
            .unwrap();
        application.tick();
        let job = application.jobs.get(&job.id).unwrap().unwrap();
        assert_eq!(job.state, JobState::Failed);
        assert_eq!(job.error.as_deref(), Some("workflow_snapshot_missing"));
    }

    #[tokio::test]
    async fn cancel_reaches_a_terminal_state() {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let job = application
            .jobs
            .start("workflow", "cancel-test", None)
            .unwrap();
        application
            .advance(
                job.id.clone(),
                "async function main() { await sleep(60000); return \"slept\"; }".into(),
                Journal::new(),
            )
            .await;
        assert_eq!(
            application.jobs.get(&job.id).unwrap().unwrap().state,
            JobState::Waiting
        );
        let cancelled = application
            .call(
                &principal(),
                catalog::Request::Workflow(catalog::Workflow::Cancel {
                    instance_ref: None,
                    run_id: job.id.clone(),
                }),
            )
            .await
            .unwrap();
        assert_ne!(cancelled.is_error, Some(true));
        application.tick();
        assert_eq!(
            application.jobs.get(&job.id).unwrap().unwrap().state,
            JobState::Cancelled
        );
    }

    #[tokio::test]
    async fn long_args_still_produce_a_run() {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let args = json!({"repos": (0..6)
            .map(|index| json!({"path": format!("/home/roomhacker/agents-projects/repo-{index:02}"), "main": "origin/main"}))
            .collect::<Vec<_>>()});
        assert!(args.to_string().len() > 240);
        let job = application
            .start_run(
                "long-args".into(),
                "export default async function main(args: { repos: unknown[] }) {\n  const t = await now();\n  return { count: args.repos.length, t };\n}".into(),
                args,
            )
            .unwrap();
        let done = terminal(&application, &job.id).await;
        assert_eq!(done.state, JobState::Completed, "{done:?}");
        assert_eq!(done.result.unwrap()["count"], json!(6));
    }

    #[tokio::test]
    async fn same_args_run_twice_execute_effects_once() {
        let directory = tempfile::tempdir().unwrap();
        let deliveries = Arc::new(AtomicUsize::new(0));
        let application = hosted(
            directory.path(),
            Arc::new(CountingDeliver(deliveries.clone(), None)),
        );
        let source = "async function main() {\n  await deliver({ session_ref: \"session:x\", message: \"hello\" });\n  await sleep(60000);\n  return \"done\";\n}";
        let first = application
            .start_run("once".into(), source.into(), json!({"key": "same"}))
            .unwrap();
        for _ in 0..1000 {
            if deliveries.load(Ordering::SeqCst) == 1
                && application.jobs.get(&first.id).unwrap().unwrap().state == JobState::Waiting
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(deliveries.load(Ordering::SeqCst), 1);
        let second = application
            .start_run("once".into(), source.into(), json!({"key": "same"}))
            .unwrap();
        assert_eq!(second.id, first.id);
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!(
            deliveries.load(Ordering::SeqCst),
            1,
            "a retry replayed the delivery"
        );
    }

    #[tokio::test]
    async fn tick_does_not_run_a_second_advance_while_one_is_in_flight() {
        let directory = tempfile::tempdir().unwrap();
        let deliveries = Arc::new(AtomicUsize::new(0));
        let application = hosted(
            directory.path(),
            Arc::new(CountingDeliver(
                deliveries.clone(),
                Some(std::time::Duration::from_millis(1500)),
            )),
        );
        let job = application
            .jobs
            .start("workflow", "tick-twice", None)
            .unwrap();
        application
            .advance(
                job.id.clone(),
                "async function main() {\n  await sleep(0);\n  await deliver({ session_ref: \"session:x\", message: \"hello\" });\n  return \"done\";\n}".into(),
                Journal::new(),
            )
            .await;
        assert_eq!(
            application.jobs.get(&job.id).unwrap().unwrap().state,
            JobState::Waiting
        );
        application.tick();
        // The first advance is still blocked inside the slow delivery.
        application.tick();
        let done = terminal(&application, &job.id).await;
        assert_eq!(done.state, JobState::Completed, "{done:?}");
        assert_eq!(
            deliveries.load(Ordering::SeqCst),
            1,
            "a second advance delivered again"
        );
    }

    #[tokio::test]
    async fn save_reports_compiler_diagnostics_and_accepts_eager_args() {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let save = |name: &str, source: &str| {
            let name = name.to_owned();
            let source = source.to_owned();
            let application = application.clone_for_task();
            async move {
                application
                    .call(
                        &principal(),
                        catalog::Request::Workflow(catalog::Workflow::Save {
                            instance_ref: None,
                            name,
                            source,
                            triggers: None,
                            expected_revision: None,
                        }),
                    )
                    .await
                    .unwrap()
            }
        };
        // clone_for_task keeps the same stores, so the repository sees both saves.
        let broken = save(
            "broken",
            "export default async function main() {\n  return missingVariable;\n}",
        )
        .await;
        assert_eq!(broken.is_error, Some(true));
        let error = broken.structured_content.unwrap();
        assert_eq!(error["code"], json!("workflow_compile_failed"));
        let message = error["message"].as_str().unwrap();
        assert!(
            message.contains("missingVariable") && message.contains("workflow.ts.typecheck.ts"),
            "{error}"
        );
        assert!(
            !message.contains('\u{1b}'),
            "diagnostics must be plain text: {error}"
        );
        let eager = save(
            "eager-args",
            "export default async function main(args: { repos: unknown[] }) {\n  return { count: args.repos.length };\n}",
        )
        .await;
        assert_ne!(eager.is_error, Some(true), "{eager:?}");
        assert!(application.workflows.get("eager-args").unwrap().is_some());
    }

    #[test]
    fn builtin_api_documents_parallel_ask_factories() {
        let reference = builtin_workflows()
            .into_iter()
            .find(|workflow| workflow.name == "example.api")
            .unwrap()
            .source;
        assert!(reference.contains("Promise.all(tasks.map(task => task()))"));
    }

    #[test]
    fn parallel_ask_factories_replay_in_stable_order() {
        let compiled = compile_workflow(
            r#"export default async function main() {
  const tasks = [() => ask("first"), () => ask("second")];
  return await Promise.all(tasks.map(task => task()));
}"#,
        )
        .unwrap();
        let StepResult::Suspended(pending) = run_step(&compiled, &Journal::new(), &Value::Null)
        else {
            panic!("both asks should be pending");
        };
        assert_eq!(
            pending
                .iter()
                .map(|call| call.key.as_str())
                .collect::<Vec<_>>(),
            ["0:agent.ask", "1:agent.ask"]
        );
        let mut journal = Journal::new();
        add(&mut journal, "1:agent.ask", json!("second done"));
        let StepResult::Suspended(pending) = run_step(&compiled, &journal, &Value::Null) else {
            panic!("the first ask should still be pending");
        };
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].key, "0:agent.ask");
        add(&mut journal, "0:agent.ask", json!("first done"));
        assert_eq!(
            run_step(&compiled, &journal, &Value::Null),
            StepResult::Completed(json!(["first done", "second done"]))
        );
    }

    #[tokio::test]
    async fn builtin_definitions_are_prefixed_marked_and_reserved() {
        let directory = tempfile::tempdir().unwrap();
        let application =
            Arc::new(WorkflowApplication::open(&directory.path().join("owner.db")).unwrap());
        let list = application
            .call(
                &principal(),
                catalog::Request::Workflow(catalog::Workflow::List { instance_ref: None }),
            )
            .await
            .unwrap();
        let workflows = list.structured_content.unwrap()["workflows"]
            .as_array()
            .unwrap()
            .clone();
        let api = workflows
            .iter()
            .find(|workflow| workflow["name"] == "example.api")
            .expect("builtin API reference is listed");
        assert_eq!(api["builtin"], json!(true));
        assert!(api.get("source").is_none(), "list stays small");
        let got = application
            .call(
                &principal(),
                catalog::Request::Workflow(catalog::Workflow::Get {
                    instance_ref: None,
                    name: "example.api".into(),
                }),
            )
            .await
            .unwrap();
        assert_ne!(got.is_error, Some(true));
        let got = got.structured_content.unwrap();
        let reference = got["workflow"]["source"].as_str().unwrap();
        assert!(
            reference.contains(FACADE_DTS),
            "reference drifted from the facade"
        );
        assert!(
            validate_source(reference).is_ok(),
            "reference must compile against the facade"
        );
        let run = application
            .call(
                &principal(),
                catalog::Request::Workflow(catalog::Workflow::Run {
                    instance_ref: None,
                    name: "example.api".into(),
                    args: Value::Null,
                    limits: None,
                    request_key: None,
                }),
            )
            .await
            .unwrap();
        let run_id = run.structured_content.unwrap()["run_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let done = terminal(&application, &run_id).await;
        assert_eq!(done.state, JobState::Completed, "{done:?}");

        let user_copy = "export default async function main() {\n  return \"user copy\";\n}";
        for (name, expected) in [
            ("example.mine", "workflow_name_reserved"),
            ("lead-branch-debt", "saved"),
        ] {
            let result = application
                .call(
                    &principal(),
                    catalog::Request::Workflow(catalog::Workflow::Save {
                        instance_ref: None,
                        name: name.into(),
                        source: user_copy.into(),
                        triggers: None,
                        expected_revision: None,
                    }),
                )
                .await
                .unwrap();
            if expected == "saved" {
                assert_ne!(result.is_error, Some(true), "{result:?}");
            } else {
                assert_eq!(result.structured_content.unwrap()["code"], json!(expected));
            }
        }
        // A user's definition keeps its plain name and is still read from state.
        let got = application
            .call(
                &principal(),
                catalog::Request::Workflow(catalog::Workflow::Get {
                    instance_ref: None,
                    name: "lead-branch-debt".into(),
                }),
            )
            .await
            .unwrap();
        let workflow = got.structured_content.unwrap()["workflow"].clone();
        assert_eq!(workflow["source"], json!(user_copy));
        assert_eq!(workflow["builtin"], json!(false));
    }

    /// main holds A, B; `merged` stayed behind; `squashed` carries one commit whose patch was
    /// cherry-picked onto main; `ahead` holds two fresh commits in a worktree; `remote-work`
    /// exists only as a remote-tracking branch.
    fn fixture_repository(repo: &Path) {
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .args([
                    "-c",
                    "user.name=fixture",
                    "-c",
                    "user.email=fixture@example.com",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .current_dir(repo)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        let commit = |message: &str| {
            std::fs::write(repo.join(format!("{message}.txt")), message).unwrap();
            git(&["add", "-A"]);
            git(&["commit", "-q", "-m", message]);
        };
        std::fs::create_dir_all(repo).unwrap();
        git(&["init", "-q", "-b", "main"]);
        commit("a");
        commit("b");
        git(&["branch", "merged"]);
        git(&["switch", "-q", "-c", "squashed"]);
        commit("c");
        // main moves on first, so the cherry-pick becomes a separate commit with the same patch.
        git(&["switch", "-q", "main"]);
        commit("base-after");
        git(&["cherry-pick", "squashed"]);
        git(&["branch", "ahead"]);
        git(&["worktree", "add", "-q", "../ahead", "ahead"]);
        for name in ["d", "e"] {
            std::fs::write(repo.join(format!("../ahead/{name}.txt")), name).unwrap();
            git(&["-C", "../ahead", "add", "-A"]);
            git(&["-C", "../ahead", "commit", "-q", "-m", name]);
        }
        git(&["switch", "-q", "-c", "remote-work"]);
        commit("f");
        git(&["switch", "-q", "main"]);
        git(&[
            "update-ref",
            "refs/remotes/origin/remote-work",
            "remote-work",
        ]);
        git(&["branch", "-q", "-D", "remote-work"]);
    }

    #[tokio::test]
    async fn git_diff_validates_refs_paths_and_reports_truncation() {
        let directory = tempfile::tempdir().unwrap();
        let repo = directory.path().join("repo");
        fixture_repository(&repo);
        let application = hosted(
            directory.path(),
            Arc::new(CountingDeliver(Arc::new(AtomicUsize::new(0)), None)),
        );
        let read = |args: Value| {
            let application = application.clone();
            async move {
                application
                    .execute_immediate(
                        "test-run",
                        &PendingCall {
                            key: "0:git".into(),
                            kind: "git".into(),
                            args,
                        },
                    )
                    .await
            }
        };
        let repo_path = repo.to_string_lossy().to_string();
        assert!(
            read(json!({"op":"diff","path":repo_path,"base":"nope","head":"main"}))
                .await
                .unwrap_err()
                .contains("git diff ref validation")
        );
        assert!(read(json!({"op":"diff","path":repo_path,"base":"main","head":"ahead","files":["../secret"]}))
            .await
            .unwrap_err()
            .contains("repository-relative"));
        assert!(read(json!({"op":"diff","path":repo_path,"base":"main","head":"ahead","files":["file.txt",1]}))
            .await
            .unwrap_err()
            .contains("array of strings"));
        let report = read(json!({
            "op":"diff",
            "path":repo_path,
            "base":"main",
            "head":"ahead",
            "max_bytes":1
        }))
        .await
        .unwrap();
        assert_eq!(report["truncated"], json!(true));
        assert!(!report["omitted"].as_array().unwrap().is_empty());
        assert_eq!(report["files"].as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn git_diff_preserves_non_ascii_and_literal_pathspecs() {
        let directory = tempfile::tempdir().unwrap();
        let repo = directory.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .args([
                    "-c",
                    "user.name=fixture",
                    "-c",
                    "user.email=fixture@example.com",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .current_dir(&repo)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(output.status.success(), "git {args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("café.txt"), "base\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "base"]);
        git(&["switch", "-q", "-c", "feature"]);
        std::fs::write(repo.join("café.txt"), "changed\n").unwrap();
        std::fs::write(repo.join("a[1].txt"), "literal\n").unwrap();
        std::fs::write(repo.join("a1.txt"), "decoy\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "change"]);
        let report = git_diff(
            &repo.to_string_lossy(),
            "main",
            "feature",
            None,
            120_000,
            false,
        )
        .await
        .unwrap();
        assert!(
            report["files"]
                .as_array()
                .unwrap()
                .iter()
                .any(|file| file["path"] == "café.txt")
        );

        let report = git_diff(
            &repo.to_string_lossy(),
            "main",
            "feature",
            Some(vec!["a[1].txt".into()]),
            120_000,
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            report["files"],
            json!([
                {"path": "a[1].txt", "status": "A", "additions": 1, "deletions": 0}
            ])
        );
        let diff = report["diff"].as_str().unwrap();
        assert!(diff.contains("diff --git a/a[1].txt b/a[1].txt"));
        assert!(!diff.contains("a1.txt"));
    }

    #[tokio::test]
    async fn git_diff_omits_a_partially_visible_file() {
        let directory = tempfile::tempdir().unwrap();
        let repo = directory.path().join("repo");
        fixture_repository(&repo);
        let path = repo.to_str().unwrap();
        let selected = Some(vec!["d.txt".into()]);
        let full = git_diff(path, "main", "ahead", selected.clone(), 120_000, true)
            .await
            .unwrap();
        let in_hunk = full["diff"].as_str().unwrap().find("+d").unwrap() + 1;
        for limit in [1, in_hunk] {
            let report = git_diff(path, "main", "ahead", selected.clone(), limit, true)
                .await
                .unwrap();
            assert_eq!(report["truncated"], true);
            assert_eq!(report["omitted"], json!(["d.txt"]), "limit {limit}");
        }
    }

    #[tokio::test]
    async fn split_review_uses_the_initial_git_snapshot() {
        let directory = tempfile::tempdir().unwrap();
        let repo = directory.path().join("repo");
        fixture_repository(&repo);
        let path = repo.to_str().unwrap();
        let source = "async function main(path) { return await review({ path, base: 'main', head: 'ahead', focus: 'bugs', acceptance: 'safe' }); }";
        let initial = git_diff(path, "main", "ahead", None, 1, false)
            .await
            .unwrap();
        git(
            &repo,
            GIT_OUTPUT_LIMIT,
            &["update-ref", "refs/heads/ahead", "main"],
        )
        .await
        .unwrap();
        let mut journal = Journal::new();
        add(&mut journal, "0:git", initial);
        for file in ["d.txt", "e.txt"] {
            let StepResult::Suspended(pending) = run_step(source, &journal, &json!(path)) else {
                panic!("expected a per-file diff for {file}");
            };
            let call = &pending[0];
            assert_eq!(call.args["files"], json!([file]));
            let report = git_diff(
                path,
                call.args["base"].as_str().unwrap(),
                call.args["head"].as_str().unwrap(),
                Some(vec![file.into()]),
                120_000,
                false,
            )
            .await
            .unwrap();
            assert_eq!(report["files"][0]["path"], file);
            assert!(
                report["diff"]
                    .as_str()
                    .unwrap()
                    .contains(&format!("b/{file}"))
            );
            add(&mut journal, &call.key, report);
        }
        let StepResult::Suspended(pending) = run_step(source, &journal, &json!(path)) else {
            panic!("expected asks for both reviewed files");
        };
        assert_eq!(pending.len(), 2);
        for (call, file) in pending.iter().zip(["d.txt", "e.txt"]) {
            assert_eq!(call.kind, "agent.ask");
            assert!(
                call.args["prompt"]
                    .as_str()
                    .unwrap()
                    .contains(&format!("b/{file}"))
            );
        }
    }

    #[tokio::test]
    async fn bounded_diff_includes_call_sites_for_exported_bindings() {
        let directory = tempfile::tempdir().unwrap();
        let repo = directory.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .args([
                    "-c",
                    "user.name=fixture",
                    "-c",
                    "user.email=fixture@example.com",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .current_dir(&repo)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(output.status.success(), "git {args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("module.ts"), "const placeholder = 1;\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "base"]);
        git(&["switch", "-q", "-c", "feature"]);
        std::fs::write(
            repo.join("module.ts"),
            "export const exportedValue = () => 1;\nconst caller = exportedValue();\n",
        )
        .unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "export"]);
        let report = git_diff(
            &repo.to_string_lossy(),
            "main",
            "HEAD",
            None,
            120_000,
            false,
        )
        .await
        .unwrap();
        assert!(
            report["diff"]
                .as_str()
                .unwrap()
                .contains("--- bounded call sites for exportedValue ---")
        );
        let path = repo.to_str().unwrap();
        let patch = git_diff(path, "main", "HEAD", None, 120_000, true)
            .await
            .unwrap();
        let patch_len = patch["diff"].as_str().unwrap().len();
        let source = "async function main() { return await review({ path: 'repo', base: 'main', head: 'HEAD', focus: 'bugs', acceptance: 'safe' }); }";
        for (limit, expected_truncated) in [(patch_len + 5, false), (patch_len - 1, true)] {
            let bounded = git_diff(path, "main", "HEAD", None, limit, false)
                .await
                .unwrap();
            assert_eq!(bounded["truncated"], expected_truncated);
            assert!(bounded["diff"].as_str().unwrap().len() <= limit);
            let mut journal = Journal::new();
            add(&mut journal, "0:git", bounded.clone());
            add(&mut journal, "1:git", bounded);
            let result = run_step(source, &journal, &Value::Null);
            if expected_truncated {
                assert!(
                    matches!(result, StepResult::Failed(e) if e.contains("review input is truncated"))
                );
            } else {
                assert!(
                    matches!(result, StepResult::Suspended(calls) if calls[0].kind == "agent.ask")
                );
            }
        }
    }

    #[tokio::test]
    async fn builtin_lead_branch_debt_reports_unmerged_branches() {
        let directory = tempfile::tempdir().unwrap();
        let repo = directory.path().join("repo");
        fixture_repository(&repo);
        let application = hosted(
            directory.path(),
            Arc::new(CountingDeliver(Arc::new(AtomicUsize::new(0)), None)),
        );
        let result = application
            .call(
                &principal(),
                catalog::Request::Workflow(catalog::Workflow::Run {
                    instance_ref: None,
                    name: "example.lead-branch-debt".into(),
                    args: json!({"repos": [{"path": repo.to_string_lossy(), "main": "main"}]}),
                    limits: None,
                    request_key: None,
                }),
            )
            .await
            .unwrap();
        assert_ne!(result.is_error, Some(true), "{result:?}");
        let run_id = result.structured_content.unwrap()["run_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let done = terminal(&application, &run_id).await;
        assert_eq!(done.state, JobState::Completed, "{done:?}");
        let report = done.result.unwrap();
        let report_repository = &report["repositories"][0];
        let branches: BTreeMap<String, Value> = report_repository["branches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|branch| {
                (
                    branch["branch"].as_str().unwrap().to_owned(),
                    branch.clone(),
                )
            })
            .collect();
        assert_eq!(branches.len(), 3, "{branches:?}");
        assert!(!branches.contains_key("merged"));
        assert_eq!(
            report_repository["repo"].as_str().unwrap(),
            repo.canonicalize().unwrap().to_string_lossy()
        );
        for (name, outside, unique, equivalent, remote, worktree) in [
            ("ahead", 2, 2, 0, false, true),
            ("squashed", 1, 0, 1, false, false),
            ("origin/remote-work", 1, 1, 0, true, false),
        ] {
            let branch = &branches[name];
            assert_eq!(
                (
                    branch["outside_main"].as_u64(),
                    branch["unique"].as_u64(),
                    branch["equivalent"].as_u64(),
                    branch["remote"].as_bool(),
                    branch["age_days"].as_u64(),
                ),
                (
                    Some(outside),
                    Some(unique),
                    Some(equivalent),
                    Some(remote),
                    Some(0)
                ),
                "{name}: {branch}"
            );
            assert_eq!(
                branch["worktree_path"].is_string(),
                worktree,
                "{name}: {branch}"
            );
        }
        assert_eq!(report["summary"][0], report_repository["summary"]);
        assert!(
            report_repository["summary"]
                .as_str()
                .unwrap()
                .contains("unmerged=3 older_than_1d=0 squash_only=1")
        );
    }

    #[tokio::test]
    async fn builtin_lead_sessions_stalled_is_listed_and_documented() {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let get = |name: &str| {
            let name = name.to_owned();
            let application = application.clone_for_task();
            async move {
                application
                    .call(
                        &principal(),
                        catalog::Request::Workflow(catalog::Workflow::Get {
                            instance_ref: None,
                            name,
                        }),
                    )
                    .await
                    .unwrap()
            }
        };
        let example = get("example.lead-sessions-stalled").await;
        assert_ne!(example.is_error, Some(true), "{example:?}");
        assert!(example.structured_content.unwrap()["workflow"]["builtin"] == json!(true));
        let reference = get("example.api").await.structured_content.unwrap()["workflow"]["source"]
            .as_str()
            .unwrap()
            .to_owned();
        for declaration in [
            "declare function git(",
            "declare function herder(",
            "example.lead-branch-debt",
            "example.lead-sessions-stalled",
        ] {
            assert!(
                reference.contains(declaration),
                "reference lacks {declaration}"
            );
        }
        assert!(
            reference.contains("stop for each open child"),
            "{reference}"
        );
    }

    #[test]
    fn civil_day_counts_calendar_days() {
        assert_eq!(civil_day(1970, 1, 1), 0);
        assert_eq!(civil_day(2026, 12, 6) - civil_day(2026, 12, 3), 3);
        assert_eq!(civil_day(2027, 1, 1) - civil_day(2026, 12, 31), 1);
        assert_eq!(civil_day(2024, 3, 1) - civil_day(2024, 2, 28), 2);
        assert_eq!(civil_day_of("2026-12-05"), Some(civil_day(2026, 12, 5)));
        assert_eq!(civil_day_of("2026-12-05T10:00"), None);
        // Today in local time differs from the UTC day by at most one.
        let today = today_local().unwrap();
        let day_from_epoch = (unix_ms() / 1000 / 86400) as i64;
        assert!(
            (civil_day(today.0, today.1, today.2) - day_from_epoch).abs() <= 1,
            "{today:?} vs {day_from_epoch}"
        );
    }

    #[test]
    fn reference_names_reject_options_and_ranges() {
        for valid in [
            "main",
            "feature/x",
            "release-1.2",
            "a3f0efc1",
            "origin/main",
        ] {
            assert!(valid_reference(valid), "{valid}");
        }
        for invalid in [
            "",
            "-x",
            "--upload-pack=x",
            "a..b",
            "origin/",
            ".hidden",
            "x.lock",
            "a b",
            "x;rm",
            "refs/heads//x",
        ] {
            assert!(!valid_reference(invalid), "{invalid}");
        }
    }

    #[tokio::test]
    async fn git_read_refuses_unknown_operations_paths_and_names() {
        let directory = tempfile::tempdir().unwrap();
        let repo = directory.path().join("repo");
        fixture_repository(&repo);
        let plain = directory.path().to_string_lossy().into_owned();
        let application = hosted(
            directory.path(),
            Arc::new(CountingDeliver(Arc::new(AtomicUsize::new(0)), None)),
        );
        let read = |args: Value| {
            let application = application.clone();
            async move {
                application
                    .execute_immediate(
                        "test-run",
                        &PendingCall {
                            key: "0:git".into(),
                            kind: "git".into(),
                            args,
                        },
                    )
                    .await
            }
        };
        for (args, expected) in [
            (json!({"op": "push", "path": plain}), "not supported"),
            (
                json!({"op": "branches", "path": "/nonexistent", "main": "main"}),
                "existing directory",
            ),
            (
                json!({"op": "branches", "path": plain, "main": "--upload-pack=x"}),
                "not a valid branch name",
            ),
            (
                json!({"op": "branches", "path": plain, "main": "main"}),
                "not a git repository",
            ),
            (
                json!({
                    "op": "branches",
                    "path": repo.to_string_lossy(),
                    "main": "nope",
                }),
                "branch nope is not found",
            ),
        ] {
            let error = read(args).await.unwrap_err();
            assert!(error.contains(expected), "{error}");
        }
        // The main branch may be pinned to a commit, which is what a reference comparison needs.
        let commit = std::process::Command::new("git")
            .args(["rev-parse", "main"])
            .current_dir(&repo)
            .output()
            .unwrap();
        let commit = String::from_utf8_lossy(&commit.stdout).trim().to_owned();
        let report =
            read(json!({"op": "branches", "path": repo.to_string_lossy(), "main": commit}))
                .await
                .unwrap();
        assert_eq!(report["main_commit"], json!(commit));
        assert_eq!(report["branches"].as_array().unwrap().len(), 3);
    }

    /// Answers shaped like the live `sessions list` and `session status` of herder.
    struct FakeReads;

    impl ApplicationPort for FakeReads {
        fn call<'a>(
            &'a self,
            _: &'a ConnectionIdentity,
            request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                let now = unix_ms() as i64;
                let hour = 3_600_000;
                match request {
                    catalog::Request::Sessions(catalog::Sessions::List { .. }) => {
                        let row = |session_ref: &str, title: &str| json!({"session_ref": session_ref, "title": title, "model": "m", "lastActivity": null});
                        Some(CallToolResult::structured(json!({
                            "complete": true,
                            "sessions": [
                                row("session:stuck", "Stuck"),
                                row("session:fresh", "Fresh"),
                                row("session:failed", "Failed"),
                                row("session:answered", "Answered"),
                                row("session:silent", "Silent"),
                                row("session:idle", "Never started"),
                                row("session:closed", "Closed")
                            ]
                        })))
                    }
                    catalog::Request::Session(catalog::Session::Status { session_ref }) => {
                        let status = |status: &str,
                                      ago: i64,
                                      assistant: Option<&str>,
                                      failure: Value| {
                            Some(CallToolResult::structured(json!({
                                "status": status,
                                "event": status,
                                "lastActivityAt": now - ago,
                                "finishedAt": if status == "running" { Value::Null } else { json!(now) },
                                "assistant": assistant,
                                "failure": failure,
                                "model": "m",
                                "counts": {"errors": 0, "messages": 3, "toolCalls": 5}
                            })))
                        };
                        match session_ref.as_str() {
                            "session:stuck" => {
                                status("running", 2 * hour, Some("working"), Value::Null)
                            }
                            "session:fresh" => {
                                status("running", 60_000, Some("working"), Value::Null)
                            }
                            "session:failed" => status(
                                "completed",
                                hour,
                                Some("partial"),
                                json!({"code": "provider_error"}),
                            ),
                            "session:answered" => {
                                status("completed", hour, Some("done"), Value::Null)
                            }
                            "session:silent" => status("completed", hour, None, Value::Null),
                            // Created but never given a turn: not a session that ended.
                            "session:idle" => status("notLoaded", 0, None, Value::Null),
                            "session:closed" => Some(CallToolResult::structured_error(
                                json!({"code": "unauthorized", "host": "node"}),
                            )),
                            other => panic!("unexpected status read {other}"),
                        }
                    }
                    catalog::Request::Search(catalog::Search::Search { .. }) => {
                        Some(CallToolResult::structured(json!({"hits":[]})))
                    }
                    other => panic!("unexpected read {other:?}"),
                }
            })
        }
    }

    #[tokio::test]
    async fn builtin_lead_sessions_stalled_classifies_like_session_status_says() {
        let directory = tempfile::tempdir().unwrap();
        let application = hosted(
            directory.path(),
            Arc::new(CountingDeliver(Arc::new(AtomicUsize::new(0)), None)),
        );
        assert!(application.attach_reads(Arc::new(FakeReads)));
        let result = application
            .call(
                &principal(),
                catalog::Request::Workflow(catalog::Workflow::Run {
                    instance_ref: None,
                    name: "example.lead-sessions-stalled".into(),
                    args: json!({"stalled_minutes": 30}),
                    limits: None,
                    request_key: None,
                }),
            )
            .await
            .unwrap();
        let run_id = result.structured_content.unwrap()["run_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let done = terminal(&application, &run_id).await;
        assert_eq!(done.state, JobState::Completed, "{done:?}");
        let report = done.result.unwrap();
        let stalled: Vec<(String, String)> = report["stalled"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| {
                (
                    item["session_ref"].as_str().unwrap().to_owned(),
                    item["reason"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        assert_eq!(
            stalled,
            vec![
                ("session:stuck".into(), "running_without_activity".into()),
                ("session:failed".into(), "ended_without_answer".into()),
                ("session:silent".into(), "ended_without_answer".into()),
            ],
            "{report}"
        );
        // The script reads the clock a moment before the fake answers, so idle time is 119 or 120.
        let idle = report["stalled"][0]["idle_minutes"].as_u64().unwrap();
        assert!((119..=120).contains(&idle), "{report}");
        assert_eq!(report["checked"], json!(7));
        assert_eq!(
            report["unreadable"][0]["session_ref"],
            json!("session:closed")
        );
        assert!(
            report["unreadable"][0]["error"]
                .as_str()
                .unwrap()
                .contains("was refused: unauthorized")
        );
        assert_eq!(report["summary"].as_array().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn herder_reads_only_what_the_catalog_marks_as_read() {
        let directory = tempfile::tempdir().unwrap();
        let application = hosted(
            directory.path(),
            Arc::new(CountingDeliver(Arc::new(AtomicUsize::new(0)), None)),
        );
        let read = |args: Value| {
            let application = application.clone();
            async move {
                application
                    .execute_immediate(
                        "test-run",
                        &PendingCall {
                            key: "0:herder".into(),
                            kind: "herder".into(),
                            args,
                        },
                    )
                    .await
            }
        };
        let list = json!({"tool": "session_list", "args": {}});
        assert!(
            read(list.clone())
                .await
                .unwrap_err()
                .contains("unavailable")
        );
        assert!(application.attach_reads(Arc::new(FakeReads)));
        assert!(
            !application.attach_reads(Arc::new(FakeReads)),
            "reads are attached once"
        );
        for (args, expected) in [
            (
                json!({"tool": "workflow_run", "args": { "name": "x", "args": {}}}),
                "only reads",
            ),
            (
                json!({"tool": "deliver_message", "args": { "session_ref": "s", "message": "m", "mode": "current", "request_key": "k"}}),
                "only reads",
            ),
            (
                json!({"tool": "nope", "args": {"action": "list"}}),
                "not a known read",
            ),
            (
                json!({"tool": "session_list", "args": {"bogus": 1}}),
                "is not valid: unknown field `bogus`",
            ),
            (
                json!({"tool": "session_status", "args": { "session_ref": "session:closed"}}),
                "was refused: unauthorized",
            ),
        ] {
            let error = read(args).await.unwrap_err();
            assert!(error.contains(expected), "{error}");
        }
        assert_eq!(
            read(list).await.unwrap()["sessions"]
                .as_array()
                .unwrap()
                .len(),
            7
        );
        let legacy = read(json!({
            "tool": "search",
            "args": {"action":"search", "query":"q"}
        }))
        .await
        .unwrap();
        assert_eq!(legacy["deprecated"]["use"], "search_sessions");

        // A script cannot reach a mutation through herder() either.
        let job = application
            .start_run(
                "mutation".into(),
                "export default async function main() {\n  const t = await now();\n  return await herder(\"workflow_run\", { name: \"x\", args: {} });\n}".into(),
                Value::Null,
            )
            .unwrap();
        let done = terminal(&application, &job.id).await;
        assert_eq!(done.state, JobState::Failed, "{done:?}");
        assert!(done.error.unwrap().contains("only reads"));
    }

    #[test]
    fn effort_defaults_precedence_and_aliases_are_pure() {
        assert_eq!(
            effective_effort(Some("gpt-6.1-terra"), None, None).unwrap(),
            Some("high".into())
        );
        assert_eq!(
            effective_effort(Some("gpt-6.2-sol"), None, None).unwrap(),
            Some("medium".into())
        );
        assert_eq!(
            effective_effort(Some("astra-mini"), None, None).unwrap(),
            Some("low".into())
        );
        assert_eq!(
            effective_effort(Some("sol"), Some("light"), Some("high")).unwrap(),
            Some("low".into())
        );
        assert_eq!(
            effective_effort(Some("sol"), Some("low"), Some("bogus")).unwrap(),
            Some("low".into())
        );
        assert_eq!(
            effective_effort(Some("sol"), None, Some("high")).unwrap(),
            Some("high".into())
        );
        assert_eq!(effective_effort(Some("other"), None, None).unwrap(), None);
        assert!(
            effective_effort(Some("sol"), Some("invalid"), None)
                .unwrap_err()
                .contains("invalid workflow reasoning effort")
        );
        assert!(is_codex_dispatch(None, false));
        assert!(!is_codex_dispatch(None, true));
        assert!(!is_codex_dispatch(Some("opencode"), false));
        assert_eq!(
            model_for_create(false, true, Some("remote-model")),
            Some("remote-model".into())
        );
        assert_eq!(model_for_create(false, false, Some("local-model")), None);
    }

    #[tokio::test]
    async fn string_workflow_arguments_keep_the_original_request_key_digest() {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let raw = r#"{"first":"decoded"}"#;
        let job = application
            .start_run(
                "workflow-name".into(),
                "export default async function main() { return 1; }".into(),
                Value::String(raw.into()),
            )
            .unwrap();
        assert_eq!(
            job.request_key,
            format!(
                "workflow-name:default:{}",
                digest(Value::String(raw.into()).to_string().as_bytes())
            )
        );
        let retry = application
            .start_run(
                "workflow-name".into(),
                "export default async function main() { return 1; }".into(),
                Value::String(raw.into()),
            )
            .unwrap();
        assert_eq!(retry.id, job.id);
    }

    #[test]
    fn string_workflow_arguments_reuse_a_legacy_normalized_run() {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let raw = r#"{"first":"decoded"}"#;
        let legacy_key = format!(
            "workflow-name:{}",
            digest(json!({"first":"decoded"}).to_string().as_bytes())
        );
        let legacy = application
            .jobs
            .start("workflow", legacy_key, None)
            .unwrap();
        let retry = application
            .start_run(
                "workflow-name".into(),
                "export default async function main() { return 1; }".into(),
                Value::String(raw.into()),
            )
            .unwrap();
        assert_eq!(retry.id, legacy.id);
    }

    #[tokio::test]
    async fn string_workflow_arguments_prefer_exact_run_over_normalized_run() {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let raw = r#"{"first":"decoded"}"#;
        let string_run = application
            .start_run(
                "workflow-name".into(),
                "export default async function main() { return 1; }".into(),
                Value::String(raw.into()),
            )
            .unwrap();
        let object_run = application
            .start_run(
                "workflow-name".into(),
                "export default async function main() { return 1; }".into(),
                json!({"first":"decoded"}),
            )
            .unwrap();
        assert_ne!(string_run.id, object_run.id);
        let retry = application
            .start_run(
                "workflow-name".into(),
                "export default async function main() { return 1; }".into(),
                Value::String(raw.into()),
            )
            .unwrap();
        assert_eq!(retry.id, string_run.id);
    }

    #[test]
    fn structured_answers_are_extracted_and_validated() {
        let schema = json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["ok"],
            "properties": {"ok": {"type": "boolean"}}
        });
        for answer in [
            r#"{"ok":true}"#,
            "```json\n{\"ok\":true}\n```",
            "The result is {\"ok\":true}.",
        ] {
            assert_eq!(
                parse_structured(answer, &schema).unwrap(),
                json!({"ok": true})
            );
        }
        assert!(parse_structured("VERDICT : OK", &schema).is_err());
        let errors = parse_structured(r#"{"ok":"yes"}"#, &schema).unwrap_err();
        assert!(!errors.is_empty());
    }

    #[test]
    fn completion_reader_does_not_repeat_the_same_assistant_message() {
        assert_eq!(
            take_unseen_completion(None, "answer-1", Some(r#"{"wrong":true}"#.into()),),
            Some(WorkflowCompletion {
                message_id: "answer-1".into(),
                text: r#"{"wrong":true}"#.into(),
            })
        );
        assert_eq!(
            take_unseen_completion(
                Some("answer-1"),
                "answer-1",
                Some(r#"{"wrong":true}"#.into()),
            ),
            None
        );
        assert_eq!(
            take_unseen_completion(Some("answer-1"), "answer-2", Some(r#"{"ok":true}"#.into()),),
            Some(WorkflowCompletion {
                message_id: "answer-2".into(),
                text: r#"{"ok":true}"#.into(),
            })
        );
        assert_eq!(
            take_unseen_completion(Some("answer-2"), "answer-2", Some(r#"{"ok":true}"#.into()),),
            None,
            "the message cursor must survive an owner restart"
        );
    }

    #[tokio::test]
    async fn completion_cursor_is_forwarded_after_schema_correction() {
        let directory = tempfile::tempdir().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let cursors = Arc::new(Mutex::new(Vec::new()));
        let child = Arc::new(RecordingChild(Arc::clone(&requests)));
        let application = Arc::new(
            WorkflowApplication::open(&directory.path().join("owner.db"))
                .unwrap()
                .with_host(WorkflowHost {
                    identity: principal(),
                    create: child.clone(),
                    create_resolver: None,
                    deliver: child,
                    mcp: None,
                    callback: None,
                    reader: Arc::new(CursorAwareCompletion(Arc::clone(&cursors))),
                    instance_ref: "test-instance".into(),
                    cwd: directory.path().to_string_lossy().into_owned(),
                    reads: OnceLock::new(),
                }),
        );
        let job = application
            .start_run(
                "completion-cursor".into(),
                r#"export default async function main() {
                    return await ask("return json", { schema: {
                        type: "object", additionalProperties: false, required: ["ok"],
                        properties: { ok: { type: "boolean" } }
                    }, route: [{ model: "gpt-6.1-terra", harness: "codex" }] });
                }"#
                .into(),
                Value::Null,
            )
            .unwrap();
        let done = terminal_with_ticks(&application, &job.id).await;
        assert_eq!(done.state, JobState::Completed, "{done:?}");
        assert_eq!(done.result, Some(json!({"ok": true})));
        assert_eq!(
            *cursors.lock().unwrap(),
            vec![None, Some("answer-1".into())]
        );
        assert_eq!(
            done.metadata.unwrap()["dispatch"]["0:agent.ask"]["last_message_id"],
            json!("answer-2")
        );
    }

    #[test]
    fn review_schema_is_available_to_workflows() {
        assert_eq!(
            run_step(
                "async function main() { return REVIEW_SCHEMA; }",
                &Journal::new(),
                &Value::Null,
            ),
            StepResult::Completed(json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["verdict", "findings"],
                "properties": {
                    "verdict": {"enum": ["approve", "request_changes"]},
                    "findings": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["file", "line", "severity", "message", "fix"],
                            "properties": {
                                "file": {"type": "string"},
                                "line": {"type": "integer"},
                                "severity": {"enum": ["blocker", "major", "minor"]},
                                "message": {"type": "string"},
                                "fix": {"type": "string"}
                            }
                        }
                    }
                }
            }))
        );
    }

    #[test]
    fn custom_review_schema_preserves_mandatory_fields() {
        let source = r#"async function main() {
            return await review({
                path: 'repo', base: 'main', head: 'head', focus: 'bugs', acceptance: 'safe',
                schema: {
                    required: ['verdict'],
                    properties: { verdict: { $ref: '#/$defs/approve' } },
                    $defs: { approve: { const: 'approve' } }
                }
            });
        }"#;
        let mut journal = Journal::new();
        add(
            &mut journal,
            "0:git",
            json!({
                "files": [{"path": "file.txt"}], "diff": "complete", "truncated": false,
            }),
        );
        let StepResult::Suspended(pending) = run_step(source, &journal, &Value::Null) else {
            panic!("expected a review ask");
        };
        let args = &pending[0].args;
        let parse_answer = |answer| {
            parse_structured_with_constraint(answer, &args["schema"], args.get("schema_constraint"))
        };
        assert!(parse_answer(r#"{"verdict":"approve"}"#).is_err());
        assert!(parse_answer(r#"{"verdict":"request_changes","findings":[]}"#).is_err());
        let answer = parse_answer(r#"{"verdict":"approve","findings":[]}"#).unwrap();
        add(&mut journal, &pending[0].key, answer.clone());
        assert_eq!(
            run_step(source, &journal, &Value::Null),
            StepResult::Completed(answer)
        );
    }

    #[test]
    fn full_review_refuses_a_truncated_file() {
        let report = json!({
            "files": [{"path": "large.rs", "status": "M", "additions": 1, "deletions": 0}],
            "diff": "partial",
            "truncated": true,
            "omitted": ["large.rs"]
        });
        let mut journal = Journal::new();
        journal.insert(
            "0:git".into(),
            JournalValue::Ok {
                ok: true,
                value: report.clone(),
            },
        );
        journal.insert(
            "1:git".into(),
            JournalValue::Ok {
                ok: true,
                value: report,
            },
        );
        let result = run_step(
            "async function main() { return await review({ path: 'repo', base: 'main', head: 'head', focus: 'bugs', acceptance: 'safe', mode: 'full' }); }",
            &journal,
            &Value::Null,
        );
        assert!(
            matches!(result, StepResult::Failed(ref error) if error.contains("full review input is truncated")),
            "{result:?}"
        );
    }

    #[test]
    fn review_run_step_dispatches_agent_for_an_untruncated_diff() {
        let report = json!({
            "files": [{"path": "src/lib.rs", "status": "M", "additions": 1, "deletions": 0}],
            "diff": "@@ -1 +1 @@\n-old\n+new\n",
            "truncated": false,
            "omitted": []
        });
        let mut journal = Journal::new();
        journal.insert(
            "0:git".into(),
            JournalValue::Ok {
                ok: true,
                value: report,
            },
        );
        let result = run_step(
            "async function main() { return await review({ path: '/tmp/worktree', base: 'main', head: 'head', focus: 'bugs', acceptance: 'safe' }); }",
            &journal,
            &Value::Null,
        );
        let StepResult::Suspended(pending) = result else {
            panic!("review should suspend for the model: {result:?}");
        };
        assert_eq!(pending[0].kind, "agent.ask");
        assert_eq!(pending[0].args["cwd"], "/tmp/worktree");
        assert!(
            pending[0].args["prompt"]
                .as_str()
                .unwrap()
                .contains("/tmp/worktree")
        );
    }

    #[test]
    fn bounded_review_refuses_a_truncated_file() {
        let report = json!({
            "files": [{"path": "large.rs", "status": "M", "additions": 1, "deletions": 0}],
            "diff": "partial",
            "truncated": true,
            "omitted": ["large.rs"]
        });
        let mut journal = Journal::new();
        journal.insert(
            "0:git".into(),
            JournalValue::Ok {
                ok: true,
                value: report.clone(),
            },
        );
        journal.insert(
            "1:git".into(),
            JournalValue::Ok {
                ok: true,
                value: report,
            },
        );
        let result = run_step(
            "async function main() { return await review({ path: 'repo', base: 'main', head: 'head', focus: 'bugs', acceptance: 'safe' }); }",
            &journal,
            &Value::Null,
        );
        assert!(
            matches!(result, StepResult::Failed(ref error) if error.contains("bounded review input is truncated")),
            "{result:?}"
        );
    }

    #[test]
    fn review_preserves_request_changes_without_findings() {
        let report = json!({
            "files": [{"path": "src/lib.rs", "status": "M", "additions": 1, "deletions": 0}],
            "diff": "complete",
            "truncated": false,
            "omitted": []
        });
        let mut journal = Journal::new();
        journal.insert(
            "0:git".into(),
            JournalValue::Ok {
                ok: true,
                value: report,
            },
        );
        let source = "async function main() { return await review({ path: 'repo', base: 'main', head: 'head', focus: 'bugs', acceptance: 'safe' }); }";
        let StepResult::Suspended(pending) = run_step(source, &journal, &Value::Null) else {
            panic!("review should suspend for the model");
        };
        journal.insert(
            pending[0].key.clone(),
            JournalValue::Ok {
                ok: true,
                value: json!({"verdict":"request_changes","findings":[]}),
            },
        );
        assert_eq!(
            run_step(source, &journal, &Value::Null),
            StepResult::Completed(json!({"verdict":"request_changes","findings":[]}))
        );
    }

    #[test]
    fn mutating_ask_disables_timeout_retry_and_fallback() {
        let source = "async function main() { return await ask('write', {mutating: true, route: [{ model: 'first', retries: 4, timeoutMs: 1 }, { model: 'second' }]}); }";
        let StepResult::Suspended(pending) = run_step(source, &Journal::new(), &Value::Null) else {
            panic!("expected a first dispatch");
        };
        assert_eq!(pending[0].args["mutating"], true);
        assert_eq!(pending[0].args["timeout_ms"], Value::Null);
        let mut journal = Journal::new();
        journal.insert(
            pending[0].key.clone(),
            JournalValue::Err {
                ok: false,
                error: r#"workflow_ask:{"action":"retry","error":"unknown"}"#.into(),
            },
        );
        assert!(matches!(
            run_step(source, &journal, &Value::Null),
            StepResult::Failed(_)
        ));
    }

    #[test]
    fn workflow_parallel_ask_retry_keys_survive_replay_order() {
        let source = "async function main() { return await Promise.all([ask('A'), ask('B')]); }";
        let failure = JournalValue::Err {
            ok: false,
            error: r#"workflow_ask:{"action":"retry","error":"503"}"#.into(),
        };
        let mut journal = Journal::new();
        journal.insert("1:agent.ask".into(), failure.clone());
        let StepResult::Suspended(pending) = run_step(source, &journal, &Value::Null) else {
            panic!("B should retry while A is pending");
        };
        let retry = pending
            .iter()
            .find(|call| call.args["prompt"] == "B")
            .unwrap();
        journal.insert(
            retry.key.clone(),
            JournalValue::Ok {
                ok: true,
                value: json!("B done"),
            },
        );
        journal.insert("0:agent.ask".into(), failure);
        let StepResult::Suspended(pending) = run_step(source, &journal, &Value::Null) else {
            panic!("A must not consume B's answer");
        };
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].args["prompt"], "A");
        journal.insert(
            pending[0].key.clone(),
            JournalValue::Ok {
                ok: true,
                value: json!("A done"),
            },
        );
        assert_eq!(
            run_step(source, &journal, &Value::Null),
            StepResult::Completed(json!(["A done", "B done"]))
        );
        let legacy = "async function main() { return await ask('A'); }";
        let StepResult::Suspended(legacy_pending) = run_step_with_ask_keys(
            legacy,
            &Journal::from([("0:agent.ask".into(), journal["0:agent.ask"].clone())]),
            &Value::Null,
            false,
        ) else {
            panic!("a legacy retry should remain pending");
        };
        assert_eq!(legacy_pending[0].key, "1:agent.ask");
    }

    #[tokio::test]
    async fn workflow_remote_message_cursor_falls_back_only_if_unsupported() {
        for code in ["unsupported_cursor", "unauthorized"] {
            let calls = Mutex::new(Vec::new());
            let messages = read_remote_workflow_messages(
                |request| {
                    let catalog::Request::Session(catalog::Session::Messages { cursor, .. }) =
                        request
                    else {
                        unreachable!()
                    };
                    let mut calls = calls.lock().unwrap();
                    let response = if cursor.is_some() {
                        json!({"code":code})
                    } else {
                        json!({"messages":[]})
                    };
                    calls.push(cursor);
                    std::future::ready(response)
                },
                "child",
                "workflow-turn:original".into(),
            )
            .await;
            let mut expected = vec![Some("workflow-turn:original".into())];
            if code == "unsupported_cursor" {
                expected.push(None);
                assert_eq!(messages, json!({"messages":[]}));
            } else {
                assert_eq!(messages["code"], "unauthorized");
            }
            assert_eq!(calls.into_inner().unwrap(), expected);
        }
    }

    #[test]
    fn workflow_retry_idle_clock_uses_last_activity() {
        let call = PendingCall {
            key: "0:agent.ask".into(),
            kind: "agent.ask".into(),
            args: json!({"timeout_ms": 1000}),
        };
        let dispatch = json!({
            "dispatched_at": unix_ms().saturating_sub(2000),
            "last_activity_at": unix_ms()
        });
        assert_eq!(ask_timeout(&call, &dispatch), None);
        let mut capped = call;
        capped.args["max_ms"] = json!(1500);
        assert!(
            ask_timeout(&capped, &dispatch)
                .unwrap()
                .starts_with("wall clock")
        );
    }

    #[tokio::test]
    async fn workflow_idle_events_postpone_timeout_and_silence_steers_once() {
        let directory = tempfile::tempdir().unwrap();
        let requests = Arc::new(AtomicUsize::new(0));
        let application = hosted(directory.path(), Arc::new(FakeChild(requests.clone())));
        let source =
            "async function main() { return await ask('work', { timeoutMs: 1000, retries: 0 }); }";
        let StepResult::Suspended(pending) = run_step(source, &Journal::new(), &Value::Null) else {
            panic!("ask should suspend");
        };
        let call = &pending[0];
        let job = application
            .jobs
            .start("workflow", "idle-observation", None)
            .unwrap();
        let dispatch = json!({
            "dispatched": true, "dispatched_at": 1, "last_activity_at": 1,
            "session_ref": "child-session", "native_session_id": "child-native", "turn_id": "turn-1"
        });
        application.jobs.update(&job.id, |job| {
            job.state = JobState::Waiting;
            job.result = Some(json!({
                "source":source, "pending":pending, "journal":{}, "dispatch":{&call.key:dispatch}
            }));
        }).unwrap();
        let read_dispatch = || {
            application
                .jobs
                .get(&job.id)
                .unwrap()
                .unwrap()
                .result
                .unwrap()["dispatch"][&call.key]
                .clone()
        };
        let age_dispatch = || {
            application
                .jobs
                .update(&job.id, |job| {
                    job.result.as_mut().unwrap()["dispatch"][&call.key]["last_activity_at"] =
                        json!(1);
                })
                .unwrap()
        };
        for status in ["inProgress", "completed"] {
            age_dispatch();
            let turn = json!({"turns":[{"id":"turn-1","status":"inProgress","items":[
                {"type":"commandExecution","id":"tool","status":status}
            ]}]});
            let observed = codex_ask_observation(&turn, Some("turn-1"), None);
            application.record_ask_activity(&job.id, &call.key, &read_dispatch(), &observed);
            application.tick();
            assert!(read_dispatch()["idle_probe"].is_null());
        }
        age_dispatch();
        wait_for_dispatch(&application, &job.id, "idle_probe").await;
        assert_eq!(read_dispatch()["idle_probe"], true);
        age_dispatch();
        let done = terminal_with_ticks(&application, &job.id).await;
        assert_eq!(done.state, JobState::Failed);
        assert!(done.error.unwrap().contains("idle timeout"));
        assert_eq!(requests.load(Ordering::SeqCst), 1);
    }

    struct LostAckChild {
        idle: bool,
        missing_receipt: bool,
        history: Mutex<BTreeMap<String, String>>,
    }

    impl ApplicationPort for LostAckChild {
        fn call<'a>(
            &'a self,
            _: &'a ConnectionIdentity,
            request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                match request {
                    catalog::Request::Create(catalog::Create::Named { .. }) => {
                        Some(CallToolResult::structured(json!({
                            "session_ref":"child-session","native_session_id":"child-native"
                        })))
                    }
                    catalog::Request::Deliver(catalog::Deliver::Session {
                        request_key, ..
                    }) => {
                        let lost = !self.idle || request_key.ends_with(":idle");
                        assert!(
                            self.history
                                .lock()
                                .unwrap()
                                .insert(request_key, "recovered".into())
                                .is_none()
                        );
                        Some(if lost {
                            let code = if self.idle {
                                "owner_response_timeout"
                            } else {
                                "outcome_unknown"
                            };
                            CallToolResult::structured_error(
                                json!({"code":code,"effect":"unknown"}),
                            )
                        } else {
                            CallToolResult::structured(
                                json!({"outcome":"confirmed","native_receipt_id":"recovered"}),
                            )
                        })
                    }
                    catalog::Request::Deliver(catalog::Deliver::Receipt {
                        request_key,
                        reconcile,
                        ..
                    }) => {
                        assert!(reconcile);
                        let history = self.history.lock().unwrap();
                        Some(CallToolResult::structured(
                            match history.get(&request_key).filter(|_| !self.missing_receipt) {
                                Some(native_id) => {
                                    json!({"state":"confirmed","native_receipt":{"native_id":native_id}})
                                }
                                None => json!({"found":false}),
                            },
                        ))
                    }
                    _ => panic!("unexpected request: {request:?}"),
                }
            })
        }
    }

    impl WorkflowCompletionReader for LostAckChild {
        fn completion(
            &self,
            _: &str,
            _: Option<&str>,
        ) -> Result<Option<WorkflowCompletion>, String> {
            unreachable!("workflow must observe the bound native turn")
        }

        fn observe(&self, _: &str, turn: Option<&str>, _: Option<&str>) -> AskObservation {
            let probe_sent = !self.idle
                || self
                    .history
                    .lock()
                    .unwrap()
                    .keys()
                    .any(|key| key.ends_with(":idle"));
            AskObservation {
                outcome: Ok((turn == Some("recovered") && probe_sent).then(|| {
                    WorkflowCompletion {
                        message_id: "final".into(),
                        text: "original work completed".into(),
                    }
                })),
                ..AskObservation::default()
            }
        }
    }

    async fn lost_ack_case(idle: bool) {
        let directory = tempfile::tempdir().unwrap();
        let child = Arc::new(LostAckChild {
            idle,
            missing_receipt: false,
            history: Mutex::default(),
        });
        let mut application = hosted(directory.path(), child.clone());
        Arc::get_mut(
            Arc::get_mut(&mut application)
                .unwrap()
                .host
                .as_mut()
                .unwrap(),
        )
        .unwrap()
        .reader = child.clone();
        let run = application.start_run(
            "lost-ack".into(),
            "async function main() { return await ask('work', { timeoutMs: 1000, maxMs: 5000 }); }".into(),
            Value::Null,
        ).unwrap();
        wait_for_dispatch(&application, &run.id, "dispatched").await;
        if idle {
            application
                .jobs
                .update(&run.id, |job| {
                    job.result.as_mut().unwrap()["dispatch"]["0:agent.ask"]["last_activity_at"] =
                        json!(1);
                })
                .unwrap();
        }
        let done = terminal_with_ticks(&application, &run.id).await;
        assert_eq!(
            done.result,
            Some(json!("original work completed")),
            "{done:?}"
        );
        let history = child.history.lock().unwrap();
        assert_eq!(history.len(), if idle { 2 } else { 1 });
        let request_key = format!("{}:0:agent.ask{}", run.id, if idle { ":idle" } else { "" });
        assert_eq!(history[&request_key], "recovered");
    }

    #[tokio::test]
    async fn workflow_reconciles_original_delivery_before_polling_receipt() {
        lost_ack_case(false).await;
    }

    #[tokio::test]
    async fn workflow_reconciles_idle_probe_without_switching_turns() {
        lost_ack_case(true).await;
    }

    #[tokio::test]
    async fn workflow_missing_original_receipt_expires_without_resending() {
        let directory = tempfile::tempdir().unwrap();
        let child = Arc::new(LostAckChild {
            idle: false,
            missing_receipt: true,
            history: Mutex::default(),
        });
        let application = hosted(directory.path(), child.clone());
        let run = application
            .start_run(
                "missing-receipt".into(),
                "async function main() { return await ask('work', { retries: 2 }); }".into(),
                Value::Null,
            )
            .unwrap();
        wait_for_dispatch(&application, &run.id, "awaiting_receipt").await;
        application
            .jobs
            .update(&run.id, |job| {
                job.result.as_mut().unwrap()["dispatch"]["0:agent.ask"]["dispatched_at"] = json!(1);
            })
            .unwrap();
        let done = terminal_with_ticks(&application, &run.id).await;
        assert_eq!(done.state, JobState::Failed);
        assert!(done.error.unwrap().contains("delivery outcome unknown"));
        assert_eq!(child.history.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn workflow_missing_idle_receipt_cannot_hide_or_replace_original_answer() {
        for receipt in [None, Some("unrelated-turn")] {
            let directory = tempfile::tempdir().unwrap();
            let child = Arc::new(LostAckChild {
                idle: true,
                missing_receipt: false,
                history: Mutex::default(),
            });
            let mut application = hosted(directory.path(), child.clone());
            Arc::get_mut(
                Arc::get_mut(&mut application)
                    .unwrap()
                    .host
                    .as_mut()
                    .unwrap(),
            )
            .unwrap()
            .reader = child.clone();
            let run = application
                .start_run(
                    "orphaned-probe".into(),
                    "async function main() { return await ask('work'); }".into(),
                    Value::Null,
                )
                .unwrap();
            wait_for_dispatch(&application, &run.id, "dispatched").await;
            let key = format!("{}:0:agent.ask:idle", run.id);
            child
                .history
                .lock()
                .unwrap()
                .insert("previous:idle".into(), "recovered".into());
            if let Some(turn) = receipt {
                child
                    .history
                    .lock()
                    .unwrap()
                    .insert(key.clone(), turn.into());
            }
            application
                .jobs
                .update(&run.id, |job| {
                    let dispatch = &mut job.result.as_mut().unwrap()["dispatch"]["0:agent.ask"];
                    dispatch["turn_id"] = json!("recovered");
                    dispatch["idle_probe"] = json!(true);
                    dispatch["idle_delivery_key"] = json!(key);
                })
                .unwrap();
            let done = terminal_with_ticks(&application, &run.id).await;
            assert_eq!(
                done.result,
                Some(json!("original work completed")),
                "{done:?}"
            );
            assert_eq!(
                child.history.lock().unwrap().len(),
                if receipt.is_some() { 3 } else { 2 }
            );
        }
    }

    #[derive(Default)]
    struct RetryingChild(Mutex<Vec<Value>>, Duration, bool);

    impl ApplicationPort for RetryingChild {
        fn call<'a>(
            &'a self,
            _: &'a ConnectionIdentity,
            request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                if matches!(request, catalog::Request::Create(_)) && !self.1.is_zero() {
                    tokio::time::sleep(self.1).await;
                }
                let mut events = self.0.lock().unwrap();
                let result = match request {
                    catalog::Request::Create(catalog::Create::Named { model, cwd, .. }) => {
                        let count = events
                            .iter()
                            .filter(|event| event["op"] == "create")
                            .count();
                        events.push(json!({"op":"create","model":model,"cwd":cwd}));
                        json!({"session_ref":format!("child-{count}"),"native_session_id":format!("native-{count}")})
                    }
                    catalog::Request::Deliver(catalog::Deliver::Session {
                        session_ref,
                        message,
                        request_key,
                        ..
                    }) => {
                        let busy = self.2 && !events.iter().any(|event| event["op"] == "deliver");
                        events.push(json!({"op":"deliver","ref":session_ref,"text":message,"key":request_key}));
                        if busy {
                            return Some(CallToolResult::structured_error(json!(
                                crate::error::Diagnostic::scope_busy()
                            )));
                        }
                        json!({"outcome":"confirmed","native_receipt_id":"fixture-turn"})
                    }
                    catalog::Request::Stop(catalog::Stop::Stop { session_ref, .. }) => {
                        events.push(json!({"op":"stop","ref":session_ref}));
                        json!({"native_interrupt":"acknowledged"})
                    }
                    _ => return None,
                };
                Some(CallToolResult::structured(result))
            })
        }
    }

    struct RetryObservation {
        events: Arc<RetryingChild>,
        error: &'static str,
        terminal: bool,
    }

    impl WorkflowCompletionReader for RetryObservation {
        fn completion(
            &self,
            native: &str,
            _: Option<&str>,
        ) -> Result<Option<WorkflowCompletion>, String> {
            self.observe(native, None, None).outcome
        }

        fn observe(&self, native: &str, turn: Option<&str>, _: Option<&str>) -> AskObservation {
            let mut events = self.events.0.lock().unwrap();
            let first = !events.iter().any(|event| event["op"] == "observe");
            events.push(json!({"op":"observe","native":native,"turn":turn}));
            AskObservation {
                activity: Some(if first { "failed" } else { "completed" }.into()),
                last_assistant: Some("left a commit".into()),
                terminal_turn: !first || self.terminal,
                read_error: (first && !self.terminal).then_some(WorkflowReadError::Timeout),
                outcome: if first && !self.terminal {
                    Ok(None)
                } else if first {
                    Err(self.error.into())
                } else {
                    Ok(Some(WorkflowCompletion {
                        message_id: "final".into(),
                        text: "done".into(),
                    }))
                },
            }
        }
    }

    fn retry_host(
        directory: &Path,
        child: &Arc<RetryingChild>,
        reader: Arc<dyn WorkflowCompletionReader>,
    ) -> WorkflowApplication {
        WorkflowApplication::open(&directory.join("owner.db"))
            .unwrap()
            .with_host(WorkflowHost {
                identity: principal(),
                create: child.clone(),
                create_resolver: None,
                deliver: child.clone(),
                mcp: None,
                callback: None,
                reader,
                instance_ref: "test-instance".into(),
                cwd: directory.to_string_lossy().into_owned(),
                reads: OnceLock::new(),
            })
    }

    fn first_dispatch(application: &WorkflowApplication, id: &str) -> Value {
        application
            .jobs
            .get(id)
            .unwrap()
            .unwrap()
            .result
            .unwrap_or_default()["dispatch"]["0:agent.ask"]
            .clone()
    }

    #[tokio::test]
    async fn workflow_catalog_refusal_retries_or_uses_explicit_fallback() {
        struct CatalogChild {
            child: Arc<RetryingChild>,
            code: &'static str,
            models: Mutex<Vec<Option<String>>>,
        }
        impl ApplicationPort for CatalogChild {
            fn call<'a>(
                &'a self,
                identity: &'a ConnectionIdentity,
                request: catalog::Request,
            ) -> ApplicationFuture<'a> {
                Box::pin(async move {
                    if let catalog::Request::Create(catalog::Create::Named { model, .. }) = &request
                    {
                        let first = {
                            let mut models = self.models.lock().unwrap();
                            models.push(model.clone());
                            models.len() == 1
                        };
                        if first {
                            return Some(CallToolResult::structured_error(
                                json!({"code":self.code,"effect":"none","message":"catalog unavailable"}),
                            ));
                        }
                    }
                    self.child.call(identity, request).await
                })
            }
        }
        struct Completed;
        impl WorkflowCompletionReader for Completed {
            fn completion(
                &self,
                _: &str,
                _: Option<&str>,
            ) -> Result<Option<WorkflowCompletion>, String> {
                Ok(Some(WorkflowCompletion {
                    message_id: "final".into(),
                    text: "done".into(),
                }))
            }
        }
        for (code, route, expected, state) in [
            (
                "model_catalog_unavailable",
                "[{ model: 'gpt-6.1-terra', retries: 2, backoffMs: 1 }]",
                vec!["gpt-6.1-terra", "gpt-6.1-terra"],
                JobState::Completed,
            ),
            (
                "unsupported_model",
                "[{ model: 'gpt-6.1-terra', retries: 2 }, { model: 'gpt-6.2-sol' }]",
                vec!["gpt-6.1-terra", "gpt-6.2-sol"],
                JobState::Completed,
            ),
            (
                "unsupported_model",
                "[{ model: 'gpt-6.1-terra' }, {}]",
                vec!["gpt-6.1-terra"],
                JobState::Failed,
            ),
            (
                "unsupported_model",
                "[{ model: 'gpt-6.1-terra' }, { model: 'other-model' }]",
                vec!["gpt-6.1-terra"],
                JobState::Failed,
            ),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let child = Arc::new(RetryingChild::default());
            let catalog = Arc::new(CatalogChild {
                child: child.clone(),
                code,
                models: Mutex::new(Vec::new()),
            });
            let mut application = retry_host(directory.path(), &child, Arc::new(Completed));
            Arc::get_mut(application.host.as_mut().unwrap())
                .unwrap()
                .create = catalog.clone();
            let source = format!(
                "async function main() {{ return await ask('work', {{ route: {route} }}); }}"
            );
            compile_workflow(&source).unwrap();
            let run = application
                .start_run("catalog-retry".into(), source, Value::Null)
                .unwrap();
            let done = terminal_with_ticks(&application, &run.id).await;
            assert_eq!(done.state, state, "{code}: {:?}", done.error);
            assert_eq!(
                *catalog.models.lock().unwrap(),
                expected
                    .into_iter()
                    .map(|s| Some(s.to_owned()))
                    .collect::<Vec<_>>()
            );
        }
    }

    async fn wait_for_dispatch(application: &WorkflowApplication, id: &str, field: &str) {
        for _ in 0..100 {
            if first_dispatch(application, id)[field] == true {
                return;
            }
            application.tick();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!(
            "dispatch did not set {field}: {:?}",
            first_dispatch(application, id)
        );
    }

    #[tokio::test]
    async fn workflow_read_retry_consumes_original_turn_answer() {
        let directory = tempfile::tempdir().unwrap();
        let child = Arc::new(RetryingChild::default());
        let application = retry_host(
            directory.path(),
            &child,
            Arc::new(RetryObservation {
                events: child.clone(),
                error: "transport timeout",
                terminal: false,
            }),
        );
        let run = application
            .start_run(
                "read-retry".into(),
                "async function main() { return await ask('work', { backoffMs: 1 }); }".into(),
                Value::Null,
            )
            .unwrap();
        let done = terminal_with_ticks(&application, &run.id).await;
        assert_eq!(done.result, Some(json!("done")), "{done:?}");
        let events = child.0.lock().unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| event["op"] == "deliver")
                .count(),
            1,
            "{events:?}"
        );
        let reads: Vec<_> = events
            .iter()
            .filter(|event| event["op"] == "observe")
            .collect();
        assert_eq!(reads.len(), 2);
        assert!(reads.iter().all(|event| event["turn"] == "fixture-turn"));
        assert_eq!(
            done.metadata.unwrap()["dispatch"]["0:agent.ask"]["read_error"],
            json!({"code":"timeout","summary":"Codex read timed out"})
        );
    }

    #[tokio::test]
    async fn workflow_read_retry_expires_without_redelivery() {
        struct Unavailable;
        impl WorkflowCompletionReader for Unavailable {
            fn completion(
                &self,
                _: &str,
                _: Option<&str>,
            ) -> Result<Option<WorkflowCompletion>, String> {
                unreachable!()
            }
            fn observe(&self, _: &str, _: Option<&str>, _: Option<&str>) -> AskObservation {
                AskObservation {
                    read_error: Some(WorkflowReadError::ServiceUnavailable),
                    ..AskObservation::default()
                }
            }
        }
        for options in ["timeoutMs: 500, retries: 2", "retries: 2"] {
            let directory = tempfile::tempdir().unwrap();
            let child = Arc::new(RetryingChild::default());
            let application = retry_host(directory.path(), &child, Arc::new(Unavailable));
            let run = application
                .start_run(
                    "read-deadline".into(),
                    format!(
                        "async function main() {{ return await ask('work', {{ {options} }}); }}"
                    ),
                    Value::Null,
                )
                .unwrap();
            wait_for_dispatch(&application, &run.id, "dispatched").await;
            application.jobs.update(&run.id, |job| {
                job.result.as_mut().unwrap()["dispatch"]["0:agent.ask"]["read_retry_started_at"] = json!(1);
            }).unwrap();
            let done = terminal_with_ticks(&application, &run.id).await;
            assert_eq!(done.state, JobState::Failed);
            assert!(
                done.error
                    .unwrap()
                    .contains("Codex read service unavailable")
            );
            assert_eq!(
                child
                    .0
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|event| event["op"] == "deliver")
                    .count(),
                1
            );
        }
    }

    #[test]
    fn workflow_fleet_read_preserves_error_category() {
        use crate::adapters::codex::{connection::RpcError, read::CodexReadError};
        assert_eq!(
            workflow_read_error_code(Some("owner_read_cooling_down")),
            Some(WorkflowReadError::Timeout)
        );
        for (code, expected, retryable) in [
            (403, WorkflowReadError::Unauthorized, false),
            (503, WorkflowReadError::ServiceUnavailable, true),
        ] {
            let local = workflow_read_error(CodexReadError::Rpc(RpcError::Remote {
                request_id: 1,
                code: Some(code),
                message: "private provider details".into(),
            }));
            let remote = workflow_read_error_code(Some(local.code())).unwrap();
            assert_eq!(remote, expected);
            assert_eq!(remote.retryable(), retryable);
        }
    }

    #[test]
    fn workflow_legacy_ask_replays_sleep_and_recovery_log() {
        let source =
            "async function main() { return await ask('work', { retries: 1, backoffMs: 10 }); }";
        let mut journal = Journal::from([(
            "0:agent.ask".into(),
            JournalValue::Err {
                ok: false,
                error: "503".into(),
            },
        )]);
        for (key, value) in [
            ("1:sleep", Value::Null),
            ("2:agent.ask", json!("done")),
            ("3:log", Value::Null),
        ] {
            let StepResult::Suspended(pending) =
                run_step_with_ask_keys(source, &journal, &Value::Null, false)
            else {
                panic!("expected {key}");
            };
            assert_eq!(pending[0].key, key);
            journal.insert(key.into(), JournalValue::Ok { ok: true, value });
        }
        assert_eq!(
            run_step_with_ask_keys(source, &journal, &Value::Null, false),
            StepResult::Completed(json!("done"))
        );
    }

    #[test]
    fn workflow_receipt_deadline_defaults_and_respects_max_ms() {
        let mut call = PendingCall {
            key: "0:agent.ask".into(),
            kind: "agent.ask".into(),
            args: json!({}),
        };
        let dispatch = json!({"awaiting_receipt":true,"dispatched_at":5000,"started_at":1000});
        assert_eq!(delivery_receipt_deadline(&call, &dispatch), Some(35_000));
        call.args["max_ms"] = json!(8000);
        assert_eq!(delivery_receipt_deadline(&call, &dispatch), Some(9000));
    }

    #[tokio::test]
    async fn workflow_idle_probe_requires_persisted_claim() {
        let directory = tempfile::tempdir().unwrap();
        let requests = Arc::new(AtomicUsize::new(0));
        let application = hosted(directory.path(), Arc::new(FakeChild(requests.clone())));
        let call = PendingCall {
            key: "0:agent.ask".into(),
            kind: "agent.ask".into(),
            args: json!({"timeout_ms":1}),
        };
        let journal = Journal::new();
        let dispatch =
            json!({"session_ref":"child-session","turn_id":"turn-1","last_activity_at":1});
        let job = application.jobs.start("workflow", "claim", None).unwrap();
        application
            .jobs
            .update(&job.id, |job| {
                job.state = JobState::Waiting;
                job.result =
                    Some(json!({"dispatch":{&call.key:dispatch}, "pending":[call], "journal":{}}));
            })
            .unwrap();
        let tmp = WorkflowApplication::workflow_jobs_path(&directory.path().join("owner.db"))
            .with_extension("tmp");
        fs::create_dir(&tmp).unwrap();
        application.poll_ask_timeout(
            &job.id,
            "",
            &journal,
            &call,
            &dispatch,
            application.host.as_ref().unwrap(),
        );
        tokio::task::yield_now().await;
        assert_eq!(requests.load(Ordering::SeqCst), 0);
        fs::remove_dir(&tmp).unwrap();
        application.poll_ask_timeout(
            &job.id,
            "",
            &journal,
            &call,
            &dispatch,
            application.host.as_ref().unwrap(),
        );
        tokio::task::yield_now().await;
        assert_eq!(requests.load(Ordering::SeqCst), 1);
    }

    async fn workflow_retry_case(error: &'static str, route: &str) -> (JobRecord, Vec<Value>) {
        let directory = tempfile::tempdir().unwrap();
        let child = Arc::new(RetryingChild::default());
        let application = retry_host(
            directory.path(),
            &child,
            Arc::new(RetryObservation {
                events: child.clone(),
                error,
                terminal: true,
            }),
        );
        let source = format!(
            "async function main() {{ return await ask('original prompt', {{ route: {route} }}); }}"
        );
        let run = application
            .start_run("workflow-retry".into(), source, Value::Null)
            .unwrap();
        let done = terminal_with_ticks(&application, &run.id).await;
        let events = child.0.lock().unwrap().clone();
        (done, events)
    }

    #[tokio::test]
    async fn workflow_transient_retry_uses_the_same_native_session() {
        let (done, events) = workflow_retry_case(
            "Codex turn reported an error",
            "[{ model: 'sol', backoffMs: 1 }]",
        )
        .await;
        assert_eq!(done.result, Some(json!("done")), "{done:?}");
        assert_eq!(
            events
                .iter()
                .filter(|event| event["op"] == "create")
                .count(),
            1
        );
        assert_eq!(events[2]["native"], "native-0");
        assert_eq!(events[4]["native"], "native-0");
        assert_eq!(events[1]["ref"], events[3]["ref"]);
        let prompt = events[3]["text"].as_str().unwrap();
        assert!(
            prompt.contains("Codex turn reported an error") && prompt.contains("check git status")
        );
        assert!(!prompt.contains("original prompt"));
        assert_eq!(
            done.metadata.unwrap()["dispatch"]["0:agent.ask:0:2"]["continued_from"],
            "0:agent.ask"
        );
    }

    #[tokio::test]
    async fn workflow_quota_fallback_interrupts_before_changing_models() {
        let (done, events) = workflow_retry_case(
            "usage limit reached",
            "[{ model: 'sol' }, { model: 'terra' }]",
        )
        .await;
        assert_eq!(done.result, Some(json!("done")), "{done:?}");
        assert_eq!(events[3], json!({"op":"stop","ref":"child-0"}));
        assert_eq!(events[4]["op"], "create");
        assert_eq!(events[4]["model"], "terra");
        let prompt = events[5]["text"].as_str().unwrap();
        assert!(
            prompt.contains("original prompt")
                && prompt.contains("left a commit")
                && prompt.contains("check git log")
        );
        assert_eq!(events[6]["native"], "native-1");
    }

    #[tokio::test]
    async fn workflow_route_cwd_change_replaces_the_child() {
        let (done, events) = workflow_retry_case(
            "usage limit reached",
            "[{ model: 'sol', cwd: '/work/a' }, { model: 'sol', cwd: '/work/b' }]",
        )
        .await;
        assert_eq!(done.result, Some(json!("done")));
        assert_eq!(events[0]["cwd"], "/work/a");
        assert_eq!(events[3]["op"], "stop");
        assert_eq!(events[4]["cwd"], "/work/b");
        assert_eq!(events[6]["native"], "native-1");
    }

    #[tokio::test]
    async fn workflow_expired_create_saves_the_session_without_delivering() {
        let directory = tempfile::tempdir().unwrap();
        let child = Arc::new(RetryingChild(
            Mutex::default(),
            Duration::from_millis(400),
            false,
        ));
        let application = retry_host(
            directory.path(),
            &child,
            Arc::new(RetryObservation {
                events: child.clone(),
                error: "",
                terminal: false,
            }),
        );
        let run = application
            .start_run(
                "slow-create".into(),
                "async function main() { return await ask('work', { maxMs: 200 }); }".into(),
                Value::Null,
            )
            .unwrap();
        let done = terminal_with_ticks(&application, &run.id).await;
        assert_eq!(done.state, JobState::Failed);
        assert_eq!(
            done.metadata.unwrap()["dispatch"]["0:agent.ask"]["session_ref"],
            "child-0"
        );
        assert!(
            !child
                .0
                .lock()
                .unwrap()
                .iter()
                .any(|event| event["op"] == "deliver")
        );
    }

    #[tokio::test]
    async fn workflow_scope_busy_retries_original_delivery_and_key() {
        let directory = tempfile::tempdir().unwrap();
        let child = Arc::new(RetryingChild(Mutex::default(), Duration::ZERO, true));
        let application = retry_host(
            directory.path(),
            &child,
            Arc::new(RetryObservation {
                events: child.clone(),
                error: "",
                terminal: false,
            }),
        );
        let run = application
            .start_run(
                "scope-busy".into(),
                "async function main() { return await ask('original', { retries: 0 }); }".into(),
                Value::Null,
            )
            .unwrap();
        let done = terminal_with_ticks(&application, &run.id).await;
        assert_eq!(done.result, Some(json!("done")), "{done:?}");
        let events = child.0.lock().unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| event["op"] == "create")
                .count(),
            1
        );
        assert_eq!(events[1]["text"], "original");
        assert_eq!(events[1], events[2]);
    }

    #[tokio::test]
    async fn workflow_wall_timeout_waits_for_correction_before_stopping() {
        #[derive(Default)]
        struct Correction {
            child: RetryingChild,
            started: tokio::sync::Notify,
            finish: tokio::sync::Notify,
        }
        impl ApplicationPort for Correction {
            fn call<'a>(
                &'a self,
                identity: &'a ConnectionIdentity,
                request: catalog::Request,
            ) -> ApplicationFuture<'a> {
                Box::pin(async move {
                    match &request {
                        catalog::Request::Deliver(catalog::Deliver::Session {
                            request_key,
                            ..
                        }) if request_key.ends_with(":schema:1") => {
                            self.started.notify_one();
                            self.finish.notified().await;
                            return Some(CallToolResult::structured(
                                json!({"outcome":"confirmed","native_receipt_id":"T2"}),
                            ));
                        }
                        catalog::Request::Stop(catalog::Stop::Stop { request_key, .. }) => {
                            assert!(request_key.ends_with(":schema:1"));
                        }
                        _ => {}
                    }
                    self.child.call(identity, request).await
                })
            }
        }
        impl WorkflowCompletionReader for Correction {
            fn completion(
                &self,
                _: &str,
                _: Option<&str>,
            ) -> Result<Option<WorkflowCompletion>, String> {
                unreachable!()
            }

            fn observe(&self, _: &str, turn: Option<&str>, _: Option<&str>) -> AskObservation {
                if turn == Some("T2") {
                    return AskObservation::default();
                }
                AskObservation {
                    terminal_turn: true,
                    activity: Some("T1 completed".into()),
                    outcome: Ok(Some(WorkflowCompletion {
                        message_id: "m1".into(),
                        text: "not JSON".into(),
                    })),
                    ..AskObservation::default()
                }
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let child = Arc::new(Correction::default());
        let mut application = hosted(directory.path(), child.clone());
        Arc::get_mut(
            Arc::get_mut(&mut application)
                .unwrap()
                .host
                .as_mut()
                .unwrap(),
        )
        .unwrap()
        .reader = child.clone();
        let run = application.start_run("correction-expiry".into(), "async function main() { return await ask('work', { maxMs: 20000, schema: { type: 'object' } }); }".into(), Value::Null).unwrap();
        wait_for_dispatch(&application, &run.id, "dispatched").await;
        application.tick();
        tokio::time::timeout(Duration::from_secs(5), child.started.notified())
            .await
            .unwrap();
        application
            .jobs
            .update(&run.id, |job| {
                job.result.as_mut().unwrap()["dispatch"]["0:agent.ask"]["started_at"] = json!(1);
            })
            .unwrap();
        application.tick();
        let dispatch = first_dispatch(&application, &run.id);
        child.finish.notify_one();
        assert!(
            dispatch["slot"].is_array() || dispatch["slot"].is_object(),
            "{dispatch}"
        );
        let done = terminal_with_ticks(&application, &run.id).await;
        assert!(done.error.unwrap().contains("wall clock limit"));
        assert_eq!(child.child.0.lock().unwrap().last().unwrap()["op"], "stop");
    }

    #[tokio::test]
    async fn workflow_wall_timeout_stops_before_releasing_slot() {
        struct StillRunning;
        impl WorkflowCompletionReader for StillRunning {
            fn completion(
                &self,
                _: &str,
                _: Option<&str>,
            ) -> Result<Option<WorkflowCompletion>, String> {
                Ok(None)
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let child = Arc::new(RetryingChild::default());
        let application = retry_host(directory.path(), &child, Arc::new(StillRunning));
        application
            .slots
            .lock()
            .unwrap()
            .limits
            .insert(("test-instance".into(), "sol".into()), 1);
        let first = application.start_run("expired".into(), "async function main() { return await ask('first', { model: 'sol', maxMs: 20000 }); }".into(), Value::Null).unwrap();
        wait_for_dispatch(&application, &first.id, "dispatched").await;
        let second = application
            .start_run(
                "queued".into(),
                "async function main() { return await ask('second', { model: 'sol' }); }".into(),
                Value::Null,
            )
            .unwrap();
        wait_for_dispatch(&application, &second.id, "queued_for_slot").await;
        application
            .jobs
            .update(&first.id, |job| {
                job.result.as_mut().unwrap()["dispatch"]["0:agent.ask"]["started_at"] = json!(1);
            })
            .unwrap();
        // Also exercise the observation path where the clock expires after
        // its first deadline check, just before it handles the idle timer.
        let result = application
            .jobs
            .get(&first.id)
            .unwrap()
            .unwrap()
            .result
            .unwrap();
        let pending: Vec<PendingCall> = serde_json::from_value(result["pending"].clone()).unwrap();
        application.poll_ask_timeout(
            &first.id,
            result["source"].as_str().unwrap(),
            &Journal::new(),
            &pending[0],
            &result["dispatch"]["0:agent.ask"],
            application.host.as_ref().unwrap(),
        );
        assert!(first_dispatch(&application, &first.id)["slot"].is_array());
        let done = terminal_with_ticks(&application, &first.id).await;
        assert_eq!(done.state, JobState::Failed);
        assert!(done.error.unwrap().contains("wall clock limit"));
        wait_for_dispatch(&application, &second.id, "dispatched").await;
        let events = child.0.lock().unwrap();
        assert_eq!(events[2], json!({"op":"stop","ref":"child-0"}));
        assert_eq!(events[3]["op"], "create");
    }

    #[tokio::test]
    async fn workflow_local_read_does_not_block_ticks_or_duplicate_poll() {
        struct BlockingRead {
            entered: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
            release: Mutex<std::sync::mpsc::Receiver<()>>,
            calls: AtomicUsize,
        }
        impl WorkflowCompletionReader for BlockingRead {
            fn completion(
                &self,
                _: &str,
                _: Option<&str>,
            ) -> Result<Option<WorkflowCompletion>, String> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                self.entered
                    .lock()
                    .unwrap()
                    .take()
                    .unwrap()
                    .send(())
                    .unwrap();
                self.release
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap();
                Ok(Some(WorkflowCompletion {
                    message_id: "done".into(),
                    text: "original answer".into(),
                }))
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let child = Arc::new(RetryingChild::default());
        let (entered_tx, entered) = tokio::sync::oneshot::channel();
        let (release, release_rx) = std::sync::mpsc::channel();
        let reader = Arc::new(BlockingRead {
            entered: Mutex::new(Some(entered_tx)),
            release: Mutex::new(release_rx),
            calls: AtomicUsize::new(0),
        });
        let application = retry_host(directory.path(), &child, reader.clone());
        let run = application
            .start_run(
                "blocking-read".into(),
                "async function main() { return await ask('work'); }".into(),
                Value::Null,
            )
            .unwrap();
        wait_for_dispatch(&application, &run.id, "dispatched").await;
        application.tick();
        tokio::time::timeout(Duration::from_secs(2), entered)
            .await
            .unwrap()
            .unwrap();
        application.tick();
        tokio::task::yield_now().await;
        release.send(()).unwrap();
        assert_eq!(
            terminal_with_ticks(&application, &run.id).await.result,
            Some(json!("original answer"))
        );
        assert_eq!(reader.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn workflow_permanent_failure_skips_retries_and_fallback() {
        let (done, events) =
            workflow_retry_case("model not found", "[{ model: 'sol' }, { model: 'terra' }]").await;
        assert_eq!(done.state, JobState::Failed);
        assert_eq!(events.len(), 3);
    }

    #[test]
    fn workflow_retry_classes_choose_backoff_reset_or_failure() {
        for error in [
            "429",
            "500",
            "502",
            "503",
            "504",
            "overloaded",
            "model at capacity",
            "connection reset",
            "transport timeout",
            "Codex turn reported an error",
        ] {
            assert!(classify(error) == AskError::Transient, "{error}");
        }
        for error in [
            "invalid_request",
            "empty prompt",
            "auth refused",
            "model not found",
            "invalid request schema",
        ] {
            assert!(classify(error) == AskError::Permanent, "{error}");
        }
        let quota =
            r#"failure: {"message":"usage limit reached with HTTP 429","reset_at_ms":91234}"#;
        assert!(classify(quota) == AskError::Quota);
        let mut call = PendingCall {
            key: "0:agent.ask".into(),
            kind: "agent.ask".into(),
            args: json!({"attempt":1}),
        };
        let retry = |call: &PendingCall, error| retry_at(call, classify(error), error, 100, "job");
        assert!((100..=10100).contains(&retry(&call, "429").unwrap()));
        assert_eq!(retry(&call, quota), Some(91234));
        assert_eq!(retry(&call, "quota exhausted"), Some(300100));
        assert_eq!(retry(&call, "empty prompt"), None);
        call.args = json!({"attempt":1000});
        assert!((100..=300100).contains(&retry(&call, "503").unwrap()));
        call.args = json!({"attempt":2,"retries":1,"has_fallback":true});
        assert_eq!(retry(&call, "429"), None);
        assert_eq!(retry(&call, quota), None);
    }

    #[test]
    fn workflow_ask_waits_for_native_turn_final_answer() {
        let mut thread = json!({"turns":[{"id":"turn-1","status":"inProgress","items":[
            {"type":"userMessage","id":"prompt"},
            {"type":"agentMessage","id":"comment","phase":"commentary","text":"Working"},
            {"type":"commandExecution","id":"tool"}
        ]}]});
        let read = |thread: &Value| codex_ask_observation(thread, Some("turn-1"), None);
        let first = read(&thread);
        assert_eq!(first.outcome, Ok(None));
        thread["turns"][0]["items"][2]["status"] = json!("completed");
        let second = read(&thread);
        assert_ne!(second.activity, first.activity);
        thread["turns"][0]["status"] = json!("completed");
        assert_eq!(read(&thread).outcome, Ok(None));
        thread["turns"][0]["items"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type":"agentMessage","id":"final","phase":"final_answer","text":"Done"}));
        assert_eq!(read(&thread).outcome.unwrap().unwrap().text, "Done");
        thread["turns"][0]["items"][3]["text"] = json!("Approve?");
        assert_eq!(read(&thread).outcome, Ok(None));
        thread["turns"][0]["items"][3]["text"] = json!("Need your decision");
        thread["turns"][0]["items"][3]["questions"] = json!([{"title":"Approve?"}]);
        assert_eq!(read(&thread).outcome, Ok(None));
    }

    #[test]
    fn ask_route_type_checks() {
        validate_source("export default async function main() {\n  return await ask<string>('x', { route: [{ model: 'gpt-6.1-terra', retries: 3, backoffMs: 10000, timeoutMs: 1800000 }, { model: 'gpt-6.2-sol' }, { instance: 'opencode-noticeplace-local', model: 'zai-coding-plan/glm-5.4', cwd: '/tmp' }] });\n}").unwrap();
    }

    #[test]
    fn checked_in_review_workflow_type_checks_against_the_facade() {
        validate_source(include_str!("../../../deploy/workflows/code-review-ci.ts")).unwrap();
    }

    #[test]
    fn remote_answer_errors_when_completed_turn_has_no_prompt_in_incomplete_page() {
        let messages = json!({"page": {
            "complete": false,
            "messages": vec![json!({"role": "assistant", "id": "answer", "text": "done"}); 200]
        }});
        let error = remote_answer(
            &json!({"status": "idle", "event": "completed"}),
            &messages,
            None,
            None,
        )
        .unwrap_err();
        assert!(error.contains("user prompt"), "{error}");
    }

    #[test]
    fn remote_answer_waits_for_a_finished_turn_and_ignores_older_replies() {
        let messages = json!({"page": {"messages": [
            {"role": "assistant", "id": "old", "text": "old"},
            {"role": "user", "id": "prompt", "text": "prompt"},
            {"role": "assistant", "id": "blank", "text": "  "},
            {"role": "assistant", "id": "answer-1", "text": "new"},
        ]}});
        assert_eq!(
            remote_answer(&json!({"status": "running"}), &messages, None, None),
            Ok(None)
        );
        assert_eq!(
            remote_answer(
                &json!({"status": "idle", "event":"completed", "failure": null}),
                &messages,
                None,
                None
            ),
            Ok(Some(WorkflowCompletion {
                message_id: "answer-1".into(),
                text: "new".into(),
            }))
        );
        assert_eq!(
            remote_answer(
                &json!({"status":"idle","event":"completed"}),
                &messages,
                Some("answer-1"),
                None
            ),
            Ok(None)
        );
        assert!(
            remote_answer(
                &json!({"status": "idle", "failure": "quota"}),
                &messages,
                None,
                None
            )
            .is_err()
        );
        assert!(remote_answer(&json!({"status": "failed"}), &messages, None, None).is_err());
    }

    #[test]
    fn an_unconfirmed_delivery_counts_as_sent() {
        let landed = |code: &str| {
            delivery_may_have_landed(&CallToolResult::structured_error(json!({"code": code})))
        };
        assert!(landed("outcome_unknown"));
        assert!(landed("idempotency_conflict"));
        assert!(!landed("delivery_refused"));
    }

    #[test]
    fn ask_route_passes_the_step_instance_to_the_dispatch() {
        let source = "async function main() { return await ask('p', { route: [{ instance: 'opencode-x', model: 'glm', cwd: '/w' }] }); }";
        assert!(!PRELUDE.contains("instance_ref: step.instance_ref"));
        let StepResult::Suspended(pending) = run_step(source, &Journal::new(), &Value::Null) else {
            panic!("ask suspends on its first dispatch");
        };
        assert_eq!(pending[0].args["instance"], "opencode-x");
        assert!(pending[0].args.get("instance_ref").is_none());
        assert_eq!(pending[0].args["cwd"], "/w");
    }
}
