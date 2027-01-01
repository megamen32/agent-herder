use super::*;

impl WorkflowApplication {
    pub(super) async fn dispatch_agent(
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
        let saved_job = self.jobs.get(&id).ok().flatten();
        let native = if noticeplace_native::required(&call.key) {
            let Some((claim, ports)) = noticeplace_native::claim(&call.key)
                .zip(self.noticeplace_native.as_ref())
                .filter(|(_, ports)| ports.session_base_url.starts_with("https://")
                    && saved_job.as_ref().and_then(|job| job.metadata.as_ref())
                        .and_then(|metadata| metadata["workflow_name"].as_str())
                        .is_some_and(|name| ports.trusts_recipe(name, &source)))
            else {
                fail(noticeplace_native::DENIED);
                return;
            };
            Some((claim, ports))
        } else {
            None
        };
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
        let reconcile_create = |error: &str| {
            // Named create is durable and idempotent on this unchanged name and cwd.
            let _ = self.jobs.update(&id, |job| {
                if let Some(result) = job.result.as_mut().filter(|result| result.is_object()) {
                    let dispatch = &mut result["dispatch"][&call.key];
                    dispatch["create_check_at"] = json!(unix_ms().saturating_add(5_000));
                    dispatch["create_error"] = json!(error);
                }
            });
        };
        let schema = args["schema"].is_object().then(|| args["schema"].clone());
        let schema_retries = args["schema_retries"].as_u64().unwrap_or(2).min(2);
        let saved_result = saved_job
            .as_ref()
            .and_then(|job| job.result.clone())
            .unwrap_or_default();
        // An explicit {questions: true} opts in without a leader; a declared
        // leader opts every structured-less ask in unless it opts out.
        let coordinator_topic = args["coordinator_topic"].as_str().filter(|topic| !topic.trim().is_empty());
        let questions = native.is_none() && (coordinator_topic.is_some() || schema.is_none()
            && (call.args["questions"] == true
                || leader_config(
                    saved_job
                        .as_ref()
                        .and_then(|job| job.metadata.as_ref())
                        .unwrap_or(&Value::Null),
                )
                .is_some()
                    && call.args["questions"] != false));
        let generation = saved_result["generations"][&call.key].as_u64().unwrap_or(0);
        let dispatch = &saved_result["dispatch"];
        let current = &dispatch[&call.key];
        let unsent = |error: &str| self.finish_ask_failure(&id, &source, &journal, &call, error, true, None, true);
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
        let given = ask_target::target(args["session"].as_str());
        let role_session = matches!(given, ask_target::Target::Existing(_));
        let chosen = ask_target::port(remote_instance.is_some(), role_session, FLEET.get().is_some());
        let via_fleet = chosen == Some(ask_target::Port::Fleet);
        let Some((create_port, deliver_port)) = (match chosen {
            Some(ask_target::Port::Local) => Some((&host.create, &host.deliver)),
            Some(ask_target::Port::Fleet) => FLEET.get().map(|fleet| (fleet, fleet)),
            None => None,
        }) else {
            if saved_job.is_some() && current["create_request"].is_null() {
                unsent("workflow child instance is unreachable");
            } else {
                fail("workflow child instance is unreachable");
            }
            return;
        };
        let instance = remote_instance.unwrap_or(&host.instance_ref);
        let harness = harness.unwrap_or(if is_codex { manifest::DEFAULT } else { "" });
        let model = args["model"].as_str();
        if native.is_some() && (mutating || coordinator_topic.is_some()
            || args["instance"].as_str().is_none_or(str::is_empty)
            || model.and_then(|m| m.split_once('/')).is_none_or(|(p, m)| p != "minimax-coding-plan" || m.is_empty()))
        {
            fail(noticeplace_native::DENIED);
            return;
        }
        let asked_model = model.filter(|_| !role_session && (is_codex || remote_instance.is_some() || bound));
        // An existing create or send has to be read back, never discarded because a
        // different turn exhausted this place while the receipt was in flight.
        if current["create_request"].is_null()
            && current["session_ref"].is_null()
            && current["dispatched"] != true
            && let Some(at) = self.opencode_quota_skip(instance, asked_model, &id, &call.key, unix_ms())
        {
            unsent(&format!(
                "{}: {} on {instance}; {}",
                super::opencode_model_quota::EXHAUSTED,
                model.unwrap_or_default(),
                json!({"reset_at_ms": at})
            ));
            return;
        }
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
        let autopilot = saved_job.as_ref().is_some_and(|job| {
            crate::workflows::autopilot::ask_run::is_ask_job(
                &job.kind,
                &job.request_key,
                job.metadata.as_ref().map_or(&Value::Null, |metadata| &metadata["args"]),
            )
        });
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
                // A proven-unsent busy retry is still the original turn, not a continuation.
                if previous["retrying"] != "busy" || previous["dispatched"] == true {
                    prompt = format!(
                        "The previous turn ended with: {}. Continue the same task from where you stopped; do not restart; check git status first.",
                        previous["last_error"].as_str().unwrap_or("route retry"),
                    );
                }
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
                // A new session for a cut hand-out item: name the work it left so nobody starts over.
                let work = match archive_policy::item(original) {
                    Some((_, item)) => super::handoff::facts(std::path::Path::new(cwd), item).await,
                    None => None,
                };
                prompt.push_str(&super::handoff::note(work.as_ref(), last, super::handoff::clean));
            }
        }
        if let Some(revised) = current["revised_brief"].as_str() {
            // A new generation of this ask stays in the same child. Its new
            // brief supersedes the original instructions and any retry text.
            prompt = revised.to_owned();
        }
        let inherited = if reuse { previous } else { &Value::Null };
        let existing = if current["session_ref"].is_string() {
            current
        } else {
            inherited
        };
        let created_child = ask_target::created_child(existing, &given);
        let (session_ref, native_session_id) = if let Some(session_ref) =
            existing["session_ref"].as_str()
        {
            (
                session_ref.to_owned(),
                existing["native_session_id"].as_str().map(str::to_owned),
            )
        } else if let ask_target::Target::Existing(session) = &given {
            // An autopilot ask goes to its role session: no child is created for it.
            (session.clone(), None)
        } else {
            let request = catalog::Request::Create(catalog::Create::Named {
                instance_ref: instance.to_owned(),
                name: format!("wf_{}_{}_g{generation}", id, call.key.replace(':', "_")),
                title: Some(self.child_session_title(&id, &call.key, args)),
                recover_only: false,
                cwd: cwd.to_owned(),
                model: if native.is_some() {
                    model.map(str::to_owned)
                } else {
                    model_for_create(is_codex, remote_instance.is_some() || bound, model)
                },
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
                        result["dispatch"][&call.key]["remote"] = json!(via_fleet);
                        admitted = true;
                    }
                })
                .is_err()
                || !admitted
            {
                return;
            }
            let prepared = if let Some((_, ports)) = &native {
                ports.native.prepare(request).await
            } else {
                create_port.call(&host.identity, request).await
            };
            let Some(mut content) = prepared.and_then(|result| result.structured_content) else {
                fail("create session unsupported or returned no result");
                return;
            };
            if native.is_none() && session_ref_from_create_content(&content).is_none()
                && let Some(task_id) = content["_herder_create_task"].as_str()
                && remote_instance.is_none()
                && let Some(resolver) = &host.create_resolver
            {
                let Some(resolved) = resolver
                    .resolve_create(task_id)
                    .await
                    .and_then(|result| result.structured_content)
                else {
                    reconcile_create("the create task gave no result");
                    return;
                };
                content = resolved;
            }
            let Some((session_ref, native_id)) = session_ref_from_create_content(&content) else {
                let error = create_error_text(&content)
                    .unwrap_or_else(|| "create session returned no session_ref".into());
                // A missing create receipt is ambiguous. A new journal key would authorize another create.
                if create_effect_is_none(&content) {
                    unsent(&error);
                } else {
                    reconcile_create(&error);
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
                    dispatch["created_child"] = json!(created_child);
                    dispatch["hand_out_item"] = json!(archive_policy::item(original));
                    dispatch["native_session_id"] = json!(native_session_id);
                    dispatch["child_instance"] = json!(instance);
                    dispatch["instance"] = json!(remote_instance);
                    dispatch["remote"] = json!(via_fleet);
                    dispatch["harness"] = json!(harness);
                    dispatch["model"] = json!(model);
                    dispatch["asked_model"] = json!(asked_model);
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
        #[cfg(unix)]
        if created_child && let Some(metadata) = saved_job.as_ref().and_then(|j| j.metadata.as_ref()) {
            crate::adapters::worker_usage::jobs::record_child(&native_session_id, metadata, archive_policy::item(original));
        }
        if let Some(error) = wall_timeout(&call, &json!({"started_at": started_at})) {
            fail(&error);
            return;
        }
        if (!is_codex || coordinator_topic.is_some()) && let Some(schema) = &schema {
            prompt.push_str("\n\nAnswer with ONLY one JSON object matching this schema: ");
            prompt.push_str(&schema.to_string());
        }
        if questions {
            if coordinator_topic.is_some() {
                prompt.push_str("\n\nSend questions to the project coordinator only, using the following JSON instead of opening a question form or asking the owner.");
            }
            prompt.push_str(QUESTION_PREAMBLE);
        }
        let settings = (is_codex && (effort.is_some() || schema.is_some())).then(|| {
            crate::domain::turn_settings::TurnSettings {
                model: None,
                reasoning_effort: effort.clone(),
                service_tier: None,
                output_schema: schema.clone().filter(|_| coordinator_topic.is_none()),
            }
        });
        let request_key = format!("{id}:{}:g{generation}", call.key);
        // A transcript fallback needs evidence from before this exact wire prompt.
        // Native local turns keep their receipt/reader path; a remote or generic
        // owner with an authorized read port can observe its latest page.
        let baseline_port = if mutating {
            None
        } else if via_fleet {
            Some(deliver_port)
        } else if !is_codex {
            host.reads.get()
        } else {
            None
        };
        if let Some(port) = baseline_port {
            if !self.prepare_ask_baseline(&id, &call, &session_ref, generation, &request_key,
                &prompt, started_at, port, &host.identity).await {
                // A stale dispatch must not overwrite an already armed one.
                if !self.jobs.get(&id).ok().flatten().and_then(|job| job.result)
                    .is_some_and(|v| super::ask_accepted::reconcile::armed(&v["dispatch"][&call.key])) {
                    self.fail_ask_with_retry(&id, &source, &journal, &call,
                        "ask delivery baseline is no longer current; not sent again", false, None);
                }
                return;
            }
            if let Some(error) = wall_timeout(&call, &json!({"started_at": started_at})) {
                fail(&error);
                return;
            }
        }
        let armed = baseline_port.is_some();
        if native.is_some() && !armed {
            // No send without durable, exact query-only recovery evidence.
            fail(noticeplace_native::DENIED);
            return;
        }
        let now = unix_ms();
        let fields = json!({"dispatched":true,"dispatched_at":now,"last_activity_at":now,
            "delivery_key":request_key,"awaiting_receipt":true,"turn_id":null,
            "last_message_id":current.get("revised_brief").map_or(&inherited["last_message_id"], |_| &current["last_message_id"]),"effort":effort,"is_codex":is_codex,
            "schema_attempts":0,"schema_retries":schema_retries,"schema":schema,"questions":questions,
            "coordinator_topic":coordinator_topic,
            "sent_prompt":super::sent_prompt::mark(&prompt, now)});
        let prompt_digest = digest(prompt.as_bytes());
        let deliver = catalog::Request::Deliver(catalog::Deliver::Session {
            settings,
            session_ref: session_ref.clone(),
            message: prompt,
            attachments: None,
            mode: crate::workflows::autopilot::ask_run::send_mode(
                autopilot,
                reuse
                    && previous["dispatched"] == true
                    && previous["terminal_turn"] != true
                    && previous["last_error"]
                        .as_str()
                        .is_some_and(|error| error.starts_with("idle timeout")),
            ),
            request_key: request_key.clone(),
            sender: None,
            expected_turn: None,
        });
        if !self.reserve_agent_delivery(&id, &call, &native_session_id) {
            return;
        }
        if armed && !self.arm_ask_delivery(&id, &call, &session_ref, generation, &request_key, &prompt_digest, &fields) {
            return;
        }
        let guarded = native.is_some();
        let delivered = if let Some((claim, ports)) = native {
            let is_current = || self.jobs.get(&id).ok().flatten().is_some_and(|job| {
                super::ask_accepted::reconcile::exact_pending(&job, &call, &session_ref, generation)
                    && job.result.as_ref().is_some_and(|result| {
                        super::ask_accepted::reconcile::arm_matches(
                            &result["dispatch"][&call.key], &request_key, generation)
                    })
                    && wall_timeout(&call, &json!({"started_at": started_at})).is_none()
            });
            let target = noticeplace_native::Target {
                claim, session_id: &session_ref, instance, model: model.unwrap_or_default(),
                request_key: &request_key,
            };
            match ports.deliver(target, &is_current, deliver).await {
                noticeplace_native::Delivery::Denied => {
                    if self.release_ask_arm(&id, &call, &session_ref, generation, &request_key) {
                        fail(noticeplace_native::DENIED);
                    }
                    return;
                }
                // A lost response after a model start leaves the durable arm;
                // schedule query-only readback, not legacy delivery or fallback.
                noticeplace_native::Delivery::Started(None) => return,
                noticeplace_native::Delivery::Started(Some(result)) => Some(result),
            }
        } else {
            deliver_port.call(&host.identity, deliver).await
        };
        let Some(result) = delivered else {
            if armed && !self.release_ask_arm(&id, &call, &session_ref, generation, &request_key) { return; }
            if role_session {
                self.record_refusal(&id, &call.key, Some(ask_target::not_sent(None)));
            }
            if role_session { unsent("deliver unsupported"); } else { fail("deliver unsupported"); }
            return;
        };
        let no_effect = !guarded && super::ask_accepted::reconcile::direct_refusal(&result) && !delivery_may_have_landed(&result);
        if armed && no_effect && !self.release_ask_arm(&id, &call, &session_ref, generation, &request_key) {
            return;
        }
        if !mutating
            && (!armed || no_effect)
            && result.is_error == Some(true)
            && result.structured_content.as_ref().is_some_and(|content| {
                content["code"] == "scope_busy" && content["effect"] == "none"
            })
        {
            let _ = self.jobs.update(&id, |job| {
                if let Some(result) = job.result.as_mut().filter(|result| result.is_object()) {
                    let dispatch = &mut result["dispatch"][&call.key];
                    dispatch["delivery_retry_at"] = json!(unix_ms().saturating_add(1000));
                    // This exact reply proves nothing was sent. Only here may a
                    // same-key retry take a new pre-send observation.
                    if dispatch["ask_delivery_baseline"]["delivery_key"] == request_key {
                        dispatch["ask_delivery_baseline"] = Value::Null;
                        dispatch["ask_observation_retry_at"] = Value::Null;
                    }
                }
            });
            return;
        }
        if result.is_error == Some(true)
            && let Some(failure) = result.structured_content.as_ref().filter(|v| crate::error::admitted_turn_failure(v))
        {
            if self.save_failed_admission(&id,&call,generation,&request_key,failure,false) {
                self.fail_ask_with_retry(&id,&source,&journal,&call,&format!("deliver failed after admission: {}",failure["reason"]),false,None);
            }
            return;
        }
        if result.is_error == Some(true) && (!armed || no_effect) && !delivery_may_have_landed(&result) {
            let refusal = result.structured_content.clone();
            let refusal = if role_session {
                Some(ask_target::not_sent(refusal))
            } else {
                refusal
            };
            self.record_refusal(&id, &call.key, refusal);
            if mutating
                && result
                    .structured_content
                    .as_ref()
                    .is_some_and(|value| value["effect"] == "none")
            {
                self.confirm_repair_worker(&id, &call.key);
            }
            let error = format!(
                "deliver failed: {}",
                result.structured_content.unwrap_or_default()
            );
            if no_effect { unsent(&error); } else { fail(&error); }
            return;
        }
        let turn_id = native_delivery_id(&result);
        let needs_receipt = delivery_requires_receipt(&result) || armed && result.is_error == Some(true) && !no_effect;
        let _ = self.jobs.update(&id, |job| {
            if armed && !super::ask_accepted::reconcile::exact_pending(job, &call, &session_ref, generation) {
                return;
            }
            if job.state == JobState::Waiting
                && let Some(result) = job.result.as_mut().filter(|result| result.is_object())
            {
                let dispatch = &mut result["dispatch"][&call.key];
                if armed && !super::ask_accepted::reconcile::arm_matches(dispatch, &request_key, generation) {
                    return;
                }
                if !needs_receipt { dispatch["ask_delivery_armed"] = Value::Null; }
                let now = unix_ms();
                dispatch["dispatched"] = json!(true);
                dispatch["sent_prompt"] = fields["sent_prompt"].clone();
                if !armed { dispatch["dispatched_at"] = json!(now); }
                dispatch["last_activity_at"] = json!(now);
                dispatch["delivery_key"] = json!(request_key);
                dispatch["awaiting_receipt"] = json!(needs_receipt);
                dispatch["turn_id"] = json!(turn_id);
                dispatch["last_message_id"] = fields["last_message_id"].clone();
                dispatch["effort"] = json!(effort);
                dispatch["is_codex"] = json!(is_codex);
                dispatch["schema_attempts"] = json!(0);
                dispatch["schema_retries"] = json!(schema_retries);
                dispatch["schema"] = json!(schema);
                dispatch["questions"] = json!(questions);
                dispatch["coordinator_topic"] = json!(coordinator_topic);
            }
        });
        if !is_codex && effort.is_some() {
            self.record_effort_ignored(&id, &call.key, args["instance"].as_str());
        }
    }

    pub(super) fn reserve_agent_delivery(&self, id: &str, call: &PendingCall, worker: &str) -> bool {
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

    pub(super) fn confirm_repair_worker(&self, id: &str, key: &str) {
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

    /// Keeps the structured refusal of a delivery that did not land, so the autopilot can tell
    /// a not-sent attempt (`effect: none`) from an unknown one.
    pub(super) fn record_refusal(&self, id: &str, key: &str, refusal: Option<Value>) {
        let _ = self.jobs.update(id, |job| {
            if let Some(result) = job.result.as_mut().filter(|result| result.is_object()) {
                result["dispatch"][key]["refusal"] = refusal.clone().unwrap_or(Value::Null);
            }
        });
    }

    pub(super) fn record_effort_ignored(&self, id: &str, key: &str, instance: Option<&str>) {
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
}
