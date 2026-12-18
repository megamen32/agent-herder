//! Deterministic replay of workflow JavaScript.
//!
//! The JavaScript guest only sees synchronous journal lookups wrapped in
//! native promises. A missing lookup leaves that promise unresolved, so the
//! host can discard the runtime and resume from the beginning after a result
//! is recorded.

use crate::{
    adapters::ahap_dispatch::manifest,
    domain::harness_caps::{leader_model, workflow_target},
    application::automation_jobs::{JobRecord, JobRegistry, JobState},
    auth::identity::ConnectionIdentity,
    mcp::{
        catalog,
        transport::{ApplicationFuture, ApplicationPort},
    },
};
use futures_util::stream::{self, StreamExt};
use rmcp::model::CallToolResult;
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
mod remote_opencode;
pub mod native_exec; mod guest; pub use guest::run_step; use guest::run_step_interruptible; #[cfg(test)] use guest::run_step_with_ask_keys; #[cfg(test)] use guest::PRELUDE; mod schedule; mod cron_host; use schedule::*; mod provider_error; mod retry; mod timers; use provider_error::{AskError, classify, session_is_gone, quota_reset_ms, has_status}; use retry::retry_at; use timers::timer_deadlines; mod state; mod state_store; use state::apply_state_write; mod graph; pub use graph::{definition_graph, execution_graph}; mod blocks; mod block_store; pub use block_store::BlockRepository; pub use blocks::{compose_source, github_wait_ci, resource_wait, bezbrowser_wait_inbox}; use blocks::{validate_fragment, block_declaration}; mod facade; mod compiler; pub use compiler::{validate_source, compile_workflow}; use facade::FACADE_DTS; #[cfg(test)] use compiler::{typescript_module, TYPESCRIPT_DRIVER};
pub mod native_policy; mod definition; mod builtins; mod trigger_bridge; pub use definition::{WorkflowDefinition, WorkflowRevision, WorkflowAutomation, BlockDefinition}; use definition::validate_definition; use builtins::{BUILTIN_PREFIX, builtin_workflows}; use trigger_bridge::{source_export_object, workflow_triggers_from_source};
#[cfg(test)]
use crate::auth::identity::Caller;
use native_exec::{ExecJournal, NativeExec};
use tokio::io::{AsyncRead, AsyncReadExt};
#[cfg(target_os = "linux")]
mod coderabbit;
mod dispatch; mod dispatch_decide; mod autopilot; mod immediate_host; mod receipts; use immediate_host::*; use receipts::*; mod journal; mod resume; pub use journal::{JournalValue, JournalSettlement}; use journal::{sequence_journal, journal_response, journal_revision, stamp_journal}; pub use resume::resume_journal; use resume::native_resume_journal;

mod webhook;
pub use webhook::*;
mod core_types;
pub use core_types::*;
mod read_error;
pub use read_error::*;
mod callbacks;
pub use callbacks::*;

mod registry;
pub use registry::*;
mod question_parse;
pub use question_parse::*;
mod effort;
use effort::*;
mod structured;
pub use structured::*;

mod http;
use http::*;
mod browser_relay;
pub use browser_relay::*;
mod remote_poll;
pub use remote_poll::*;
mod ask_timing;
pub use ask_timing::*;
mod app_types;
pub use app_types::*;

mod util;
use util::*;
mod git;
use git::*;
mod git_branches;
use git_branches::*;
mod run_view;
use run_view::*;
mod port;
#[path = "workflow_http_policy.rs"] mod http_policy; use http_policy::request::{WorkflowHttpRequest, MaterializedHttpRequest, validate_http_url_with_policy, pinned_target, materialize_http_request}; pub use http_policy::request::validate_http_url;
#[path = "workflow_event_merge.rs"] mod event_merge;
#[path = "workflow_immediate_receipts.rs"] mod immediate_receipts;
#[path = "workflow_questions.rs"] mod questions;

impl WorkflowApplication {
    const INLINE_ARTIFACT_BYTES: usize = 64 * 1024;

    fn store_artifact(&self, run_id: &str, call: &PendingCall) -> Result<Value, String> {
        let id = call.args["id"]
            .as_str()
            .filter(|id| {
                !id.is_empty()
                    && id.len() <= 128
                    && id.chars().all(|character| {
                        character.is_ascii_alphanumeric() || "._-".contains(character)
                    })
            })
            .ok_or_else(|| {
                "artifact id must use only letters, numbers, '.', '_' or '-'".to_owned()
            })?;
        let options = &call.args["options"];
        let title = options["title"]
            .as_str()
            .filter(|title| !title.trim().is_empty())
            .ok_or_else(|| "artifact title is required".to_owned())?;
        let kind = options["kind"]
            .as_str()
            .filter(|kind| matches!(*kind, "markdown" | "json"))
            .ok_or_else(|| "artifact kind must be markdown or json".to_owned())?;
        let content = call.args["content"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| {
                serde_json::to_string_pretty(&call.args["content"])
                    .unwrap_or_else(|_| call.args["content"].to_string())
            });
        let bytes = content.len();
        let mut artifact = json!({
            "id":id,
            "title":title,
            "description":options.get("description").cloned().unwrap_or(Value::Null),
            "kind":kind,
            "bytes":bytes,
            "primary":options["primary"].as_bool().unwrap_or(false),
        });
        if bytes > Self::INLINE_ARTIFACT_BYTES {
            static VERSION: AtomicU64 = AtomicU64::new(0);
            let directory = self.run_directory.join(run_id);
            fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
            let path = directory.join(format!(
                "{id}-{}-{}-{}.{}",
                std::process::id(),
                unix_ms(),
                VERSION.fetch_add(1, Ordering::Relaxed),
                if kind == "json" { "json" } else { "md" }
            ));
            let temporary = path.with_extension("tmp");
            fs::write(&temporary, content.as_bytes()).map_err(|error| error.to_string())?;
            fs::rename(&temporary, &path).map_err(|error| error.to_string())?;
            artifact["path"] = json!(path);
        } else {
            artifact["content"] = json!(content);
        }
        let previous_path = self
            .jobs
            .get(run_id)
            .ok()
            .flatten()
            .and_then(|job| job.metadata)
            .and_then(|metadata| {
                metadata["artifacts"][id]["path"]
                    .as_str()
                    .map(str::to_owned)
            });
        let mut accepted = false;
        self.jobs
            .update(run_id, |job| {
                if job.state.terminal() {
                    return;
                }
                let result = job.result.get_or_insert_with(|| json!({}));
                if !result.is_object() {
                    *result = json!({});
                }
                result["artifacts"][id] = artifact.clone();
                let metadata = job.metadata.get_or_insert_with(|| json!({}));
                metadata["artifacts"][id] = artifact.clone();
                accepted = true;
            })
            .map_err(|error| error.to_string())?;
        if !accepted {
            if let Some(path) = artifact["path"].as_str() {
                let _ = fs::remove_file(path);
            }
            return Err("workflow run no longer accepts artifacts".into());
        }
        if let Some(path) =
            previous_path.filter(|path| Some(path.as_str()) != artifact["path"].as_str())
        {
            let _ = fs::remove_file(path);
        }
        Ok(artifact)
    }

