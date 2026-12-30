use super::*;
use herder::adapters::ahap_dispatch::local_extensions;

impl ApplicationPort for OwnerApp {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            if let catalog::Request::HumanRequest(op) = request {
                return Some(
                    super::super::owner_opencode::human_request::call(
                        identity,
                        op,
                        &self.policy,
                        &self.authority,
                        SendMode::Queue,
                        self.deliver.as_ref(),
                        self.reader.as_ref(),
                    )
                    .await,
                );
            }
            if let catalog::Request::Session(catalog::Session::Status { session_ref, .. }) = &request {
                return Some(self.status(identity, session_ref).await);
            }
            if let catalog::Request::Session(catalog::Session::Messages {
                session_ref,
                cursor: Some(cursor),
                ..
            }) = &request
                && cursor == "last_assistant"
            {
                let (canonical, address, _) = match super::super::owner_reads::authorize_reference(
                    identity,
                    &self.policy,
                    &self.instance,
                    session_ref,
                ) {
                    Ok(value) => value,
                    Err(code) => {
                        return Some(rmcp::model::CallToolResult::structured_error(
                            json!({"code":code,"effect":"none"}),
                        ));
                    }
                };
                return Some(
                    match self.reader.reader.latest_assistant_message(&address).await {
                        Ok(assistant) => {
                            if !matches!(
                                super::super::owner_reads::authorize_reference(identity, &self.policy, &self.instance, session_ref),
                                Ok((ref current, ref target, _)) if current == &canonical && target == &address
                            ) {
                                return Some(rmcp::model::CallToolResult::structured_error(
                                    json!({"code":"scope_unavailable","effect":"none"}),
                                ));
                            }
                            let messages: Vec<_> = assistant.into_iter().map(|message| json!({
                            "id":message.message_id,"role":"assistant","text":message.text,
                            "time":message.time,"partial":message.partial,"truncated":message.truncated
                        })).collect();
                            rmcp::model::CallToolResult::structured(json!({
                                "session_ref":canonical.0,
                                "page":{"messages":messages,"next_cursor":null,"complete":true}
                            }))
                        }
                        Err(_) => rmcp::model::CallToolResult::structured_error(
                            json!({"code":"source_unavailable","effect":"none"}),
                        ),
                    },
                );
            }
            let mut request = request.into_owner_read();
            if let Some(result) = super::super::owner_reads::indexed_call(
                identity,
                &request,
                &self.policy,
                &self.instance,
            ) {
                return Some(result);
            }
            if let catalog::Request::Session(catalog::Session::Messages { session_ref, .. }) =
                &mut request
            {
                match super::super::owner_reads::authorize_reference(
                    identity,
                    &self.policy,
                    &self.instance,
                    session_ref,
                ) {
                    Ok((canonical, _, _)) => *session_ref = canonical.0,
                    Err(code) => {
                        return Some(rmcp::model::CallToolResult::structured_error(
                            json!({"code":code,"effect":"none"}),
                        ));
                    }
                }
            }
            if matches!(
                &request,
                catalog::Request::Workflow(_) | catalog::Request::Block(_)
            ) {
                return self.workflows.call(identity, request).await;
            }
            if matches!(
                &request,
                catalog::Request::JobList(_)
                    | catalog::Request::JobGet(_)
                    | catalog::Request::JobCancel(_)
            ) {
                if !matches!(identity.caller(), Caller::Principal(p) if p.id == self.policy.principal)
                {
                    return Some(rmcp::model::CallToolResult::structured_error(
                        json!({"code":"unauthorized","effect":"none"}),
                    ));
                }
                return self.workflows.call_jobs(identity, request).await;
            }
            let request = match request {
                catalog::Request::Wait(catalog::Wait::Register {
                    session_ref,
                    request_key,
                    kind,
                    wake_message,
                }) => super::super::owner_launch::wait_registration_automation(
                    &session_ref,
                    &request_key,
                    &kind,
                    &wake_message,
                ),
                request => request,
            };
            if let Some(result) = self.models.call(identity, &request, &self.policy).await {
                return Some(result);
            }
            let capabilities = local_extensions(&self.policy.harness);
            if let Some(result) = super::super::owner_policy::extensions::call(
                identity,
                &request,
                &self.policy,
                &capabilities,
                super::super::owner_policy::extensions::Source::OpenCode(self.interrupt.control.connection()),
            )
            .await
            {
                return Some(result);
            }
            if let catalog::Request::Export(catalog::Export::Export {
                session_ref,
                format,
                options,
            }) = &request
            {
                use rmcp::model::CallToolResult;
                use serde_json::json;
                let read = self.export(identity, session_ref, format, options).await;
                return Some(match read {
                    Ok(v) if v.get("code").is_some() => CallToolResult::structured_error(v),
                    Ok(v) => CallToolResult::structured(v),
                    Err(code) => CallToolResult::structured_error(
                        json!({"code":code,"host":self.instance.node.0}),
                    ),
                });
            }
            if let Some(result) = self.policy.discover_instance(identity, &request, Some(&capabilities), None) {
                return Some(result);
            }
            if matches!(
                &request,
                catalog::Request::Session(catalog::Session::Context { .. })
            ) {
                return super::super::owner_reads::handle(
                    identity,
                    self.authority.caller_session(),
                    &request,
                    &self.policy,
                    &self.instance,
                    &self.workspace,
                    &|_, _| {
                        Err(ReadError(
                            "session context does not read the native adapter".into(),
                        ))
                    },
                );
            }
            if let Some(result) = super::super::owner_reads::native_search_with_inventory(
                identity,
                &request,
                &self.policy,
                &self.workspace,
                |address| {
                    let connection = self.interrupt.control.connection().clone();
                    std::thread::scope(|scope| {
                        scope
                            .spawn(move || {
                                let rt = tokio::runtime::Builder::new_current_thread()
                                    .enable_all()
                                    .build()
                                    .map_err(|e| {
                                        herder::domain::adapter::ReadError(e.to_string())
                                    })?;
                                rt.block_on(async {
                                    OpenCodeSessionReader::new(connection)
                                        .raw_transcript(address)
                                        .await
                                        .map(|(bytes, _)| (bytes, "json-pages"))
                                })
                            })
                            .join()
                            .map_err(|_| {
                                herder::domain::adapter::ReadError("transcript unavailable".into())
                            })?
                    })
                },
                |requested| {
                    let connection = self.interrupt.control.connection().clone();
                    let inventory = thread_block_on(async move {
                        OpenCodeSessionReader::new(connection).search_inventory(requested).await
                    })?;
                    let rows = inventory
                        .sessions
                        .into_iter()
                        .map(|session| json!({"id":session.address.native_session_id,"title":session.title,"cwd":session.directory}))
                        .collect();
                    Ok((rows, inventory.complete))
                },
            ) {
                return Some(result);
            }
            if let Some(result) = super::super::owner_reads::native_opencode_registered_list(
                identity,
                self.authority.caller_session(),
                &request,
                &self.policy,
                OpenCodeSessionReader::new(self.interrupt.control.connection().clone()),
                |known| self.sync_native_inventory(identity.clone(), known),
            )
            .await
            {
                return Some(result);
            }
            if matches!(&request, catalog::Request::Create(_)) {
                return self.create.call(identity, request).await;
            }
            if let catalog::Request::Deliver(operation) = request {
                return super::super::owner_opencode::deliver_to_owner(
                    identity,
                    operation,
                    &self.policy,
                    SendMode::Queue,
                    &self.waits,
                    self.deliver.as_ref(),
                )
                .await;
            }
            if let Some(result) = self.waits.call(identity, request.clone()).await {
                return Some(result);
            }
            if let Some(result) = super::super::owner_registration::call(
                identity,
                &request,
                self.interrupt.as_ref(),
                &self.policy,
                &self.instance,
                &self.authority,
                &self.grants,
            ) {
                return Some(result);
            }
            let session = match &request {
                catalog::Request::Session(
                    catalog::Session::Messages { session_ref, .. }
                    | catalog::Session::Archive { session_ref, .. }
                    | catalog::Session::Unarchive { session_ref, .. },
                )
                | catalog::Request::Stop(catalog::Stop::Stop { session_ref, .. }) => {
                    SessionRef(session_ref.clone())
                }
                _ => return None,
            };
            let Caller::Principal(principal) = identity.caller() else {
                return Some(rmcp::model::CallToolResult::structured_error(
                    json!({"code":"unauthorized","effect":"none"}),
                ));
            };
            let mut grants = self.grants.clone();
            for action in [Action::Read, Action::Write] {
                let grant = match action {
                    Action::Read => {
                        self.policy
                            .session_read_grant(&principal.id, &self.instance, &session)
                    }
                    Action::Write => {
                        self.policy
                            .session_write_grant(&principal.id, &self.instance, &session)
                    }
                    Action::Subscribe => Ok(None),
                };
                match grant {
                    Ok(Some(grant)) => grants.push(grant),
                    Ok(None) => {}
                    Err(_) => {
                        return Some(rmcp::model::CallToolResult::structured_error(
                            json!({"code":"policy_unavailable","effect":"none"}),
                        ));
                    }
                }
            }
            let authority = || {
                ScopedAuthority::new(
                    self.policy.db.clone(),
                    self.policy.gate.clone(),
                    self.policy.generation.clone(),
                )
            };
            match &request {
                catalog::Request::Session(catalog::Session::Archive { session_ref, request_key }) => {
                    Some(self.set_archived(identity, grants, session_ref, request_key, true).await)
                }
                catalog::Request::Session(catalog::Session::Unarchive { session_ref, request_key }) => {
                    Some(self.set_archived(identity, grants, session_ref, request_key, false).await)
                }
                catalog::Request::Session(_) => match authority() {
                    Ok(authority) => {
                        ScopedReadApplication::new(
                            authority,
                            self.instance.clone(),
                            grants,
                            MessageReader(self.messages.clone()),
                        )
                        .call(identity, request)
                        .await
                    }
                    Err(_) => None,
                },
                catalog::Request::Stop(_) => match authority() {
                    Ok(authority) => {
                        ScopedStopApplication::new_with_interrupt(
                            authority,
                            self.instance.clone(),
                            grants,
                            self.interrupt.clone(),
                        )
                        .call(identity, request)
                        .await
                    }
                    Err(_) => None,
                },
                _ => None,
            }
        })
    }
}
