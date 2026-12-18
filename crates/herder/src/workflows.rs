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
#[path = "workflow_http_policy.rs"] mod http_policy; use http_policy::request::{WorkflowHttpRequest, MaterializedHttpRequest, validate_http_url_with_policy, pinned_target, materialize_http_request}; pub use http_policy::request::validate_http_url;
#[path = "workflow_event_merge.rs"] mod event_merge;
#[path = "workflow_immediate_receipts.rs"] mod immediate_receipts;
#[path = "workflow_questions.rs"] mod questions;

impl WorkflowApplication {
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
}

#[cfg(test)]
mod tests;