    fn artifact_content(&self, run_id: &str, id: &str) -> Result<Value, &'static str> {
        let job = self
            .jobs
            .get(run_id)
            .map_err(|_| "workflow_store_unavailable")?
            .ok_or("workflow_run_not_found")?;
        let artifact = job
            .metadata
            .as_ref()
            .and_then(|metadata| metadata["artifacts"].get(id))
            .ok_or("workflow_artifact_not_found")?;
        let content = artifact["content"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| {
                artifact["path"]
                    .as_str()
                    .and_then(|path| {
                        let run_directory = self.run_directory.join(run_id).canonicalize().ok()?;
                        let path = Path::new(path).canonicalize().ok()?;
                        path.starts_with(run_directory).then_some(path)
                    })
                    .and_then(|path| fs::read_to_string(path).ok())
            })
            .ok_or("workflow_artifact_unavailable")?;
        Ok(json!({"artifact": {
            "id":id,
            "title":artifact["title"],
            "description":artifact["description"],
            "kind":artifact["kind"],
            "bytes":artifact["bytes"],
            "primary":artifact["primary"],
            "content":content,
        }}))
    }

    pub async fn call_jobs(
        &self,
        identity: &ConnectionIdentity,
        request: catalog::Request,
    ) -> Option<CallToolResult> {
        if !workflow_caller_allowed(native_exec::principal(identity), self.owner_principal()) {
            return Some(Self::error("unauthorized"));
        }
        if let catalog::Request::JobList(input) = &request {
            return Some(match self.jobs.list() {
                Ok(mut jobs) => {
                    jobs.retain(|job| {
                        self.caller_owns_job(identity, job) && self.authorize_exec_job(job).is_ok()
                    });
                    if let Some(limit) = input.limit {
                        jobs.truncate(limit as usize);
                    }
                    CallToolResult::structured(json!({"jobs":jobs}))
                }
                Err(_) => Self::error("job_store_unavailable"),
            });
        }
        let (id, cancelling) = match &request {
            catalog::Request::JobGet(input) => (input.job_id.clone(), false),
            catalog::Request::JobCancel(input) => (input.job_id.clone(), true),
            _ => return None,
        };
        let job = match self.jobs.get(&id) {
            Ok(Some(job)) => job,
            Ok(None) => return Some(Self::error("job_not_found")),
            Err(_) => return Some(Self::error("job_store_unavailable")),
        };
        if !self.caller_owns_job(identity, &job) {
            return Some(Self::error("unauthorized"));
        }
        if let Err(error) = self.authorize_exec_job(&job) {
            return Some(CallToolResult::structured_error(json!(error)));
        }
        let response = self.jobs.call(identity, request).await;
        if cancelling
            && self
                .jobs
                .get(&id)
                .ok()
                .flatten()
                .is_some_and(|job| job.state == JobState::Cancelling)
        {
            self.abort(&id);
        }
        response
    }

    fn child_session_title(&self, id: &str, key: &str, args: &Value) -> String {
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
        let step = key.strip_prefix("step:").and_then(|key| {
            key.split_once('@')
                .map(|(path, _)| path.replace('#', " · #"))
        });
        let phase = step.as_deref().or_else(|| {
            job.as_ref()
                .and_then(|job| job.metadata.as_ref())
                .and_then(|metadata| metadata["events"].as_array())
                .and_then(|events| events.iter().rev().find(|event| event["kind"] == "phase"))
                .and_then(|event| event["value"].as_str())
        });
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
        JobRegistry::open_with_queued(Self::workflow_jobs_path(database), |job| {
            signed_finding(job)
                || job
                    .metadata
                    .as_ref()
                    .is_some_and(|metadata| metadata["native_exec_protocol"] == 1 || metadata["source"].is_string())
        })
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
            synchronous_test_gate: None,
            #[cfg(test)]
            immediate_test_write: None,
            #[cfg(test)]
            immediate_test_before_dispatch: None,
            #[cfg(test)]
            browser_test_call: None,
            resource_transport: None,
            native_exec: None,
            run_directory: database.with_extension("workflow-runs"),
            #[cfg(target_os = "linux")]
            isolated_repair: coderabbit::OwnerRepair::configured()?.map(Arc::new),
        })
    }

    pub fn with_host(mut self, host: WorkflowHost) -> Self {
        self.host = Some(Arc::new(host));
        self
    }

    /// Trusted launch-profile configuration; workflow source cannot enable this capability.
    pub fn with_native_exec(mut self, executor: Arc<NativeExec>) -> Self {
        self.native_exec = Some(executor);
        self
    }

    fn owner_identity(&self) -> Option<&ConnectionIdentity> {
        self.host.as_ref().map(|host| &host.identity).or_else(|| {
            self.native_exec
                .as_ref()
                .map(|executor| executor.identity())
        })
    }

    fn owner_instance(&self) -> Option<&str> {
        self.host
            .as_ref()
            .map(|host| host.instance_ref.as_str())
            .or_else(|| {
                self.native_exec
                    .as_ref()
                    .map(|executor| executor.instance_ref())
            })
    }

    fn owner_principal(&self) -> Option<&str> {
        self.owner_identity().and_then(native_exec::principal)
    }

    fn caller_owns_job(&self, identity: &ConnectionIdentity, job: &JobRecord) -> bool {
        // Legacy workflows share owner-authorized status/cancellation across
        // profiles. Only native-enabled runs also require their exact executor.
        workflow_job_access_allowed(
            native_exec::principal(identity),
            self.owner_principal(),
            job.metadata
                .as_ref()
                .and_then(|metadata| metadata["owner_principal"].as_str()),
            job.metadata
                .as_ref()
                .is_some_and(|metadata| metadata["native_exec_policy"].is_string()),
            self.owns_job(job),
        )
    }

    fn authorize_run_access(&self, identity: &ConnectionIdentity, id: &str) -> Result<(), CallToolResult> {
        let job = self.jobs.get(id)
            .map_err(|_| Self::error("workflow_store_unavailable"))?
            .ok_or_else(|| Self::error("workflow_run_not_found"))?;
        if !self.caller_owns_job(identity, &job) {
            return Err(Self::error("unauthorized"));
        }
        self.authorize_exec_job(&job)
            .map_err(|error| CallToolResult::structured_error(json!(error)))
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
            Some(owner) => self.owner_instance() == Some(owner),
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
            synchronous_test_gate: self.synchronous_test_gate.clone(),
            #[cfg(test)]
            immediate_test_write: self.immediate_test_write.clone(),
            #[cfg(test)]
            immediate_test_before_dispatch: self.immediate_test_before_dispatch.clone(),
            #[cfg(test)]
            browser_test_call: self.browser_test_call.clone(),
            resource_transport: self.resource_transport.clone(),
            native_exec: self.native_exec.clone(),
            run_directory: self.run_directory.clone(),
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
        self.start_run_with_limit(name, source, args, None, None)
    }

    #[cfg(test)]
    fn start_run_with_limit(
        &self,
        name: String,
        source: String,
        args: Value,
        cpu_limit: Option<u64>,
        leader: Option<Value>,
    ) -> Result<JobRecord, &'static str> {
        self.admit_workflow_run_with_leader(name, source, args, cpu_limit, None, None, leader)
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
        &self, selected: WorkflowDefinition, args: Value, cpu_limit: Option<u64>, manual_key: Option<String>,
    ) -> Result<JobRecord, &'static str> {
        self.workflows.admit_selected(selected, None, |selected| {
            self.start_run_with_request_key(selected.name, selected.source, args, cpu_limit, manual_key)
        })?.ok_or("workflow_automation_disabled")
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
        self.admit_workflow_run_with_leader(name, source, args, cpu_limit, manual_key, cron, None)
    }

    fn admit_workflow_run_with_leader(
        &self, name: String, source: String, args: Value, cpu_limit: Option<u64>,
        manual_key: Option<String>, cron: Option<&CronOccurrence>, leader: Option<Value>,
    ) -> Result<JobRecord, &'static str> {
        let (args, manual_key) = crate::application::claude_web_parent::limit_handoff::ingress(&name, args, manual_key)?;
        if manual_key.as_ref().is_some_and(|key| key.is_empty() || key.len() > 200) { return Err("workflow_request_key_invalid"); }
        let args_key = format!(
            "{}{}{}",
            digest(args.to_string().as_bytes()),
            cpu_limit.map(|n| format!(":cpu:{n}")).unwrap_or_default(),
            leader
                .as_ref()
                .map(|leader| format!(":leader:{}", digest(leader.to_string().as_bytes())))
                .unwrap_or_default()
        );
        let lifetime = self.workflows.read().map_err(|_| "workflow_store_unavailable")?
            .deleted_workflow_revisions.get(&name).copied();
        let default_key = |args: &str| match lifetime {
            Some(deleted) => format!("{name}:lifetime:{deleted}:default:{args}"),
            None => format!("{name}:default:{args}"),
        };
        let derived_key = cron.map_or_else(
            || default_key(&args_key),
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
            let current_lifetime = |job: &&JobRecord| lifetime.is_none_or(|deleted| {
                job.metadata.as_ref().is_some_and(|metadata| {
                    metadata["definition_lifetime"].as_u64() == Some(deleted)
                        || metadata["definition_revision"].as_u64().is_some_and(|revision| revision > deleted)
                })
            });
            let current_jobs = jobs.iter().filter(current_lifetime);
            if let Some(job) = current_jobs.clone()
                .find(|job| job.kind == "workflow" && job.request_key == request_key)
            {
                return Ok(job.clone());
            }
            let legacy_raw_key = format!("{name}:{args_key}");
            let legacy_manual = current_jobs.clone().filter(|job| {
                job.kind == "workflow" && !job.metadata.as_ref().is_some_and(|metadata| {
                    metadata["cron_automation_revision"].is_u64()
                })
            });
            if let Some(job) = legacy_manual.clone().find(|job| job.request_key == legacy_raw_key) {
                return Ok(job.clone());
            }
            if cpu_limit.is_none() && leader.is_none() {
                let normalized_key = default_key(&normalized_digest);
                let legacy_normalized_key = format!("{name}:{normalized_digest}");
                if let Some(job) = current_jobs.clone().find(|job| job.kind == "workflow" && job.request_key == normalized_key)
                    .or_else(|| legacy_manual.clone().find(|job| job.request_key == legacy_normalized_key))
                {
                    return Ok(job.clone());
                }
            }
        }
        // Admission and its exact compiled source are one durable write. A
        // Queued run has not claimed a guest step and can safely be recovered.
        let mut metadata = json!({
            "args": args,
            "source": source,
            "workflow": name,
            "workflow_name": name,
            "definition_revision": definition_revision,
            "definition_lifetime": lifetime,
            "stable_ask_keys": true,
            "requested_cpu_limit_ms": cpu_limit,
            "cpu_limit_ms": cpu_limit,
            "cpu_ms": 0
        });
        if let Some(leader) = leader_from_run(leader.as_ref(), &source)? {
            metadata["leader"] = leader;
        }
        if let Some(cron) = cron {
            metadata["cron_automation_revision"] = json!(cron.automation_revision);
        }
        if let Some(instance) = self.owner_instance() {
            metadata["owner_instance_id"] = json!(instance);
        }
        if let Some(principal) = self.owner_principal() {
            metadata["owner_principal"] = json!(principal);
        }
        if let Some(executor) = &self.native_exec {
            metadata["native_exec_policy"] = json!(executor.policy_generation());
            metadata["stable_exec_order"] = json!(true);
            metadata["native_exec_protocol"] = json!(1);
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
                !crate::application::claude_web_parent::limit_handoff::same_input(&name, &existing["args"], &metadata["args"]) || requested != &metadata["requested_cpu_limit_ms"] || existing["leader"] != metadata["leader"]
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
                if workflow.name != "coderabbit-fix"
                    && let Some(run) = self.workflows.admit_selected(workflow, Some(event), |selected| {
                        self.start_run_with_request_key(selected.name, selected.source, event.clone(), None, None)
                    })?
                {
                    runs.push(run);
                }
                Ok(runs)
            })
    }

    #[cfg(test)]
    async fn resume_run(
        &self,
        id: &str,
        source_mode: catalog::WorkflowResumeSource,
        rerun: &[String],
    ) -> Result<JobRecord, &'static str> {
        self.resume_run_with_resolution(id, source_mode, rerun, None, None).await
    }

    async fn resume_run_with_resolution(
        &self,
        id: &str,
        source_mode: catalog::WorkflowResumeSource,
        rerun: &[String],
        resolution: Option<&catalog::WorkflowExternalResolution>,
        principal: Option<&str>,
    ) -> Result<JobRecord, &'static str> {
        let job = self
            .jobs
            .get(id)
            .map_err(|_| "workflow_store_unavailable")?
            .ok_or("workflow_run_not_found")?;
        if !(matches!(job.state, JobState::Failed | JobState::Cancelled)
            || job.state == JobState::Completed && !rerun.is_empty())
        {
            return Err("workflow_run_not_resumable");
        }
        let snapshot = job.metadata.as_ref().ok_or("workflow_snapshot_missing")?;
        let old: Journal = serde_json::from_value(snapshot["journal"].clone())
            .map_err(|_| "workflow_snapshot_invalid")?;
        let mut reconciled = old.clone();
        if let Some(resolution) = resolution {
            if job.state != JobState::Failed
                || source_mode != catalog::WorkflowResumeSource::Same
                || !rerun.is_empty()
                || principal.is_none()
                || job.error.as_deref() != Some(UNCONFIRMED_EXTERNAL_EFFECT)
            {
                return Err("workflow_reconciliation_mismatch");
            }
            confirm_external_result(&mut reconciled, &snapshot["external_reconciliation"], resolution)?;
        }
        if unresolved_immediate_effect(&job, &reconciled) {
            return Err("workflow_resume_requires_reconciliation");
        }
        let (source, source_changed) = match source_mode {
            catalog::WorkflowResumeSource::Same => (
                snapshot["source"]
                    .as_str()
                    .ok_or("workflow_snapshot_invalid")?
                    .to_owned(),
                false,
            ),
            catalog::WorkflowResumeSource::Latest => {
                let name = job
                    .metadata
                    .as_ref()
                    .and_then(|metadata| metadata["workflow_name"].as_str())
                    .ok_or("workflow_snapshot_invalid")?;
                let definition = self
                    .workflows
                    .get(name)
                    .map_err(|_| "workflow_store_unavailable")?
                    .ok_or("workflow_not_found")?;
                let blocks = self
                    .blocks
                    .list()
                    .map_err(|_| "workflow_store_unavailable")?;
                let source = compile_workflow(&compose_source(&blocks, &definition.source))
                    .map_err(|_| "workflow_compile_failed")?;
                (source, true)
            }
        };
        let kept = native_resume_journal(
            &reconciled,
            native_exec::has_exec_work(&job) || resolution.is_some()
                || snapshot["external_reconciled"] == true,
            source_changed, rerun,
        )?;
        // A confirmed process receipt with missing result files is not a
        // replayable completion. Refuse resume before reopening this run.
        self.validate_resume_outputs(&job)?;
        let dropped: Vec<String> = old
            .keys()
            .filter(|key| !kept.contains_key(*key))
            .cloned()
            .collect();
        if dropped
            .iter()
            .any(|key| snapshot["dispatch"][key]["stage"] == "reconcile")
        {
            return Err("workflow_resume_requires_reconciliation");
        }
        if self.host.is_none()
            && dropped
                .iter()
                .any(|key| snapshot["dispatch"][key]["session_ref"].is_string())
        {
            return Err("workflow_resume_child_unreachable");
        }
        if let Some(host) = &self.host {
            for key in &dropped {
                let dispatch = &snapshot["dispatch"][key];
                let Some(session_ref) = dispatch["session_ref"].as_str() else {
                    continue;
                };
                let port = if dispatch["remote"] == true {
                    FLEET.get().cloned()
                } else {
                    Some(host.reads.get().unwrap_or(&host.deliver).clone())
                };
                if let Some(port) = port {
                    let stopped = port
                        .call(
                            &host.identity,
                            catalog::Request::Stop(catalog::Stop::Stop {
                                session_ref: session_ref.to_owned(),
                                request_key: format!("wf-resume:{id}:{key}"),
                                expected_delivery_key: None,
                            }),
                        )
                        .await;
                    let confirmed = stopped.as_ref().is_some_and(|result| {
                        if result.is_error == Some(true) {
                            return false;
                        }
                        result.structured_content.as_ref().is_some_and(|content| {
                            content["outcome"] == "confirmed"
                                || content["native_interrupt"] == "acknowledged"
                                || content["terminal"] == true
                        })
                    });
                    if !confirmed && dispatch["terminal_turn"] != true {
                        return Err("workflow_resume_stop_unconfirmed");
                    }
                }
            }
        }
        let from_state = job.state.clone();
        let kept_count = kept.len();
        let dropped_count = dropped.len();
        let mut changed = false;
        let reopened = self
            .jobs
            .reopen(id, |current| {
                if current != &job {
                    return;
                }
                let job = current;
                changed = true;
                let mut next = job.metadata.clone().unwrap_or_else(|| json!({}));
                let receipts = serde_json::from_value::<Journal>(next["immediate_confirmed_receipts"].clone()).unwrap_or_default();
                next["immediate_confirmed_receipts"] = json!(immediate_receipts::merge_confirmed(&immediate_effect_intents(job), &receipts, &reconciled));
                next["source"] = json!(source);
                next["journal"] = json!(kept);
                next["pending"] = json!([]);
                next["resume_intent"] = json!(true);
                for key in &dropped {
                    if snapshot["dispatch"][key].is_object() {
                        let generation = next["generations"][key].as_u64().unwrap_or(0) + 1;
                        next["generations"][key] = json!(generation);
                    }
                }
                if let Some(dispatch) = next["dispatch"].as_object_mut() {
                    dispatch.retain(|key, _| !dropped.contains(key));
                }
                let metadata = job.metadata.get_or_insert_with(|| json!({}));
                if let Some(resolution) = resolution {
                    metadata["journal"] = json!(kept);
                    metadata["external_reconciled"] = json!(true);
                    metadata["external_reconciliation"] = json!([]);
                    if !metadata["events"].is_array() { metadata["events"] = json!([]); }
                    metadata["events"].as_array_mut().expect("events is an array").push(json!({
                        "kind": "external_reconciliation",
                        "key": resolution.key, "revision": resolution.revision,
                        "call_hash": resolution.call_hash, "principal": principal,
                        "evidence": resolution.evidence,
                        "value_hash": native_exec::options_hash(&resolution.value),
                    }));
                    next["external_reconciled"] = json!(true);
                    next["external_reconciliation"] = json!([]);
                    next["events"] = metadata["events"].clone();
                }
                metadata["immediate_confirmed_receipts"] = next["immediate_confirmed_receipts"].clone();
                job.result = Some(next);
                job.state = JobState::Waiting;
                job.error = None;
                job.status_message = Some("workflow resumed".into());
                if !metadata["events"].is_array() {
                    metadata["events"] = json!([]);
                }
                metadata["events"]
                    .as_array_mut()
                    .expect("events is an array")
                    .push(json!({"kind":"resume", "from_state":from_state, "kept":kept_count, "dropped":dropped_count}));
            })
            .map_err(|_| "workflow_store_unavailable")?
            .ok_or("workflow_run_not_found")?;
        if !changed || reopened.state != JobState::Waiting
            || reopened
                .result
                .as_ref()
                .is_none_or(|result| result["resume_intent"] != true)
        {
            return Err("workflow_run_changed");
        }
        self.tick();
        self.jobs
            .get(id)
            .map_err(|_| "workflow_store_unavailable")?
            .ok_or("workflow_run_not_found")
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
            .filter(|job| holds_model_slots(&job.state))
            .filter_map(|job| job.result.as_ref()?.get("dispatch")?.as_object())
            .flat_map(|dispatch| dispatch.values())
        {
            if let Ok(key) = serde_json::from_value::<SlotKey>(dispatch["slot"].clone()) {
                *occupied.entry(key).or_default() += 1;
            }
        }
        for job in jobs.iter().filter(|job| self.owns_job(job)) {
            let recovered;
            let job = if job.state == JobState::Running && !signed_finding(job) {
                match self.jobs.recover_unowned_running(&job.id) {
                    Ok(Some(record)) => { recovered = record; &recovered }
                    _ => continue,
                }
            } else {
                job
            };
            if signed_finding(job) && !job.state.terminal() {
                self.tick_finding(job, &jobs);
                continue;
            }
            if job.state == JobState::Cancelling {
                self.cancel(&job.id);
                continue;
            }
            if job.state == JobState::Queued {
                if let Some(source) = job.metadata.as_ref().and_then(|meta| meta["source"].as_str()) {
                    // spawn_advance durably claims the record before effects;
                    // concurrent ticks and repeated Run calls share that claim.
                    self.spawn_advance(job.id.clone(), source.to_owned(), Journal::new());
                } else {
                    let _ = self.jobs.update(&job.id, |job| {
                        if job.state == JobState::Queued {
                            job.state = JobState::Failed;
                            job.error = Some("workflow_snapshot_missing".into());
                        }
                    });
                }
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
            if result["resume_intent"] == true || journal_has_unconfirmed_effect(&journal) {
                self.spawn_advance(job.id.clone(), source.to_owned(), journal);
                continue;
            }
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
            // A due timer is a settled sibling, even if an exec is waiting for
            // capacity. Commit it before the admission-only replay can occur.
            if result["due_at"].as_u64().is_some_and(|due| due <= unix_ms()) {
                let mut next = journal;
                let mut due_calls: Vec<_> = pending.iter().filter(|call| {
                    (call.kind == "sleep" || (call.kind == "wait" && call.args["kind"] == "timer"))
                        && result["timer_deadlines"][&call.key].as_u64().is_none_or(|due| due <= unix_ms())
                }).collect();
                // If multiple timers expire between ticks, settle the earliest
                // deadline first rather than arbitrarily picking source order.
                due_calls.sort_by_key(|call| result["timer_deadlines"][&call.key].as_u64().unwrap_or(u64::MAX));
                for call in due_calls {
                    stamp_journal(&mut next, call, JournalValue::Ok {
                        ok: true, value: Value::Null, rev: 0, issued_rev: 0,
                    });
                }
                self.spawn_advance(job.id.clone(), source.to_owned(), next);
                continue;
            }
            let retry_native_admission = match self.drive_exec_calls(&job.id, source, &pending) {
                native_exec::ExecTick::Answered => continue,
                native_exec::ExecTick::RetryAdmission => true,
                native_exec::ExecTick::Idle => false,
            };
            // An immediate completion may have been committed immediately before
            // a crash. Its continuation must resume from that saved settlement,
            // even when it did not involve an external wait or process.
            if pending.is_empty()
                || pending.iter().any(|call| journal.contains_key(&call.key))
            {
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
                        && let Ok(mut current) =
                            serde_json::from_value::<Journal>(result["journal"].clone())
                        && !current.contains_key(&call.key)
                    {
                        stamp_journal(
                            &mut current,
                            call,
                            JournalValue::Err {
                                ok: false,
                                error: error.into(),
                                rev: 0,
                                issued_rev: 0,
                            },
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
                if call.args["harness"].as_str().is_some_and(|id| crate::adapters::profiles::profile(id).tool_loop)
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
                            application.finish_host_operation(&inflight_key);
                        });
                    }
                }
            }
            for call in pending.iter().filter(|call| {
                call.kind == "agent.ask" && result["dispatch"][&call.key]["question"].is_object()
            }) {
                self.drive_question(&job.id, call, &result["dispatch"][&call.key]);
            }
            let due_at = result["due_at"].as_u64();
            if due_at.is_some_and(|due| due <= unix_ms()) {
                let mut next = journal;
                for call in pending.iter().filter(|call| {
                    call.kind == "sleep" || (call.kind == "wait" && call.args["kind"] == "timer")
                }) {
                    stamp_journal(
                        &mut next,
                        call,
                        JournalValue::Ok {
                            ok: true,
                            value: Value::Null,
                            rev: 0,
                            issued_rev: 0,
                        },
                    );
                }
                self.spawn_advance(job.id.clone(), source.to_owned(), next);
            }
            // Admission-only replay must not preempt another ready scheduler,
            // but neither may a queued model request starve an available
            // native slot. Both schedulers have now had their turn.
            if retry_native_admission {
                self.retry_exec_admission(&job.id);
            }
        }
    }

    fn tick_cron_automations(&self) {
        self.tick_cron_automations_at(unix_ms());
    }

    fn tick_cron_automations_at(&self, now: u64) {
        if self.host.is_none() { return; }
        let due = match self.workflows.claim_due_cron(now) {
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
                                let Some(pending_call) = result["pending"]
                                    .as_array()
                                    .and_then(|calls| {
                                        calls.iter().find(|entry| entry["key"] == call_key)
                                    })
                                    .and_then(|entry| {
                                        serde_json::from_value::<PendingCall>(entry.clone()).ok()
                                    })
                                else {
                                    return;
                                };
                                stamp_journal(
                                    &mut journal,
                                    &pending_call,
                                    JournalValue::Ok {
                                        ok: true,
                                        value: value.clone(),
                                        rev: 0,
                                        issued_rev: 0,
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
        let persisted = self.jobs.claim_workflow(&id, |job| {
            let Some(result) = job.result.as_ref() else {
                return false;
            };
            if job.state != JobState::Waiting
                || !result["pending"]
                    .as_array()
                    .is_some_and(|pending| pending.iter().any(|entry| entry["key"] == key))
                || result["dispatch"][&key]["native_session_id"] != dispatch["native_session_id"]
                || result["dispatch"][&key]["session_ref"] != dispatch["session_ref"]
            {
                return false;
            }
            let Ok(mut current) = serde_json::from_value::<Journal>(result["journal"].clone())
            else {
                return false;
            };
            if current.contains_key(&key) {
                return false;
            }
            let Some(call) = result["pending"]
                .as_array()
                .and_then(|pending| pending.iter().find(|entry| entry["key"] == key))
                .and_then(|entry| serde_json::from_value::<PendingCall>(entry.clone()).ok())
            else {
                return false;
            };
            stamp_journal(&mut current, &call, answer);
            if job
                .metadata
                .as_ref()
                .is_some_and(|metadata| metadata["stable_exec_order"] == true)
            {
                sequence_journal(&mut current);
            }
            // The chosen completion order must survive before guest continuations
            // can allocate their next step identities.
            if let Some(result) = job.result.as_mut() {
                result["journal"] = json!(current);
                if let Some(cursor) = &cursor {
                    result["dispatch"][&key]["last_message_id"] = json!(cursor);
                }
                if let Some(metadata) = &mut job.metadata {
                    metadata["journal"] = result["journal"].clone();
                    metadata["dispatch"] = result["dispatch"].clone();
                }
            }
            claimed_journal = Some(current);
            job.status_message = Some("workflow running".into());
            true
        });
        let Some(journal) = claimed_journal.filter(|_| matches!(persisted, Ok(true))) else {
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
        let result = self.jobs.claim_workflow(&id, |job| {
            if matches!(
                job.state,
                JobState::Queued | JobState::Waiting | JobState::Interrupted
            ) {
                if let Some(result) = &job.result
                    && let Ok(mut stored) =
                        serde_json::from_value::<Journal>(result["journal"].clone())
                {
                    let pending: Vec<PendingCall> =
                        serde_json::from_value(result["pending"].clone()).unwrap_or_default();
                    for call in pending {
                        if !stored.contains_key(&call.key)
                            && let Some(value) = journal.get(&call.key).cloned()
                        {
                            stamp_journal(&mut stored, &call, value);
                        }
                    }
                    journal = stored;
                }
                if let Some(result) = job.result.as_mut() {
                    result["resume_intent"] = json!(false);
                }
                if job
                    .metadata
                    .as_ref()
                    .is_some_and(|metadata| metadata["stable_exec_order"] == true)
                {
                    sequence_journal(&mut journal);
                }
                // Every claim retains a replayable snapshot, including the
                // first claim of a workflow without native execution enabled.
                let result = job.result.get_or_insert_with(|| {
                    json!({"source": source, "pending": [], "dispatch": {}})
                });
                result["journal"] = json!(journal);
                job.status_message = Some("workflow running".into());
                return true;
            }
            false
        });
        if !matches!(result, Ok(true)) {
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
        // Native termination is independent of an outstanding AI create or
        // poll. Send its stop request before waiting for those host operations.
        if !self.cancel_exec_calls(&job) {
            return;
        }
        let job = {
            let inflight = self.inflight.lock().expect("workflow dispatch state is not poisoned");
            if inflight.keys().any(|key| key.starts_with(&format!("{id}:immediate:"))) {
                return;
            }
            let Some(job) = self.jobs.get(id).ok().flatten() else { return; };
            if job.state == JobState::Cancelling && immediate_requires_reconciliation(&job) {
                match self.jobs.update(id, |job| {
                    if job.state == JobState::Cancelling {
                        mark_immediate_reconciliation(job);
                    }
                }) {
                    Ok(Some(job)) => job,
                    _ => return,
                }
            } else {
                job
            }
        };
        if job
            .metadata
            .as_ref()
            .is_some_and(|metadata| metadata.get("native_finalization").is_some())
            && !finalization_drains_ai(&job)
        {
            let mut finalized = false;
            let saved = self.jobs.update(id, |job| {
                // A concurrent explicit STOP removes this intent. In that case
                // continue through the existing AI-session cancellation path.
                if job.state == JobState::Cancelling
                    && job
                        .metadata
                        .as_ref()
                        .is_some_and(|metadata| metadata.get("native_finalization").is_some())
                    && !finalization_drains_ai(job)
                    && !immediate_requires_reconciliation(job)
                {
                    native_exec::finish_cancellation(job);
                    finalized = true;
                }
            });
            if saved.is_err() || finalized {
                return;
            }
        }
        let inflight = self
            .inflight
            .lock()
            .expect("workflow dispatch state is not poisoned");
        if inflight
            .keys()
            .any(|key| key.starts_with(&format!("{id}:")))
        {
            return;
        }
        // A create may have settled while native termination was checked.
        // Snapshot its latest durable identity under the existing inflight gate.
        let Some(job) = self.jobs.get(id).ok().flatten() else {
            return;
        };
        let cancel_sessions = job
            .metadata
            .as_ref()
            .and_then(|metadata| metadata["events"].as_array())
            .into_iter()
            .flatten()
            .filter_map(|event| {
                (event["kind"] == "cancel").then(|| {
                    Some((
                        event["key"].as_str()?.to_owned(),
                        event["session_ref"].as_str()?.to_owned(),
                    ))
                })?
            })
            .collect::<BTreeMap<_, _>>();
        let drain_ai = finalization_drains_ai(&job);
        let children: Vec<(String, Option<String>, bool, Option<catalog::Create>, Option<String>)> = job
            .result
            .as_ref()
            .and_then(|result| {
                result["pending"].as_array().map(|pending| {
                    pending
                        .iter()
                        .filter_map(|call| {
                            let key = call["key"].as_str()?;
                            // A settled successful ask is not an active child
                            // of an automatic reconciliation failure.
                            if drain_ai && call["kind"] == "agent.ask"
                                && result["journal"].get(key)
                                    .and_then(|value| serde_json::from_value::<JournalValue>(value.clone()).ok())
                                    .is_some_and(|answer| answer.is_ok())
                            {
                                return None;
                            }
                            let dispatch = &result["dispatch"][key];
                            let session = dispatch["session_ref"]
                                .as_str()
                                .map(str::to_owned)
                                .or_else(|| cancel_sessions.get(key).cloned());
                            let create =
                                serde_json::from_value(dispatch["create_request"].clone()).ok();
                            if session.is_none() && create.is_none() {
                                return None;
                            }
                            let expected_delivery_key = drain_ai.then(|| {
                                dispatch["idle_delivery_key"].as_str()
                                    .or_else(|| dispatch["delivery_key"].as_str())
                                    .map(str::to_owned)
                                    .unwrap_or_else(|| {
                                        let generation = result["generations"][key].as_u64().unwrap_or(0);
                                        format!("{id}:{key}:g{generation}")
                                    })
                            });
                            Some((
                                key.to_owned(),
                                session,
                                dispatch["remote"] == json!(true),
                                create,
                                expected_delivery_key,
                            ))
                        })
                        .collect()
                })
            })
            .unwrap_or_default();
        if children.is_empty() {
            let _ = self.jobs.update(id, |job| {
                if job.state == JobState::Cancelling && immediate_requires_reconciliation(job) {
                    mark_immediate_reconciliation(job);
                }
                native_exec::finish_cancellation(job);
            });
            return;
        }
        drop(inflight);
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
            let mut reconciled = true;
            for (key, mut session, remote, create, expected_delivery_key) in children {
                if session.is_none() {
                    let Some(request) = create else {
                        continue;
                    };
                    let port = if remote {
                        FLEET.get().cloned()
                    } else {
                        application
                            .host
                            .as_ref()
                            .map(|host| Arc::clone(&host.create))
                    };
                    let Some(port) = port else {
                        reconciled = false;
                        continue;
                    };
                    let Some(host) = application.host.as_ref() else {
                        reconciled = false;
                        continue;
                    };
                    let mut request = request;
                    if let catalog::Create::Named { recover_only, .. } = &mut request {
                        *recover_only = true;
                    }
                    let Some(result) = port
                        .call(&host.identity, catalog::Request::Create(request))
                        .await
                    else {
                        reconciled = false;
                        continue;
                    };
                    let mut content = result.structured_content.unwrap_or(Value::Null);
                    if session_ref_from_create_content(&content).is_none()
                        && let Some(task_id) = content["_herder_create_task"].as_str()
                        && !remote
                        && let Some(resolver) = &host.create_resolver
                        && let Some(resolved) = resolver.resolve_create(task_id).await
                    {
                        content = resolved.structured_content.unwrap_or(Value::Null);
                    }
                    if let Some((created, _)) = session_ref_from_create_content(&content) {
                        let mut recorded = false;
                        let persisted = application.jobs.update(&id, |job| {
                            if job.state == JobState::Cancelling
                                && let Some(result) = job.result.as_mut()
                            {
                                result["dispatch"][&key]["session_ref"] = json!(created);
                                recorded = true;
                            }
                        });
                        if !recorded || !matches!(persisted, Ok(Some(_))) {
                            reconciled = false;
                            continue;
                        }
                        session = Some(created);
                    } else if content["code"] == "create_not_sent" {
                        continue;
                    } else {
                        // This is a replay of an admitted create; its immediate error cannot
                        // prove that the original attempt had no effect.
                        reconciled = false;
                        continue;
                    }
                }
                let session = session.expect("reconciled create has a session");
                let mut started = false;
                let mut already_confirmed = false;
                let persisted = application.jobs.update(&id, |job| {
                    if job.state != JobState::Cancelling { return; }
                    let metadata = job.metadata.get_or_insert_with(|| json!({}));
                    if !metadata["events"].is_array() { metadata["events"] = json!([]); }
                    let events = metadata["events"].as_array_mut().expect("events is an array");
                    if let Some(event) = events.iter_mut().find(|event| event["kind"] == "cancel" && event["key"] == key) {
                        if event["session_ref"] != session { return; }
                        if event["outcome"] == "confirmed" {
                            already_confirmed = true;
                            return;
                        }
                        event["outcome"] = json!("started");
                    } else {
                        events.push(json!({"kind":"cancel", "key":key, "session_ref":session, "outcome":"started"}));
                    }
                    started = true;
                });
                // A failed load, missing job, rejected transition or failed
                // publication is not an acknowledgement from the child.
                if !matches!(persisted, Ok(Some(_))) || (!started && !already_confirmed) {
                    reconciled = false;
                    continue;
                }
                if already_confirmed {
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
                            expected_delivery_key,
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
                        .map(|content| {
                            if content["hold"] == "active"
                                && matches!(
                                    content["native_interrupt"].as_str(),
                                    Some(
                                        "acknowledged"
                                            | "not_sent"
                                            | "not_attempted_no_known_handoff"
                                    )
                                )
                            {
                                "confirmed"
                            } else {
                                content["outcome"].as_str().unwrap_or("accepted")
                            }
                        })
                        .unwrap_or("accepted")
                        .to_owned(),
                    Some(_) => "failed".to_owned(),
                    None => "unavailable".to_owned(),
                };
                if outcome != "confirmed" {
                    reconciled = false;
                }
                let mut recorded = false;
                let persisted = application.jobs.update(&id, |job| {
                    if job.state == JobState::Cancelling
                        && let Some(events) = job
                            .metadata
                            .as_mut()
                            .and_then(|metadata| metadata["events"].as_array_mut())
                        && let Some(event) = events.iter_mut().find(|event| {
                            event["kind"] == "cancel" && event["key"] == key
                                && event["session_ref"] == session
                        })
                    {
                        event["outcome"] = json!(outcome);
                        recorded = true;
                    }
                });
                if !recorded || !matches!(persisted, Ok(Some(_))) {
                    reconciled = false;
                }
            }
            let _ = application.jobs.update(&id, |job| {
                if reconciled {
                    if job.state == JobState::Cancelling && immediate_requires_reconciliation(job) {
                        mark_immediate_reconciliation(job);
                    }
                    native_exec::finish_cancellation(job);
                }
            });
            application
                .inflight
                .lock()
                .expect("workflow dispatch state is not poisoned")
                .remove(&claim);
        });
    }

    async fn claim_immediate_effect(&self, id: &str, key: &str, snapshot: &Value) -> ImmediateStart {
        let claim_key = format!("{id}:immediate:{key}");
        let replayable_state_write = snapshot["pending"].as_array().is_some_and(|pending| {
            pending.iter().any(|call| call["key"] == key && matches!(call["kind"].as_str(), Some("state.set" | "state.delete")))
        });
        // This claim belongs only to this invocation, before execute_immediate.
        // It is never reconstructed from a durable intent after process loss.
        let mut pre_dispatch_claim = None;
        loop {
            let decision = {
                let mut inflight = self.inflight.lock().expect("workflow dispatch state is not poisoned");
                let busy = inflight.contains_key(&claim_key) && pre_dispatch_claim.is_none();
                let mut decision = ImmediateAdmissionDecision::Stopped;
                let mut admitted = false;
                let saved = self.jobs.update(id, |job| {
                    let intent = job.result.as_ref().is_some_and(|result| {
                        result["dispatch"][key]["immediate_intent"] == true
                    });
                    decision = immediate_admission_decision(&job.state, busy,
                        intent && pre_dispatch_claim.is_none() && !replayable_state_write);
                    if decision == ImmediateAdmissionDecision::Dispatch {
                        #[cfg(test)]
                        if self.immediate_test_write.as_ref().is_some_and(|write| !write()) { return; }
                        let stable_exec_order = job.metadata.as_ref()
                            .is_some_and(|metadata| metadata["stable_exec_order"] == true);
                        let Some(result) = immediate_intent_snapshot(job.result.as_ref(), snapshot, key, stable_exec_order) else {
                            decision = ImmediateAdmissionDecision::Unconfirmed;
                            return;
                        };
                        job.result = Some(result);
                        let intents = immediate_effect_intents(job);
                        if !intents.is_empty() {
                            job.metadata.get_or_insert_with(|| json!({}))["immediate_effect_intents"] = json!(intents);
                        }
                        inflight.insert(claim_key.clone(), id.to_owned());
                        admitted = true;
                    }
                });
                if admitted && pre_dispatch_claim.is_none() {
                    pre_dispatch_claim = Some(ImmediateEffectClaim {
                        inflight: Arc::clone(&self.inflight), key: claim_key.clone(),
                    });
                }
                match saved {
                    Ok(_) if decision == ImmediateAdmissionDecision::Dispatch && !admitted => None,
                    Ok(_) => Some(decision),
                    Err(_) => None,
                }
            };
            match decision {
                Some(ImmediateAdmissionDecision::Dispatch) => return ImmediateStart::Claimed(
                    pre_dispatch_claim.take().expect("admitted intent has a local claim")
                ),
                Some(ImmediateAdmissionDecision::Unconfirmed) => return ImmediateStart::Reconcile,
                Some(ImmediateAdmissionDecision::Stopped | ImmediateAdmissionDecision::Busy) => return ImmediateStart::NotAdmitted,
                None => tokio::time::sleep(Duration::from_millis(250)).await,
            }
        }
    }

    async fn persist_immediate_receipt(
        &self, id: &str, call: &PendingCall, answer: &JournalValue, events: &[Value],
    ) -> Option<Journal> {
        loop {
            #[cfg(test)]
            if self.immediate_test_write.as_ref().is_some_and(|write| !write()) {
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            }
            let mut stored = None;
            let saved = self.jobs.update(id, |job| {
                if !matches!(job.state, JobState::Running | JobState::Cancelling) { return; }
                let stable_exec_order = job.metadata.as_ref()
                    .is_some_and(|metadata| metadata["stable_exec_order"] == true);
                let Some(result) = job.result.as_mut() else { return; };
                let Some(journal) = immediate_receipt_journal(result, call, answer, stable_exec_order) else { return; };
                result["journal"] = json!(journal);
                let metadata = job.metadata.get_or_insert_with(|| json!({}));
                metadata["journal"] = json!(journal);
                let receipts = serde_json::from_value::<Journal>(metadata["immediate_confirmed_receipts"].clone()).unwrap_or_default();
                let intents = serde_json::from_value::<BTreeMap<String, String>>(metadata["immediate_effect_intents"].clone()).unwrap_or_default();
                metadata["immediate_confirmed_receipts"] = json!(immediate_receipts::merge_confirmed(&intents, &receipts, &journal));
                metadata["events"] = json!(event_merge::merge_events(metadata["events"].as_array().map_or(&[], Vec::as_slice), events));
                stored = Some(journal);
            });
            match saved {
                Ok(_) => return stored,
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
        let artifacts = self
            .jobs
            .get(id)
            .ok()
            .flatten()
            .and_then(|job| {
                job.result
                    .as_ref()
                    .and_then(|result| result.get("artifacts"))
                    .or_else(|| {
                        job.metadata
                            .as_ref()
                            .and_then(|metadata| metadata.get("artifacts"))
                    })
                    .cloned()
            })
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
            "artifacts": artifacts,
        });
        let stable_exec_order = self
            .jobs
            .get(id)
            .ok()
            .flatten()
            .and_then(|job| job.metadata)
            .is_some_and(|metadata| metadata["stable_exec_order"] == true);
        let result = match suspended {
            Some((pending, due_at)) => {
                let previous_pending: BTreeMap<String, u64> = self
                    .jobs
                    .get(id)
                    .ok()
                    .flatten()
                    .and_then(|job| job.result)
                    .and_then(|result| {
                        serde_json::from_value::<Vec<PendingCall>>(result["pending"].clone()).ok()
                    })
                    .unwrap_or_default()
                    .into_iter()
                    .map(|call| (call.key, call.issued_rev))
                    .collect();
                let pending: Vec<PendingCall> = pending
                    .iter()
                    .cloned()
                    .map(|mut call| {
                        if let Some(issued_rev) = previous_pending.get(&call.key) {
                            call.issued_rev = *issued_rev;
                        }
                        call
                    })
                    .collect();
                let previous = self.jobs.get(id).ok().flatten().and_then(|job| job.result);
                let timers = timer_deadlines(&pending, previous.as_ref(), due_at, unix_ms());
                let due_at = timers.values().copied().min();
                let pending: Vec<PendingCall> = pending
                    .iter()
                    .map(|call| {
                        if call.kind != "exec" {
                            return call.clone();
                        }
                        let hash = previous
                            .as_ref()
                            .and_then(|result| result["pending"].as_array())
                            .and_then(|calls| {
                                calls.iter().find(|saved| {
                                    saved["key"] == call.key && saved["kind"] == "exec"
                                })
                            })
                            .and_then(|saved| saved["args"]["optionsHash"].as_str())
                            .map(str::to_owned)
                            .unwrap_or_else(|| native_exec::options_hash(&call.args));
                        PendingCall {
                            key: call.key.clone(),
                            kind: call.kind.clone(),
                            args: json!({"optionsHash":hash}),
                            issued_rev: call.issued_rev,
                        }
                    })
                    .collect();
                if pending.iter().any(|call| call.kind == "exec") {
                    metadata["native_exec_protocol"] = json!(1);
                }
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
                    "timer_deadlines": timers,
                    "dispatch": dispatch,
                    "cpu_ms": cpu_ms,
                    "stable_exec_order": stable_exec_order,
                    "artifacts": artifacts,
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
        metadata: Value,
    ) -> bool {
        self.record_outcome(id, state, error, result, metadata, false)
    }

    // Only the host's durable journal barrier may request AI draining.
    fn record_outcome(
        &self,
        id: &str,
        state: JobState,
        error: Option<String>,
        result: Option<Value>,
        mut metadata: Value,
        drain_ai: bool,
    ) -> bool {
        #[cfg(test)]
        if state == JobState::Failed && self.immediate_test_write.as_ref().is_some_and(|write| !write()) {
            return false;
        }
        let advancing = state == JobState::Running;
        let mut recorded = false;
        let mut finalizing = false;
        let persisted = self.jobs.update(id, |job| {
            if matches!(job.state, JobState::Cancelling | JobState::Cancelled) {
                return;
            }
            metadata["events"] = json!(event_merge::merge_events(job.metadata.as_ref().and_then(|old| old["events"].as_array()).map_or(&[], Vec::as_slice), metadata["events"].as_array().map_or(&[], Vec::as_slice)));
            let immediate_intents = immediate_effect_intents(job);
            if !immediate_intents.is_empty() {
                metadata["immediate_effect_intents"] = json!(immediate_intents);
                immediate_receipts::retain_receipts(&mut metadata, job.metadata.as_ref().unwrap_or(&Value::Null), &immediate_intents);
            }
            for key in [
                "github",
                "worktree_identity",
                "repair_worker",
                "stable_ask_keys",
                "stable_exec_order",
                "owner_instance_id",
                "owner_principal",
                "native_exec_policy",
                "native_exec_protocol",
                "workflow",
                "definition_revision",
                "definition_lifetime",
                "cron_automation_revision",
                "requested_cpu_limit_ms",
                "workflow_name",
                "cpu_limit_ms",
                "cpu_ms",
                "external_reconciled",
                "leader",
                "question_seq",
            ] {
                if let Some(value) = job.metadata.as_ref().and_then(|old| old.get(key)) {
                    metadata[key] = value.clone();
                }
            }
            if drain_ai {
                // Retain the exact pre-effect call identity before cancellation
                // clears pending calls. This evidence is host-authored.
                metadata["external_reconciliation"] = external_reconciliation_bindings(
                    id, &metadata["journal"], job.result.as_ref()
                );
            }
            if matches!(state, JobState::Completed | JobState::Failed)
                && (native_exec::has_exec_work(job) || drain_ai)
            {
                metadata["native_finalization"] = json!(native_exec::NativeFinalization {
                    state,
                    error,
                    result,
                    drain_ai,
                });
                job.metadata = Some(metadata);
                job.state = JobState::Cancelling;
                job.status_message = Some(if drain_ai {
                    "workflow requires reconciliation; stopping remaining children".into()
                } else {
                    "workflow finishing; stopping remaining native processes".into()
                });
                finalizing = true;
                recorded = true;
                return;
            }
            job.status_message = Some(
                match state {
                    JobState::Completed => "workflow completed",
                    JobState::Failed => "workflow failed",
                    JobState::Running => "workflow running",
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
            job.metadata = Some(metadata);
            recorded = true;
        });
        if !advancing {
            self.aborts
                .lock()
                .expect("workflow abort state is not poisoned")
                .remove(id);
        }
        if persisted.is_ok() && finalizing {
            self.cancel(id);
        }
        persisted.is_ok() && recorded
    }

    #[cfg(test)]
    async fn advance(&self, id: String, source: String, journal: Journal) {
        self.advance_with_cursor(id, source, journal, None).await;
    }

    async fn execute_immediate(&self, run_id: &str, call: &PendingCall) -> Result<Value, String> {
        #[cfg(test)]
        if call.kind == "browser" && let Some(relay) = &self.browser_test_call {
            return browser_relay_outcome(relay(call));
        }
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
                let mutation = !matches!(request.method.to_ascii_uppercase().as_str(), "GET" | "HEAD" | "OPTIONS");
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
                    .map_err(|error| http_failure_outcome(error, mutation))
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
                browser_relay_outcome(relay.call_with_admission(target, relay_tool, relay_args).await)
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
            let eligible: Vec<_> = response.cookies.into_iter().enumerate().filter(|(_, (name, value))| {
                name.len() <= 256 && !value.is_empty() && value.len() <= 4096
            }).take(8).collect();
            (0..3).find_map(|_| self.workflows.capture_cookies(&workflow, run_id, call_key, origin, revision, eligible.clone()).ok()).ok_or(())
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
                        native_dispatch(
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
                    let mut claimed = false;
                    let saved = self.jobs.update(id, |job| {
                        if is_active(job) {
                            job.result.as_mut().expect("active poll has result")["dispatch"]
                                [&call.key]["correction_claim"] = json!(next_attempt);
                            claimed = true;
                        }
                    });
                    if saved.is_err() || !claimed {
                        return;
                    }
                    tokio::task::yield_now().await;
                    let mut deliver = false;
                    let checked = self.jobs.update(id, |job| {
                        if is_active(job)
                            && job.result.as_ref().is_some_and(|result| {
                                result["dispatch"][&call.key]["correction_claim"]
                                    == json!(next_attempt)
                            })
                        {
                            deliver = true;
                        }
                    });
                    if checked.is_err() || !deliver {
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
            None => {
                // A question ends the turn without resolving the ask: the
                // answer comes later, as a new turn in the same session.
                if dispatch["questions"] == true
                    && let Some(question) = parse_question(completion.text.trim())
                {
                    self.record_child_question(id, call, dispatch, completion, question);
                    return;
                }
                serde_json::from_str(&completion.text)
                    .unwrap_or(Value::String(completion.text.clone()))
            }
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
        stamp_journal(
            &mut completed,
            call,
            JournalValue::Ok {
                ok: true,
                value,
                rev: 0,
                issued_rev: 0,
            },
        );
        self.spawn_advance_from_poll(
            id.to_owned(),
            source.to_owned(),
            completed,
            call.key.clone(),
            dispatch.clone(),
            Some(completion.message_id.clone()),
        );
    }

    /// Park a child question: record it durably, route it to the leader (or
    /// straight to the human without one), and keep the ask pending.
    fn record_child_question(
        &self,
        id: &str,
        call: &PendingCall,
        dispatch: &Value,
        completion: &WorkflowCompletion,
        question: ChildQuestion,
    ) {
        let mut routed_human = false;
        let saved = self.jobs.update(id, |job| {
            if !poll_matches(job, &call.key, dispatch) {
                return;
            }
            let to_leader = leader_config(job.metadata.as_ref().unwrap_or(&Value::Null)).is_some();
            let metadata = job.metadata.get_or_insert_with(|| json!({}));
            let seq = metadata["question_seq"].as_u64().unwrap_or(0) + 1;
            metadata["question_seq"] = json!(seq);
            routed_human = !to_leader;
            if let Some(result) = job.result.as_mut().filter(|result| result.is_object()) {
                let dispatch = &mut result["dispatch"][&call.key];
                dispatch["question"] = json!({
                    "id": format!("q{seq}"),
                    "text": question.question,
                    "options": question.options,
                    "asked_at": unix_ms(),
                    "state": if to_leader { "leader" } else { "human" },
                    "message_id": completion.message_id,
                    "attempts": 0,
                    "notified": !to_leader,
                });
                dispatch["last_activity_at"] = json!(unix_ms());
            }
            if !metadata["events"].is_array() {
                metadata["events"] = json!([]);
            }
            metadata["events"]
                .as_array_mut()
                .expect("events is an array")
                .push(json!({
                    "kind": "question",
                    "value": {
                        "key": call.key, "id": format!("q{seq}"), "text": question.question,
                        "to": if to_leader { "leader" } else { "human" },
                    }
                }));
        });
        if saved.is_err() {
            return;
        }
        if routed_human {
            self.notify_human(id);
        }
    }

    /// One leader turn at a time per run; the tick routes the next question
    /// only after the leader answered or escalated the current one.
    fn drive_question(&self, id: &str, call: &PendingCall, dispatch: &Value) {
        let question = &dispatch["question"];
        if question["state"] != "leader" {
            return;
        }
        if question["leader_turn"].is_null() && question["leader_dispatched"] != true {
            if question["retry_at"]
                .as_u64()
                .is_some_and(|next| next > unix_ms())
            {
                return;
            }
            // Claim the leader synchronously so concurrent questions queue up.
            let mut claimed = false;
            let saved = self.jobs.update(id, |job| {
                if !questions::next(job, &call.key, dispatch) {
                    return;
                }
                let metadata = job.metadata.get_or_insert_with(|| json!({}));
                if metadata["leader"]["inflight"].is_object()
                    || metadata["leader"]["creating"] == true
                {
                    return;
                }
                metadata["leader"]["inflight"] = json!({"key": call.key, "id": question["id"]});
                claimed = true;
            });
            if saved.is_err() || !claimed {
                return;
            }
            self.route_leader_question(id, call, dispatch);
        } else {
            self.poll_leader(id, call, dispatch);
        }
    }

    /// Deliver one child question to the run's leader session, creating it on
    /// the first question of a `{prompt}` leader.
    fn route_leader_question(&self, id: &str, call: &PendingCall, dispatch: &Value) {
        let Some(host) = self.host.clone() else {
            return;
        };
        let key = format!("leaderq:{id}:{}", call.key);
        if !self.claim_ask_task(&key, id) {
            return;
        }
        let application = self.clone_for_task();
        let (id, call, dispatch) = (id.to_owned(), call.clone(), dispatch.clone());
        tokio::spawn(async move {
            let mut routed = false;
            let mut config = Value::Null;
            let mut question = Value::Null;
            let mut step = Value::Null;
            let saved = application.jobs.update(&id, |job| {
                if !questions::current(job, &call.key, &dispatch) {
                    return;
                }
                let metadata = job.metadata.get_or_insert_with(|| json!({}));
                let mut leader = metadata["leader"].take();
                // The inflight claim was taken by drive_question; keep it and
                // route exactly one leader turn.
                if leader["inflight"]["key"] != json!(call.key) || leader["creating"] == true {
                    metadata["leader"] = leader;
                    return;
                }
                question = job
                    .result
                    .as_ref()
                    .map(|result| result["dispatch"][&call.key]["question"].clone())
                    .unwrap_or(Value::Null);
                // The call key is the step path, e.g. step:review#2@<hash>/0:agent.ask.
                step = json!(call.key);
                if let Some(name) = metadata["workflow_name"].as_str() {
                    let name = name.to_owned();
                    step = json!(format!("{name}:{}", call.key));
                }
                if !question.is_object() {
                    metadata["leader"] = leader;
                    return;
                }
                leader["creating"] = json!(true);
                config = leader.clone();
                metadata["leader"] = leader;
                routed = true;
            });
            if saved.is_err() || !routed {
                application
                    .inflight
                    .lock()
                    .expect("workflow dispatch state is not poisoned")
                    .remove(&key);
                return;
            };
            // Resolve or create the leader session.
            let session = if let Some(session_ref) = config["session_ref"].as_str() {
                Some((
                    session_ref.to_owned(),
                    config["native_session_id"].as_str().map(str::to_owned),
                ))
            } else {
                let model = leader_model(manifest::caps(host.reader.harness()), config["model"].as_str());
                let request = catalog::Request::Create(catalog::Create::Named {
                    instance_ref: config["instance"]
                        .as_str()
                        .filter(|instance| !instance.is_empty())
                        .unwrap_or(&host.instance_ref)
                        .to_owned(),
                    name: format!("wf_{id}_leader"),
                    title: Some(format!("Workflow leader · {id}")),
                    recover_only: false,
                    cwd: config["cwd"]
                        .as_str()
                        .filter(|cwd| !cwd.is_empty())
                        .unwrap_or(&host.cwd)
                        .to_owned(),
                    model,
                    reasoning_effort: None,
                    service_tier: None,
                });
                let created = host
                    .create
                    .call(&host.identity, request)
                    .await
                    .and_then(|result| result.structured_content)
                    .and_then(|content| session_ref_from_create_content(&content));
                let Some((session_ref, native)) = created else {
                    // No leader session: the question falls to the human path.
                    let _ = application.jobs.update(&id, |job| {
                        let metadata = job.metadata.get_or_insert_with(|| json!({}));
                        if let Some(leader) = metadata["leader"].as_object_mut() {
                            leader.remove("creating");
                            leader.remove("inflight");
                        }
                        if let Some(result) =
                            job.result.as_mut().filter(|result| result.is_object())
                            && let Some(question) =
                                result["dispatch"][&call.key]["question"].as_object_mut()
                        {
                            question["state"] = json!("human");
                            question["notified"] = json!(false);
                        }
                    });
                    application.notify_human(&id);
                    application
                        .inflight
                        .lock()
                        .expect("workflow dispatch state is not poisoned")
                        .remove(&key);
                    return;
                };
                let _ = application.jobs.update(&id, |job| {
                    let metadata = job.metadata.get_or_insert_with(|| json!({}));
                    metadata["leader"]["session_ref"] = json!(session_ref);
                    metadata["leader"]["native_session_id"] = json!(native);
                });
                Some((session_ref, native))
            };
            let _ = application.jobs.update(&id, |job| {
                let metadata = job.metadata.get_or_insert_with(|| json!({}));
                if let Some(leader) = metadata["leader"].as_object_mut() {
                    leader.remove("creating");
                }
            });
            let Some((session_ref, _native)) = session else {
                application
                    .inflight
                    .lock()
                    .expect("workflow dispatch state is not poisoned")
                    .remove(&key);
                return;
            };
            let question_id = question["id"].as_str().unwrap_or_default().to_owned();
            let child_context = dispatch["last_assistant"]
                .as_str()
                .unwrap_or(call.args["prompt"].as_str().unwrap_or_default());
            let message = leader_question_message(
                &id,
                None,
                step.as_str().unwrap_or("-"),
                dispatch["session_ref"].as_str().unwrap_or("unknown"),
                &ChildQuestion {
                    question: question["text"].as_str().unwrap_or_default().to_owned(),
                    options: serde_json::from_value(question["options"].clone())
                        .unwrap_or_default(),
                },
                child_context,
            );
            let request_key = format!("wf-leaderq:{id}:{}:{question_id}", call.key);
            let request = catalog::Request::Deliver(catalog::Deliver::Session {
                settings: None,
                session_ref: session_ref.clone(),
                message,
                attachments: None,
                mode: catalog::DeliveryMode::Start,
                request_key: request_key.clone(),
                sender: None,
                expected_turn: None,
            });
            let receipt = host.deliver.call(&host.identity, request).await;
            let landed = receipt.as_ref().is_some_and(|result| {
                result.is_error != Some(true) || delivery_may_have_landed(result)
            });
            let _ = application.jobs.update(&id, |job| {
                if !questions::current(job, &call.key, &dispatch) {
                    return;
                }
                if let Some(result) = job.result.as_mut().filter(|result| result.is_object()) {
                    let question = &mut result["dispatch"][&call.key]["question"];
                    if landed {
                        question["leader_dispatched"] = json!(true);
                        question["leader_turn"] = json!(native_delivery_id(
                            receipt.as_ref().expect("landed receipt exists")
                        ));
                        question["leader_last"] = Value::Null;
                    } else {
                        question["retry_at"] = json!(unix_ms().saturating_add(2_000));
                    }
                }
                let metadata = job.metadata.get_or_insert_with(|| json!({}));
                if let Some(leader) = metadata["leader"].as_object_mut() {
                    if landed {
                        leader["inflight"] = json!({"key": call.key, "id": question_id});
                    } else {
                        leader.remove("inflight");
                    }
                }
            });
            application
                .inflight
                .lock()
                .expect("workflow dispatch state is not poisoned")
                .remove(&key);
        });
    }

    /// Watch the leader turn for one parked question and apply its verdict.
    fn poll_leader(&self, id: &str, call: &PendingCall, dispatch: &Value) {
        let Some(host) = self.host.clone() else {
            return;
        };
        let key = format!("pollleader:{id}:{}", call.key);
        if !self.claim_ask_task(&key, id) {
            return;
        }
        let (id, call, dispatch) = (id.to_owned(), call.clone(), dispatch.clone());
        let application = self.clone_for_task();
        tokio::spawn(async move {
            let leader = application
                .jobs
                .get(&id)
                .ok()
                .flatten()
                .and_then(|job| job.metadata)
                .and_then(|metadata| leader_config(&metadata).cloned());
            let question = dispatch["question"].clone();
            let turn = question["leader_turn"].as_str().map(str::to_owned);
            let last = question["leader_last"].as_str().map(str::to_owned);
            let leader_session = leader
                .as_ref()
                .and_then(|leader| {
                    leader["native_session_id"]
                        .as_str()
                        .or(leader["session_ref"].as_str())
                })
                .map(str::to_owned);
            let Some(native) = leader_session else {
                application
                    .inflight
                    .lock()
                    .expect("workflow dispatch state is not poisoned")
                    .remove(&key);
                return;
            };
            let reader = host.reader.clone();
            let observed = tokio::task::spawn_blocking(move || {
                reader.observe(&native, turn.as_deref(), last.as_deref())
            })
            .await
            .unwrap_or_else(|_| AskObservation {
                read_error: Some(WorkflowReadError::ConnectionUnavailable),
                ..AskObservation::default()
            });
            if let Ok(Some(completion)) = observed.outcome {
                application
                    .settle_leader_answer(&id, &call, &dispatch, &question, completion, host)
                    .await;
            }
            application
                .inflight
                .lock()
                .expect("workflow dispatch state is not poisoned")
                .remove(&key);
        });
    }

    /// Apply the leader's verdict on a child question: answer the child,
    /// escalate to the human, or ask the leader to reformat once.
    async fn settle_leader_answer(
        &self,
        id: &str,
        call: &PendingCall,
        dispatch: &Value,
        question: &Value,
        completion: WorkflowCompletion,
        host: Arc<WorkflowHost>,
    ) {
        let match_key = format!("{}:{}", id, call.key);
        let inflight: Option<Value> = self
            .jobs
            .get(id)
            .ok()
            .flatten()
            .and_then(|job| job.metadata)
            .map(|metadata| metadata["leader"]["inflight"].clone());
        if inflight
            .as_ref()
            .and_then(|inflight| inflight["key"].as_str())
            != Some(call.key.as_str())
        {
            return;
        }
        match parse_leader_answer(&completion.text) {
            Some(LeaderAnswer::Reply(answer)) => {
                if self
                    .deliver_answer(
                        id,
                        call,
                        dispatch,
                        question,
                        "the workflow leader",
                        &answer,
                        &host,
                    )
                    .await
                {
                    self.push_event(id, json!({"kind": "answer", "value": {"id": question["id"], "source": "leader"}}));
                }
            }
            Some(LeaderAnswer::Escalate(text)) => {
                self.escalate_question(id, call, question, Some(text));
            }
            None if question["attempts"].as_u64().unwrap_or(0) < 1 => {
                // One reformat ask before the question reaches the human.
                let session_ref = self
                    .jobs
                    .get(id)
                    .ok()
                    .flatten()
                    .and_then(|job| job.metadata)
                    .map(|metadata| metadata["leader"]["session_ref"].clone());
                let Some(session_ref) = session_ref.as_ref().and_then(Value::as_str) else {
                    self.escalate_question(id, call, question, None);
                    return;
                };
                let request_key = format!("{match_key}:leaderfix");
                let request = catalog::Request::Deliver(catalog::Deliver::Session {
                    settings: None,
                    session_ref: session_ref.to_owned(),
                    message: "Your reply was not the expected JSON. Answer with ONLY JSON {\"answer\": \"...\"} or {\"escalate\": \"question for the human\"}.".into(),
                    attachments: None,
                    mode: catalog::DeliveryMode::Start,
                    request_key: request_key.clone(),
                    sender: None,
                    expected_turn: None,
                });
                let receipt = host.deliver.call(&host.identity, request).await;
                let landed = receipt.as_ref().is_some_and(|result| {
                    result.is_error != Some(true) || delivery_may_have_landed(result)
                });
                if landed {
                    let _ = self.jobs.update(id, |job| {
                        if !questions::current(job, &call.key, dispatch) {
                            return;
                        }
                        if let Some(result) =
                            job.result.as_mut().filter(|result| result.is_object())
                        {
                            let question = &mut result["dispatch"][&call.key]["question"];
                            question["attempts"] =
                                json!(question["attempts"].as_u64().unwrap_or(0) + 1);
                            question["leader_turn"] = json!(native_delivery_id(
                                receipt.as_ref().expect("landed receipt exists")
                            ));
                            question["leader_last"] = json!(completion.message_id);
                        }
                    });
                } else {
                    self.escalate_question(id, call, question, None);
                }
            }
            None => self.escalate_question(id, call, question, Some(completion.text.clone())),
        }
    }

    /// Hand a parked question to the human: one callback message and a
    /// `workflow answer` surface in status.
    fn escalate_question(
        &self,
        id: &str,
        call: &PendingCall,
        question: &Value,
        from_leader: Option<String>,
    ) {
        let escalated = from_leader.is_some();
        let _ = self.jobs.update(id, |job| {
            let metadata = job.metadata.get_or_insert_with(|| json!({}));
            if let Some(leader) = metadata["leader"].as_object_mut() {
                leader.remove("inflight");
            }
            if let Some(result) = job.result.as_mut().filter(|result| result.is_object()) {
                let stored = &mut result["dispatch"][&call.key]["question"];
                if stored["state"] != "human" {
                    stored["state"] = json!("human");
                    stored["notified"] = json!(false);
                }
                if let Some(text) = from_leader {
                    stored["escalation"] = json!(text);
                }
            }
            if !metadata["events"].is_array() {
                metadata["events"] = json!([]);
            }
            metadata["events"]
                .as_array_mut()
                .expect("events is an array")
                .push(json!({
                    "kind": "escalate",
                    "value": {"id": question["id"], "from": escalated.then_some("leader")},
                }));
        });
        self.notify_human(id);
    }

    /// Deliver an answer into the child session that asked and re-arm its
    /// poll, so the next terminal turn resolves the ask.
    async fn deliver_answer(
        &self,
        id: &str,
        call: &PendingCall,
        dispatch: &Value,
        question: &Value,
        source: &str,
        text: &str,
        host: &Arc<WorkflowHost>,
    ) -> bool {
        let Some(session_ref) = dispatch["session_ref"].as_str() else {
            return false;
        };
        let question_id = question["id"].as_str().unwrap_or_default();
        let request_key = format!("wf-answer:{}:{}:{question_id}", id, call.key);
        let request = catalog::Request::Deliver(catalog::Deliver::Session {
            settings: None,
            session_ref: session_ref.to_owned(),
            message: child_answer_message(source, text),
            attachments: None,
            mode: catalog::DeliveryMode::Start,
            request_key: request_key.clone(),
            sender: None,
            expected_turn: None,
        });
        let port = if dispatch["remote"] == true {
            FLEET.get()
        } else {
            Some(&host.deliver)
        };
        let Some(port) = port else {
            return false;
        };
        let Some(receipt) = port.call(&host.identity, request).await else {
            return false;
        };
        if receipt.is_error == Some(true) && !delivery_may_have_landed(&receipt) {
            return false;
        }
        let _ = self.jobs.update(id, |job| {
            if !questions::current(job, &call.key, dispatch) {
                return;
            }
            let metadata = job.metadata.get_or_insert_with(|| json!({}));
            if metadata["leader"]["inflight"]["id"] == question["id"]
                && let Some(leader) = metadata["leader"].as_object_mut() {
                leader.remove("inflight");
            }
            if let Some(result) = job.result.as_mut().filter(|result| result.is_object()) {
                let dispatch = &mut result["dispatch"][&call.key];
                dispatch["question"] = Value::Null;
                dispatch["turn_id"] = json!(native_delivery_id(&receipt));
                dispatch["terminal_turn"] = json!(false);
                dispatch["awaiting_receipt"] = json!(delivery_requires_receipt(&receipt));
                dispatch["delivery_key"] = json!(request_key);
                dispatch["last_message_id"] = question["message_id"].clone();
                dispatch["last_activity_at"] = json!(unix_ms());
                dispatch["idle_probe"] = Value::Null;
            }
        });
        true
    }

    /// `workflow answer {run_id, question_id, text}`: the human resolves a
    /// question parked for them.
    async fn answer_question(
        &self,
        run_id: &str,
        question_id: &str,
        text: &str,
    ) -> Result<JobRecord, &'static str> {
        let job = self
            .jobs
            .get(run_id)
            .map_err(|_| "workflow_store_unavailable")?
            .ok_or("workflow_run_not_found")?;
        let result = job.result.as_ref().ok_or("workflow_question_not_found")?;
        let host = self.host.as_ref().ok_or("workflow_host_unavailable")?;
        let entry = result["dispatch"]
            .as_object()
            .and_then(|dispatch| {
                dispatch.iter().find(|(_, dispatch)| {
                    dispatch["question"]["id"] == json!(question_id)
                        && dispatch["question"]["state"] == json!("human")
                })
            })
            .map(|(key, dispatch)| (key.clone(), dispatch.clone()))
            .ok_or("workflow_question_not_found")?;
        if job.state != JobState::Waiting {
            return Err("workflow_question_not_found");
        }
        let call = result["pending"]
            .as_array()
            .and_then(|pending| {
                pending
                    .iter()
                    .find(|call| call["key"] == json!(entry.0))
                    .and_then(|call| serde_json::from_value::<PendingCall>(call.clone()).ok())
            })
            .ok_or("workflow_question_not_found")?;
        if !self
            .deliver_answer(
                run_id,
                &call,
                &entry.1,
                &entry.1["question"],
                "the human",
                text,
                host,
            )
            .await
        {
            return Err("workflow_answer_delivery_failed");
        }
        self.push_event(
            run_id,
            json!({"kind": "answer", "value": {"id": question_id, "source": "human"}}),
        );
        // The leader that escalated learns the human's decision as context.
        if entry.1["question"]["escalation"].is_string()
            && let Some(session_ref) = self
                .jobs
                .get(run_id)
                .ok()
                .flatten()
                .and_then(|job| job.metadata)
                .map(|metadata| metadata["leader"]["session_ref"].clone())
            && let Some(session_ref) = session_ref.as_str()
        {
            let request = catalog::Request::Deliver(catalog::Deliver::Session {
                settings: None,
                session_ref: session_ref.to_owned(),
                message: format!(
                    "The question you escalated ({}) was answered by the human: {text}",
                    entry.1["question"]["text"].as_str().unwrap_or_default()
                ),
                attachments: None,
                mode: catalog::DeliveryMode::Start,
                request_key: format!("wf-escalation:{run_id}:{question_id}"),
                sender: None,
                expected_turn: None,
            });
            let _ = host.deliver.call(&host.identity, request).await;
        }
        self.jobs
            .get(run_id)
            .map_err(|_| "workflow_store_unavailable")?
            .ok_or("workflow_run_not_found")
    }

    /// One message to the run's callback parent about a question waiting for
    /// the human; recorded, never retried.
    fn notify_human(&self, id: &str) {
        let Some(host) = self.host.as_ref() else {
            return;
        };
        let Some(callback) = host.callback.as_ref() else {
            return;
        };
        let job = self.jobs.get(id).ok().flatten();
        let Some(owner) = job.as_ref().and_then(|job| job.owner_session_id.clone()) else {
            return;
        };
        let question = job
            .as_ref()
            .and_then(|job| job.result.as_ref())
            .and_then(|result| result["dispatch"].as_object())
            .and_then(|dispatch| {
                dispatch
                    .values()
                    .find(|dispatch| dispatch["question"]["state"] == json!("human"))
                    .map(|dispatch| dispatch["question"].clone())
            })
            .filter(|question| question["notified"] != true);
        let Some(question) = question else {
            return;
        };
        let message = format!(
            "Workflow run {id} is waiting for the human: {}. Answer with workflow answer {{run_id: \"{id}\", question_id: \"{}\", text: \"...\"}}.",
            question["text"].as_str().unwrap_or_default(),
            question["id"].as_str().unwrap_or_default()
        );
        if callback
            .send(&owner, &message, question["id"].as_str().unwrap_or(id))
            .is_ok()
        {
            let _ = self.jobs.update(id, |job| {
                if let Some(result) = job.result.as_mut().filter(|result| result.is_object())
                    && let Some(dispatch) = result["dispatch"].as_object_mut()
                {
                    for dispatch in dispatch.values_mut() {
                        if dispatch["question"]["state"] == json!("human") {
                            dispatch["question"]["notified"] = json!(true);
                        }
                    }
                }
            });
        }
    }

    fn push_event(&self, id: &str, event: Value) {
        let _ = self.jobs.update(id, |job| {
            let metadata = job.metadata.get_or_insert_with(|| json!({}));
            if !metadata["events"].is_array() {
                metadata["events"] = json!([]);
            }
            metadata["events"]
                .as_array_mut()
                .expect("events is an array")
                .push(event);
        });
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
            application.finish_host_operation(&key);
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
            expected_delivery_key: None,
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
            application.finish_host_operation(&key);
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
            application.finish_host_operation(&inflight_key);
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
        let saved_job = self.jobs.get(&id).ok().flatten();
        let saved_result = saved_job
            .as_ref()
            .and_then(|job| job.result.clone())
            .unwrap_or_default();
        // An explicit {questions: true} opts in without a leader; a declared
        // leader opts every structured-less ask in unless it opts out.
        let questions = schema.is_none()
            && (call.args["questions"] == true
                || leader_config(
                    saved_job
                        .as_ref()
                        .and_then(|job| job.metadata.as_ref())
                        .unwrap_or(&Value::Null),
                )
                .is_some()
                    && call.args["questions"] != false);
        let generation = saved_result["generations"][&call.key].as_u64().unwrap_or(0);
        let dispatch = &saved_result["dispatch"];
        let current = &dispatch[&call.key];
        let previous_key = args["continue_key"].as_str();
        let previous = previous_key
            .map(|key| &dispatch[key])
            .unwrap_or(&Value::Null);
        let remote_instance = args["instance"]
            .as_str()
            .filter(|instance| !instance.is_empty() && *instance != host.instance_ref);
        let local = remote_instance.is_none().then(|| host.reader.harness());
        let (harness, bound) = workflow_target(
            local.map(|id| (id, manifest::caps(id))), args["harness"].as_str());
        let is_codex = native_dispatch(harness, remote_instance.is_some());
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
        let harness = harness.unwrap_or(if is_codex { manifest::DEFAULT } else { "" });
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
                                expected_delivery_key: None,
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
                name: format!("wf_{}_{}_g{generation}", id, call.key.replace(':', "_")),
                title: Some(self.child_session_title(&id, &call.key, args)),
                recover_only: false,
                cwd: cwd.to_owned(),
                model: model_for_create(
                    is_codex,
                    remote_instance.is_some() || bound,
                    model,
                ),
                reasoning_effort: is_codex.then(|| effort.clone()).flatten(),
                service_tier: None,
            });
            let mut admitted = false;
            if self
                .jobs
                .update(&id, |job| {
                    if let Some(result) = job
                        .result
                        .as_mut()
                        .filter(|result| job.state == JobState::Waiting && result.is_object())
                    {
                        let catalog::Request::Create(request) = &request else {
                            unreachable!("workflow child creation uses create")
                        };
                        result["dispatch"][&call.key]["create_request"] =
                            serde_json::to_value(request).unwrap_or(Value::Null);
                        result["dispatch"][&call.key]["remote"] = json!(remote_instance.is_some());
                        admitted = true;
                    }
                })
                .is_err()
                || !admitted
            {
                return;
            }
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
        if questions {
            prompt.push_str(QUESTION_PREAMBLE);
        }
        let settings = (is_codex && (effort.is_some() || schema.is_some())).then(|| {
            crate::domain::turn_settings::TurnSettings {
                model: None,
                reasoning_effort: effort.clone(),
                service_tier: None,
                output_schema: schema.clone(),
            }
        });
        let request_key = format!("{id}:{}:g{generation}", call.key);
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
                dispatch["questions"] = json!(questions);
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
        stamp_journal(
            &mut failed,
            call,
            JournalValue::Err {
                ok: false,
                error: format!("workflow_ask:{}", json!({"action":action,"error":error})),
                rev: 0,
                issued_rev: 0,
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
            application.finish_host_operation(&inflight_key);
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
            application.finish_host_operation(&receipt_guard);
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

#[cfg(test)]
mod tests;
