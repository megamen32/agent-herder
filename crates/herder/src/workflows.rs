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

mod app_artifacts;
mod app_open;
mod app_admit;
mod app_resume;

mod app_tick;
mod app_resource;
mod app_cancel;
mod app_record;
mod app_immediate;

mod app_answer;
mod app_leader;
mod app_question;
mod app_ask_poll;
#[path = "workflow_http_policy.rs"] mod http_policy; use http_policy::request::{WorkflowHttpRequest, MaterializedHttpRequest, validate_http_url_with_policy, pinned_target, materialize_http_request}; pub use http_policy::request::validate_http_url;
#[path = "workflow_event_merge.rs"] mod event_merge;
#[path = "workflow_immediate_receipts.rs"] mod immediate_receipts;
#[path = "workflow_questions.rs"] mod questions;

impl WorkflowApplication {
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
}

#[cfg(test)]
mod tests;
