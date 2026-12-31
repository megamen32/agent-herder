use super::*;
use crate::application::session_search_budget::{SEARCH_BUDGET, SearchBudget};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestLane {
    CoordinationRead,
    AdapterRead,
    Mutation,
}

/// Routing policy only; the request remains unchanged for application authorization.
fn request_lane(request: &catalog::Dispatched) -> RequestLane {
    match (&request.request, request.access) {
        (catalog::Request::Coordination { .. }, catalog::Access::Read) => {
            RequestLane::CoordinationRead
        }
        (_, catalog::Access::Read) => RequestLane::AdapterRead,
        (_, catalog::Access::Mutate) => RequestLane::Mutation,
    }
}

/// Only diagnostic labels: explicit wire names and admission policy are unchanged.
fn internal_operation(request: &catalog::Request) -> &'static str {
    use catalog::{Deliver, Discover, Export, Request, Search, Session, Sessions};
    match request {
        Request::Session(Session::Messages { .. }) => "session_messages",
        Request::Session(Session::ObserveForArchive { .. }) => "session_archive_observation",
        Request::Session(Session::Recent { .. }) => "session_recent",
        Request::Session(Session::Context { .. }) => "session_context",
        Request::Session(Session::Search { .. }) => "session_search",
        Request::Search(Search::Search { .. }) => "search_sessions",
        Request::Session(Session::LastAssistant { .. }) => "session_last_assistant",
        Request::Session(Session::Attachment { .. }) => "session_attachment",
        Request::Session(Session::Resolve { .. }) => "session_resolve",
        Request::Session(Session::Status { .. }) => "session_status",
        Request::Session(Session::WatchSnapshot { .. }) => "session_watch_snapshot",
        Request::Sessions(Sessions::List { .. }) => "session_list",
        Request::Sessions(Sessions::Inventory { .. }) => "session_inventory",
        Request::Export(Export::Export { options, .. }) if options.observation_only => "session_observation",
        Request::Export(_) => "session_export",
        Request::Discover(Discover::Projects { .. }) => "discover_projects",
        Request::Discover(Discover::Models { .. }) => "discover_models",
        Request::Discover(Discover::ModelQuotas { .. }) => "discover_model_quotas",
        Request::Discover(Discover::Nodes {}) => "discover_nodes",
        Request::Discover(Discover::Instances { .. }) => "discover_instances",
        Request::Discover(Discover::Extensions { .. }) => "discover_extensions",
        Request::Deliver(Deliver::Session { .. }) => "deliver_message",
        Request::Deliver(Deliver::Receipt { .. }) => "deliver_receipt",
        _ => request.diagnostic_group(),
    }
}

impl NativeServer {
    pub(super) async fn call_application_with_method(
        &self,
        application: &Arc<dyn ApplicationPort>,
        request: catalog::Dispatched,
        method: Option<&str>,
    ) -> Option<CallToolResult> {
        let last = message_last(&request.request);
        let coordination = match &request.request {
            catalog::Request::Coordination { name, .. } => Some(*name),
            _ => None,
        };
        self.call_application_inner(application, request, method).await.map(|result| {
            let result = trim_message_result(result, last);
            match coordination { Some(tool) => compact_coordination_receipt(result, tool), None => result }
        })
    }

