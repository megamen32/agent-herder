use super::*;

pub struct ScopedReadApplication<R> {
    pub(in crate::application::scoped_stop) authority: ScopedAuthority,
    pub(in crate::application::scoped_stop) instance: InstanceRef,
    pub(in crate::application::scoped_stop) grants: Vec<Grant>,
    pub(in crate::application::scoped_stop) reader: Arc<Mutex<R>>,
    pub(in crate::application::scoped_stop) index_observation: IndexObservationSlot,
}
impl<R> ScopedReadApplication<R> {
    pub fn new(
        authority: ScopedAuthority,
        instance: InstanceRef,
        grants: Vec<Grant>,
        reader: R,
    ) -> Self {
        Self {
            authority,
            instance,
            grants,
            reader: Arc::new(Mutex::new(reader)),
            index_observation: IndexObservationSlot::default(),
        }
    }

    pub fn with_index_observation_slot(mut self, slot: IndexObservationSlot) -> Self {
        self.index_observation = slot;
        self
    }

    #[cfg(test)]
    pub(in crate::application::scoped_stop) async fn finish_index_observation(&self) {
        let pending = self.index_observation.0.lock().unwrap().take();
        if let Some(pending) = pending {
            pending.await.unwrap();
        }
    }
}
impl<R: ScopedMessageReader + 'static> ApplicationPort for ScopedReadApplication<R> {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            if let Some(result) = self.authority.indexed_session_call(
                identity,
                &self.grants,
                &self.instance,
                &request,
            ) {
                return Some(result);
            }
            let (session_ref, cursor, attachment) = match request {
                catalog::Request::Session(catalog::Session::Messages {
                    session_ref,
                    cursor,
                    ..
                }) => (session_ref, cursor, None),
                catalog::Request::Session(catalog::Session::Attachment {
                    session_ref,
                    message_id,
                    attachment_id,
                }) => (session_ref, None, Some((message_id, attachment_id))),
                _ => return None,
            };
            // These cursors request the normal first page without indexing side effects.
            let read_only = cursor.as_deref() == Some("message-read-only-v1");
            let file_editor_evidence = cursor.as_deref() == Some(FILE_EDITOR_MESSAGE_CURSOR);
            let cursor = if read_only || file_editor_evidence { None } else { cursor };
            let session = SessionRef(session_ref);
            if identity
                .authorize(
                    &self.grants,
                    &PrivateResource::Session(session.clone()),
                    Action::Read,
                )
                .is_err()
            {
                return Some(CallToolResult::structured_error(
                    json!({"code":"unauthorized","effect":"none"}),
                ));
            }
            let expected_turn = cursor
                .as_deref()
                .and_then(|cursor| {
                    cursor
                        .strip_prefix(crate::workflows::WORKFLOW_TURN_CURSOR)?
                        .strip_prefix(':')
                })
                .filter(|turn| !turn.is_empty());
            let workflow_turn = cursor.as_deref() == Some(crate::workflows::WORKFLOW_TURN_CURSOR)
                || expected_turn.is_some();
            let native_cursor = cursor
                .as_deref()
                .filter(|c| c.len() <= 4096)
                .and_then(|c| c.strip_prefix("message-native-v1:"))
                .and_then(|encoded| URL_SAFE_NO_PAD.decode(encoded).ok())
                .and_then(|decoded| serde_json::from_slice::<(String, String)>(&decoded).ok())
                .filter(|(owner, native)| {
                    owner == &session.0 && !native.is_empty() && native.len() <= 2048
                })
                .map(|(_, native)| native);
            let fragment_cursor = cursor
                .as_deref()
                .filter(|c| c.len() <= 4096)
                .and_then(|c| c.strip_prefix("message-fragment-v1:"))
                .and_then(|encoded| URL_SAFE_NO_PAD.decode(encoded).ok())
                .and_then(|decoded| serde_json::from_slice::<FragmentCursor>(&decoded).ok())
                .filter(|fragment| {
                    fragment.session == session.0
                        && fragment.digest.len() == 43
                        && fragment
                            .native
                            .as_ref()
                            .is_none_or(|native| !native.is_empty() && native.len() <= 2048)
                });
            if cursor.as_deref().is_some_and(|c| {
                !workflow_turn
                    && ((!c.starts_with("message-snapshot-v1:")
                        && native_cursor.is_none()
                        && fragment_cursor.is_none())
                        || c.len() > 4096)
            }) {
                return Some(CallToolResult::structured_error(
                    json!({"code":"unsupported_cursor","effect":"none"}),
                ));
            }
            if let Some(cursor) = cursor
                .as_deref()
                .filter(|_| !workflow_turn && native_cursor.is_none() && fragment_cursor.is_none())
            {
                let valid = cursor
                    .strip_prefix("message-snapshot-v1:")
                    .and_then(|encoded| URL_SAFE_NO_PAD.decode(encoded).ok())
                    .and_then(|decoded| serde_json::from_slice::<(String, usize)>(&decoded).ok())
                    .is_some_and(|(snapshot, offset)| {
                        !snapshot.is_empty() && offset > 0 && offset % 100 == 0
                    });
                if !valid {
                    return Some(CallToolResult::structured_error(
                        json!({"code":"unsupported_cursor","effect":"none"}),
                    ));
                }
            }
            let (address, scope) = match self.authority.resolve_session_read(
                identity,
                &self.grants,
                &session,
                &self.instance,
            ) {
                Ok(v) => v,
                Err(_) => {
                    return Some(CallToolResult::structured_error(
                        json!({"code":"scope_unavailable","effect":"none"}),
                    ));
                }
            };
            if file_editor_evidence {
                let page = self
                    .reader
                    .lock()
                    .map_err(|_| ())
                    .and_then(|mut reader| reader.read_file_editor_messages(&address));
                return Some(match page {
                    Ok(page) => CallToolResult::structured(json!({"session_ref":session.0,"page":page})),
                    Err(_) => CallToolResult::structured_error(
                        json!({"code":"source_unavailable","effect":"none"}),
                    ),
                });
            }
            let index_revision = self
                .authority
                .message_observation_revision(identity, &self.grants, &session, &self.instance)
                .ok()
                .filter(|_| !read_only);
            if workflow_turn {
                use crate::workflows::{WorkflowReadError, codex_ask_observation};
                let reader = Arc::clone(&self.reader);
                let expected_turn = expected_turn.map(str::to_owned);
                let index_authority = self.authority.clone();
                let index_identity = identity.clone();
                let index_grants = self.grants.clone();
                let index_instance = self.instance.clone();
                let result = tokio::task::spawn_blocking(move || {
                    let mut reader = reader.lock().map_err(|_| WorkflowReadError::ConnectionUnavailable)?;
                    Ok(match reader.read_workflow_turn(&address, expected_turn.as_deref())? {
                        Some(turn) => {
                            let rows = crate::search::observation::codex_turns(&turn);
                            if let Some(expected) = &index_revision {
                                let _ = index_authority.enrich_session_messages_at(&index_identity, &index_grants, &session, &index_instance, &rows, expected);
                            }
                            let observation = codex_ask_observation(&turn, expected_turn.as_deref(), None);
                            json!({"workflow_turn":turn["turns"][0]["id"],"observation":observation})
                        }
                        None => {
                            let page = reader.read_turn_messages(&address, expected_turn.as_deref()).map_err(|_| WorkflowReadError::ConnectionUnavailable)?;
                            let rows = page["messages"].as_array().map(|rows| crate::search::observation::message_observations(rows)).unwrap_or_default();
                            if let Some(expected) = &index_revision {
                                let _ = index_authority.observe_message_observations_at(&index_identity, &index_grants, &session, &index_instance, &rows, page["complete"] == true, expected);
                            }
                            json!({"session_ref":session.0,"page":page})
                        },
                    })
                }).await.unwrap_or(Err(WorkflowReadError::ConnectionUnavailable));
                return Some(match result {
                    Ok(mut data) => {
                        if data.get("page").is_some() {
                            data["page"] =
                                crate::search::observation::public_page(data["page"].take());
                        }
                        CallToolResult::structured(data)
                    }
                    Err(error) => CallToolResult::structured_error(
                        json!({"code":error.code(),"effect":"none"}),
                    ),
                });
            }
            let index_changed = std::cell::Cell::new(false);
            let observe_rows = |rows: &[crate::search::observation::ObservedMessage], complete| {
                if let Some(expected) = &index_revision {
                    index_changed.set(
                        self.authority
                            .observe_message_observations_at(
                                identity,
                                &self.grants,
                                &session,
                                &self.instance,
                                rows,
                                complete,
                                expected,
                            )
                            .is_ok_and(|changed| changed > 0),
                    );
                }
            };
            let observe_page = |page: &Value, complete| {
                if let Some(rows) = page["messages"].as_array() {
                    observe_rows(
                        &crate::search::observation::message_observations(rows),
                        complete,
                    );
                }
            };
            if let Some(native_cursor) = native_cursor {
                let result = self.reader.lock().map_err(|_| ()).and_then(|mut reader| {
                    let page = reader
                        .read_native_page(&address, &native_cursor)?
                        .ok_or(())?;
                    let current = self
                        .authority
                        .resolve_session_read(identity, &self.grants, &session, &self.instance)
                        .map_err(|_| ())?
                        .0;
                    if current != address {
                        return Err(());
                    }
                    observed_native_page(&session, page, Some(&native_cursor), None, |page| {
                        observe_page(page, false)
                    })
                });
                return Some(match result {
                    Ok(data) => CallToolResult::structured(data),
                    Err(_) => CallToolResult::structured_error(
                        json!({"code":"source_unavailable","effect":"none"}),
                    ),
                });
            }
            if let Some(fragment) = fragment_cursor {
                let result = self.reader.lock().map_err(|_| ()).and_then(|mut reader| {
                    if !reader.supports_native_pagination() {
                        return Err(());
                    }
                    let page = match fragment.native.as_deref() {
                        Some(cursor) => reader.read_native_page(&address, cursor)?.ok_or(())?,
                        None => reader.read_messages(&address)?,
                    };
                    let current = self
                        .authority
                        .resolve_session_read(identity, &self.grants, &session, &self.instance)
                        .map_err(|_| ())?
                        .0;
                    if current != address {
                        return Err(());
                    }
                    let source = fragment.native.clone();
                    observed_native_page(
                        &session,
                        page,
                        source.as_deref(),
                        Some(fragment),
                        |page| observe_page(page, false),
                    )
                });
                return Some(match result {
                    Ok(data) => CallToolResult::structured(data),
                    Err(_) => CallToolResult::structured_error(
                        json!({"code":"source_unavailable","effect":"none"}),
                    ),
                });
            }
            let normal_page = cursor.is_none() && attachment.is_none();
            let result = self.reader.lock().map_err(|_| ()).and_then(|mut reader| {
                if let Some((message, file)) = attachment {
                    let data = reader.read_attachment(&address, &message, &file)?;
                    Ok(json!({"session_ref":session.0,"message_id":message,"attachment_id":file,
                        "name":data.name,"mime_type":data.mime_type,"data_base64":data.data_base64}))
                } else {
                    let initial = if cursor.is_none() { Some(reader.read_messages(&address)?) } else { None };
                    if let Some(page) = initial.as_ref().filter(|page| page["next_cursor"].is_null()) {
                        if serde_json::to_vec(&page["messages"]).map_err(|_| ())?.len() > 16 * 1024 * 1024 {
                            if !reader.supports_native_pagination() { return Err(()); }
                            let current = self.authority.resolve_session_read(identity, &self.grants, &session, &self.instance).map_err(|_| ())?.0;
                            if current != address { return Err(()); }
                            return observed_native_page(&session, page.clone(), None, None, |page| observe_page(page, false));
                        }
                        observe_page(page, page["complete"] != false);
                        return Ok(json!({"session_ref":session.0,"page":page}));
                    }
                    let snapshot = match reader.read_message_snapshot(&address) {
                        Ok(snapshot) => snapshot,
                        Err(()) if cursor.is_none() && reader.supports_native_pagination() => {
                            let current = self.authority.resolve_session_read(identity, &self.grants, &session, &self.instance).map_err(|_| ())?.0;
                            if current != address { return Err(()); }
                            let page = initial.ok_or(())?;
                            return observed_native_page(&session, page, None, None, |page| observe_page(page, false));
                        }
                        Err(()) => return Err(()),
                    };
                    if let Some(messages) = snapshot {
                    let principal = match identity.caller() { crate::auth::identity::Caller::Principal(p) => &p.id.0, _ => return Err(()) };
                    let snapshot = URL_SAFE_NO_PAD.encode(Sha256::digest(json!([principal, &address, &session.0, &messages]).to_string().as_bytes()));
                    let offset = if let Some(cursor) = cursor.as_deref() {
                        let parsed = cursor.strip_prefix("message-snapshot-v1:")
                            .and_then(|encoded| URL_SAFE_NO_PAD.decode(encoded).ok())
                            .and_then(|decoded| serde_json::from_slice::<(String, usize)>(&decoded).ok());
                        let Some((saved, offset)) = parsed else { return Ok(json!({"code":"unsupported_cursor","effect":"none"})); };
                        if saved != snapshot || offset == 0 || offset >= messages.len() || offset % 100 != 0 { return Ok(json!({"code":"unsupported_cursor","effect":"none"})); }
                        offset
                    } else { 0 };
                    let end = offset.saturating_add(100).min(messages.len());
                    let next = (end < messages.len()).then(|| format!("message-snapshot-v1:{}", URL_SAFE_NO_PAD.encode(json!([snapshot, end]).to_string())));
                    let current = self.authority.resolve_session_read(identity, &self.grants, &session, &self.instance).map_err(|_| ())?.0;
                    if current != address { return Err(()); }
                    let rows = crate::search::observation::message_observations(&messages);
                    observe_rows(&rows, true);
                    Ok(json!({"session_ref":session.0,"page":{"messages":&messages[offset..end],"next_cursor":next,"backwards_cursor":null,"complete":next.is_none()}}))
                    } else if cursor.is_some() {
                        Ok(json!({"code":"unsupported_cursor","effect":"none"}))
                    } else {
                        let page = initial.ok_or(())?;
                        observe_page(&page, false);
                        Ok(json!({"session_ref":session.0,"page":page}))
                    }
                }
            });
            let has_page = result.as_ref().is_ok_and(|data| data.get("page").is_some());
            let changed = index_changed.get();
            let needs_completion = !read_only
                && should_read_index_completion(has_page, changed)
                && self.authority.needs_completion_observation(
                    identity,
                    &self.grants,
                    &session,
                    &self.instance,
                );
            if should_schedule_index_observation(has_page, changed, needs_completion) {
                let reader = Arc::clone(&self.reader);
                let authority = self.authority.clone();
                let identity = identity.clone();
                let grants = self.grants.clone();
                let instance = self.instance.clone();
                let observation_address = address.clone();
                let observation_session = session.clone();
                schedule_index_observation(&self.index_observation.0, move |deadline| {
                    let observed = (|| {
                        let mut reader = reader.try_lock().ok()?;
                        let revision = authority
                            .message_observation_revision(&identity, &grants, &observation_session, &instance)
                            .ok()?;
                        let thread = reader.read_index_observation(&observation_address, deadline).ok()??;
                        Some((thread, revision))
                    })();
                    if let Some((thread, revision)) = observed {
                        let rows = crate::search::observation::codex_turns(&thread);
                        let _ = authority.enrich_session_messages_at(
                            &identity, &grants, &observation_session, &instance, &rows, &revision,
                        );
                    }
                });
            }
            match result {
                Ok(data) if data.get("code").is_some() => {
                    Some(CallToolResult::structured_error(data))
                }
                Ok(mut data) => {
                    if data.get("page").is_some() {
                        if normal_page
                            && let Some(wait) = super::super::session_recovery::observed_quota::project(
                                &self.authority, identity, &self.grants, &session, &address, &scope)
                        {
                            data["quota_stop"] = wait;
                        }
                        data["page"] = crate::search::observation::public_page(data["page"].take());
                    }
                    Some(CallToolResult::structured(data))
                }
                Err(_) => Some(CallToolResult::structured_error(
                    json!({"code":"source_unavailable","effect":"none"}),
                )),
            }
        })
    }
}