    async fn call_application_inner(
        &self,
        application: &Arc<dyn ApplicationPort>,
        request: catalog::Dispatched,
        method: Option<&str>,
    ) -> Option<CallToolResult> {
        // These owner-policy operations use verified configuration only, so
        // discovery remains available even when this owner's adapter is busy.
        let local_discovery = matches!(
            &request.request,
            catalog::Request::Discover(
                catalog::Discover::Nodes {} | catalog::Discover::Instances { .. }
            )
        );
        let Some(isolation) = self.isolation.as_ref().filter(|_| !local_discovery) else {
            return application.call(&self.identity, request.request).await;
        };
        if matches!(
            &request.request,
            catalog::Request::Workflow(
                catalog::Workflow::Save { .. }
                    | catalog::Workflow::Get { .. }
                    | catalog::Workflow::List { .. }
                    | catalog::Workflow::Status { .. }
                    | catalog::Workflow::Resume { .. }
                    | catalog::Workflow::Answer { .. }
                    | catalog::Workflow::Artifact { .. }
                    | catalog::Workflow::Cancel { .. }
            ) | catalog::Request::JobGet(_)
                | catalog::Request::JobList(_)
        ) {
            let save = matches!(
                &request.request,
                catalog::Request::Workflow(catalog::Workflow::Save { .. })
            );
            let (slots, busy) = if save {
                (&isolation.workflow_saves, "workflow_save_busy")
            } else {
                (&isolation.workflow_controls, "workflow_control_busy")
            };
            let Ok(permit) = slots.clone().try_acquire_owned() else {
                return Some(CallToolResult::structured_error(
                    json!({"code":busy,"effect":"none"}),
                ));
            };
            let read = request.access == catalog::Access::Read;
            let timeout = if read {
                isolation.read_timeout
            } else {
                isolation.mutation_timeout
            };
            let application = application.clone();
            let identity = self.identity.clone();
            let runtime = tokio::runtime::Handle::current();
            let mut task = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                runtime.block_on(application.call(&identity, request.request))
            });
            let code = match tokio::time::timeout(timeout, &mut task).await {
                Ok(Ok(result)) => return result,
                Ok(Err(_)) => "owner_worker_unavailable",
                Err(_) => {
                    task.abort(); // Already running workers keep their permits until they exit.
                    if read {
                        "owner_read_timeout"
                    } else {
                        "owner_response_timeout"
                    }
                }
            };
            return Some(CallToolResult::structured_error(
                json!({"code":code,"effect":if read { "none" } else { "unknown" }}),
            ));
        }
        if request_lane(&request) == RequestLane::CoordinationRead {
            let Ok(permit) = isolation.coordination_reads.clone().try_acquire_owned() else {
                return Some(CallToolResult::structured_error(
                    json!({"code":"coordination_read_busy","effect":"none"}),
                ));
            };
            let application = application.clone();
            let identity = self.identity.clone();
            let runtime = tokio::runtime::Handle::current();
            let task = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                runtime.block_on(application.call(&identity, request.request))
            });
            return match tokio::time::timeout(Duration::from_secs(15), task).await {
                Ok(Ok(result)) => result,
                Ok(Err(_)) => Some(CallToolResult::structured_error(
                    json!({"code":"coordination_read_unavailable","effect":"none"}),
                )),
                Err(_) => Some(CallToolResult::structured_error(
                    json!({"code":"coordination_read_timeout","effect":"none"}),
                )),
            };
        }
        if matches!(
            &request.request,
            catalog::Request::Session(catalog::Session::Resolve { .. })
        ) {
            // Registry lookups check scope without entering a native adapter.
            let Ok(permit) = isolation.registry_reads.clone().try_acquire_owned() else {
                return Some(CallToolResult::structured_error(
                    json!({"code":"registry_busy","effect":"none"}),
                ));
            };
            let application = application.clone();
            let identity = self.identity.clone();
            let runtime = tokio::runtime::Handle::current();
            return tokio::task::spawn_blocking(move || {
                let _permit = permit;
                runtime.block_on(application.call(&identity, request.request))
            })
            .await
            .unwrap_or_else(|_| {
                Some(CallToolResult::structured_error(
                    json!({"code":"registry_unavailable","effect":"none"}),
                ))
            });
        }
        let read = request.access == catalog::Access::Read;
        let operation = internal_operation(&request.request);
        let failure = |code, delay| read_failure::reply(self.owner_label.as_deref(), code, delay, operation);
        if read && let Some(delay) = isolation.retry_after.lock().unwrap()
            .and_then(|until| until.checked_duration_since(std::time::Instant::now())) {
            return Some(failure("owner_read_cooling_down", delay));
        }
        let started = tokio::time::Instant::now();
        let list_permit = if matches!(&request.request, catalog::Request::Sessions(catalog::Sessions::List { panel_snapshot: true, .. })) {
            if let Some(slots) = &self.node_list_slots {
                match tokio::time::timeout_at(started + isolation.read_timeout, slots.clone().acquire_owned()).await {
                    Ok(Ok(permit)) => Some(permit),
                    _ => return Some(failure("owner_queue_timeout", Duration::from_millis(250))),
                }
            } else { None }
        } else { None };
        let read_timeout = match &request.request {
            catalog::Request::Search(catalog::Search::Indexed(input))
                if input.mode != catalog::SearchMode::Exact =>
            {
                isolation.read_timeout + crate::rag::SEARCH_TIMEOUT
            }
            _ => isolation.read_timeout,
        };
        let admission = CreateAdmission {
            isolation: isolation.clone(),
            node_slots: self.node_slots.clone(),
            read_slots: self.node_read_slots.clone().filter(|_| read),
            label: AdmissionLabel {
                owner: self.owner_label.clone(),
                caller: match self.identity.caller() {
                    Caller::Principal(p) => Some(p.id.0.clone()),
                    _ => None,
                },
                method: method.unwrap_or_else(|| internal_operation(&request.request)).to_owned(),
            },
        };
        let read_deadline = started + read_timeout;
        let session_search = matches!(
            &request.request,
            catalog::Request::Search(catalog::Search::Search { .. })
        );
        let fresh_create = matches!(
            &request.request,
            catalog::Request::Create(catalog::Create::Create { .. })
        );
        let queue_create = self.create_queue_app.is_some() && fresh_create;
        // Both admission paths now attach retries to the same reserved ticket.
        let slots = admission.try_acquire();
        let (permit, node_permit, read_permit) = match slots {
            Ok(permits) => permits,
            Err(_) if queue_create => {
                let Ok(preflight) = isolation.create_preflights.clone().try_acquire_owned() else {
                    return Some(CallToolResult::structured_error(
                        json!({"code":"owner_queue_full","effect":"none"}),
                    ));
                };
                let application = self.create_queue_app.as_ref().unwrap().clone();
                let identity = self.identity.clone();
                let runtime = tokio::runtime::Handle::current();
                return tokio::task::spawn_blocking(move || {
                    let _preflight = preflight;
                    runtime.block_on(
                        QUEUED_CREATE
                            .scope((admission, None), application.call(&identity, request.request)),
                    )
                })
                .await
                .unwrap_or_else(|_| {
                    Some(CallToolResult::structured_error(
                        json!({"code":"create_queue_unavailable","effect":"unknown"}),
                    ))
                });
            }
            Err(_)
                if self.saturated_stop_hold
                    && matches!(&request.request, catalog::Request::Stop(_)) =>
            {
                // Persist the scoped hold without issuing a native interrupt.
                let Ok(permit) = isolation.stop_holds.clone().try_acquire_owned() else {
                    return Some(CallToolResult::structured_error(
                        json!({"code":"stop_hold_busy","effect":"none"}),
                    ));
                };
                let application = application.clone();
                let identity = self.identity.clone();
                let runtime = tokio::runtime::Handle::current();
                let job = tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    runtime.block_on(
                        HOLD_ONLY_STOP.scope((), application.call(&identity, request.request)),
                    )
                });
                return match tokio::time::timeout(isolation.mutation_timeout, job).await {
                    Ok(Ok(reply)) => reply,
                    _ => Some(CallToolResult::structured_error(
                        json!({"code":"stop_hold_unconfirmed","effect":"unknown"}),
                    )),
                };
            }
            Err(_)
                if method.is_some() && !matches!(&request.request, catalog::Request::Stop(_)) =>
            {
                let Ok(_waiting) = isolation.waiters.clone().try_acquire_owned() else {
                    return Some(failure("owner_queue_full", Duration::from_millis(250)));
                };
                let Ok(permits) = tokio::time::timeout_at(
                    started + isolation.read_timeout,
                    admission.acquire_permits(),
                )
                .await
                else {
                    return Some(failure("owner_queue_timeout", Duration::from_millis(250)));
                };
                permits
            }
            Err(code) => {
                if code == "owner_busy" {
                    let active = isolation.active.lock().unwrap();
                    let holders: Vec<_> = active
                        .values()
                        .map(|label| json!({"method":label.method, "caller":label.caller}))
                        .collect();
                    return Some(CallToolResult::structured_error(
                        json!({"code":code,"effect":"none","retry_after_ms":250,"holders":holders}),
                    ));
                }
                if code == "node_busy" {
                    return Some(CallToolResult::structured_error(
                        json!({
                            "code": code,
                            "effect": "none",
                            "retry_after_ms": 250,
                            "message": "the target connection is busy; retry the same request after retry_after_ms",
                        }),
                    ));
                }
                return Some(CallToolResult::structured_error(
                    json!({"code":code,"effect":"none"}),
                ));
            }
        };
        let application = application.clone();
        let identity = self.identity.clone();
        let runtime = tokio::runtime::Handle::current();
        let mut active = ActiveRequest::new(
            (permit, node_permit, read_permit),
            admission.label.clone(),
            isolation.clone(),
        );
        active.list_permit = list_permit;
        let active = Arc::new(active);
        let (_search_caller, search_budget) = if read && session_search {
            let (caller, budget) = SearchBudget::new(read_deadline.into_std());
            (Some(caller), Some(budget))
        } else {
            (None, None)
        };
        let mut task = tokio::task::spawn_blocking(move || {
            // Admission follows the actual worker. The search cooperates with
            // cancellation; abandoning a submitted mutation never cancels it.
            let call = ACTIVE_REQUEST.scope(active.clone(), async {
                application.call(&identity, request.request).await
            });
            let result = if let Some(budget) = search_budget.as_ref() {
                runtime.block_on(SEARCH_BUDGET.scope(budget.clone(), async {
                    crate::search::deadline::SESSION_SEARCH.scope(
                        read_deadline.into_std(), budget.run_while_live(call),
                    ).await.flatten()
                }))
            } else if fresh_create {
                let deadline = started + Duration::from_secs(35);
                runtime.block_on(QUEUED_CREATE.scope((admission, Some(deadline)), call))
            } else {
                runtime.block_on(call)
            };
            if let Some(reason) = search_budget.as_ref().and_then(SearchBudget::stop_reason) {
                active.set_reason(reason);
                return None; // The caller has gone, or the outer timer returns the deadline error.
            }
            active.set_reason(match &result {
                Some(reply) if reply.is_error != Some(true) => "completed",
                Some(_) => "error",
                None => "unsupported",
            });
            if let Some(reply) = result.as_ref().filter(|reply| reply.is_error == Some(true)) {
                active.set_error_code(reply);
            }
            result
        });
        let result = if read {
            match tokio::time::timeout_at(read_deadline, &mut task).await {
                Ok(result) if !session_search || tokio::time::Instant::now() < read_deadline => result,
                _ => {
                    if session_search {
                        task.abort(); // Queued workers need not start after the deadline.
                    }
                    *isolation.retry_after.lock().unwrap() =
                        Some(std::time::Instant::now() + isolation.read_timeout);
                    return Some(failure(crate::search::deadline::TIMEOUT, isolation.read_timeout));
                }
            }
        } else {
            // Submitted mutations retain their durable receipt and execution
            // guard until the adapter reports its bounded outcome. Never replay.
            match tokio::time::timeout_at(started + isolation.mutation_timeout, &mut task).await {
                Ok(result) => result,
                Err(_) => {
                    task.abort(); // Cancels only work that has not started.
                    return Some(CallToolResult::structured_error(json!({
                        "code":"owner_response_timeout","effect":"unknown","retry":"read_receipt",
                        "message":"Reconcile the original request key with the ledger and native state"
                    })));
                }
            }
        };
        match result {
            Ok(result) => result,
            Err(_) => Some(CallToolResult::structured_error(
                json!({"code":"owner_execution_unavailable","effect":if read {"none"} else {"unknown"},"retryable":false}),
            )),
        }
    }
}

#[cfg(test)]
mod admission_label_tests {
    use super::*;

    struct LabelProbe;
    impl ApplicationPort for LabelProbe {
        fn call<'a>(&'a self, _: &'a ConnectionIdentity, _: catalog::Request) -> ApplicationFuture<'a> {
            Box::pin(async {
                let method = ACTIVE_REQUEST.with(|request| request.label.method.clone());
                Some(CallToolResult::structured(json!({"method":method})))
            })
        }
    }

    #[tokio::test]
    async fn internal_owner_admission_names_the_operation_without_payloads() {
        let app: Arc<dyn ApplicationPort> = Arc::new(LabelProbe);
        let server = NativeServer::with_application(Caller::Unknown, app.clone()).with_owner_isolation();
        for (tool, args, observation, explicit, expected) in [
            ("session_messages", json!({"session_ref":"synthetic-private"}), false, None, "session_messages"),
            ("session_list", json!({}), false, None, "session_list"),
            ("session_status", json!({"session_ref":"synthetic-private","include_limit":true}), false, None, "session_status"),
            ("session_status", json!({"session_ref":"synthetic-private"}), true, None, "session_observation"),
            ("discover_projects", json!({}), false, None, "discover_projects"),
            ("session_messages", json!({"session_ref":"synthetic-private"}), false, Some("explicit_method"), "explicit_method"),
        ] {
            let mut request = catalog::dispatch(tool, args).unwrap();
            if observation { request.request = request.request.into_owner_read(); }
            let reply = server.call_application_with_method(&app, request, explicit).await.unwrap();
            assert_eq!(reply.structured_content.unwrap()["method"], expected, "{tool}");
        }
    }
}


#[cfg(test)]
mod request_lane_tests {
    use super::*;

    #[test]
    fn classifies_coordination_read_adapter_read_and_mutation_separately() {
        let cases = [
            (
                catalog::dispatch("goal_list", json!({})).unwrap(),
                RequestLane::CoordinationRead,
            ),
            (
                catalog::dispatch("mailbox_read", json!({"topic":"fixture"})).unwrap(),
                RequestLane::CoordinationRead,
            ),
            (
                catalog::dispatch("discover_projects", json!({})).unwrap(),
                RequestLane::AdapterRead,
            ),
            (
                catalog::dispatch("goal_set", json!({"me":"fixture"})).unwrap(),
                RequestLane::Mutation,
            ),
        ];
        for (request, expected) in cases {
            assert_eq!(request_lane(&request), expected);
        }
    }
}
