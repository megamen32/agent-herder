//! Read messages only after exact ACL and scoped binding verification.
use crate::{
    adapters::codex::read::{CodexReader, NativeMessageRole},
    application::scoped_stop::ScopedAuthority,
    auth::identity::{Action, ConnectionIdentity, Grant, PrivateResource},
    domain::address::{InstanceRef, SessionAddress, SessionRef},
    mcp::{
        catalog,
        transport::{ApplicationFuture, ApplicationPort},
    },
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rmcp::model::CallToolResult;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const INDEX_OBSERVATION_BUDGET: Duration = Duration::from_millis(250);

fn should_read_index_completion(has_page: bool, index_changed: bool) -> bool {
    has_page && !index_changed
}

fn should_schedule_index_observation(
    has_page: bool,
    index_changed: bool,
    needs_completion: bool,
) -> bool {
    has_page && (index_changed || needs_completion)
}

/// Share one pending enrichment across short-lived applications of one owner.
#[derive(Clone, Default)]
pub struct IndexObservationSlot(Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>);

fn schedule_index_observation(
    pending: &Mutex<Option<tokio::task::JoinHandle<()>>>,
    observe: impl FnOnce(Instant) + Send + 'static,
) {
    let Ok(mut pending) = pending.try_lock() else {
        return;
    };
    if pending.as_ref().is_some_and(|task| !task.is_finished()) {
        return;
    }
    // At most one queued or running task; its before-I/O revision is captured
    // only after it starts. Queueing never holds the reader or delays a page.
    *pending = Some(tokio::task::spawn_blocking(move || {
        observe(Instant::now() + INDEX_OBSERVATION_BUDGET);
    }));
}

/// Trusted composition supplies a reader for exactly the selected instance.
pub trait ScopedMessageReader: Send {
    fn read_messages(&mut self, address: &SessionAddress) -> Result<Value, ()>;
    /// Optional completion metadata must respect the shared absolute deadline.
    /// It is never added to public message pages and may be skipped entirely.
    fn read_index_observation(
        &mut self,
        _address: &SessionAddress,
        _deadline: Instant,
    ) -> Result<Option<Value>, ()> {
        Ok(None)
    }
    fn supports_native_pagination(&self) -> bool {
        false
    }
    fn read_native_page(
        &mut self,
        _address: &SessionAddress,
        _cursor: &str,
    ) -> Result<Option<Value>, ()> {
        Ok(None)
    }
    fn read_message_snapshot(
        &mut self,
        _address: &SessionAddress,
    ) -> Result<Option<Vec<Value>>, ()> {
        Ok(None)
    }
    fn read_workflow_turn(
        &mut self,
        _address: &SessionAddress,
        _expected_turn: Option<&str>,
    ) -> Result<Option<Value>, crate::workflows::WorkflowReadError> {
        Ok(None)
    }
    fn read_attachment(
        &mut self,
        _address: &SessionAddress,
        _message: &str,
        _file: &str,
    ) -> Result<crate::domain::attachment::InlineAttachment, ()> {
        Err(())
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct FragmentCursor {
    session: String,
    native: Option<String>,
    index: usize,
    offset: usize,
    digest: String,
}

fn observed_native_page(
    session: &SessionRef,
    page: Value,
    source: Option<&str>,
    resume: Option<FragmentCursor>,
    observe: impl FnOnce(&Value),
) -> Result<Value, ()> {
    let result = native_page(session, page.clone(), source, resume)?;
    // The observer receives native messages only after cursor validation.
    observe(&page);
    Ok(result)
}

fn native_page(
    session: &SessionRef,
    mut page: Value,
    source: Option<&str>,
    resume: Option<FragmentCursor>,
) -> Result<Value, ()> {
    let bytes = serde_json::to_vec(&page["messages"]).map_err(|_| ())?;
    let next = match page["next_cursor"].as_str() {
        Some(cursor) if !cursor.is_empty() && cursor.len() <= 2048 => Some(format!(
            "message-native-v1:{}",
            URL_SAFE_NO_PAD.encode(json!([session.0, cursor]).to_string())
        )),
        Some(_) => return Err(()),
        None if page["next_cursor"].is_null() => None,
        None => return Err(()),
    };
    if bytes.len() > 16 * 1024 * 1024 || resume.is_some() {
        let digest =
            URL_SAFE_NO_PAD.encode(Sha256::digest(serde_json::to_vec(&page).map_err(|_| ())?));
        let (index, offset) = match resume {
            Some(cursor) if cursor.digest == digest => (cursor.index, cursor.offset),
            Some(_) => return Err(()),
            None => (0, 0),
        };
        let messages = page["messages"].as_array().ok_or(())?;
        let mut message = messages.get(index).cloned().ok_or(())?;
        let text = message["text"].as_str().ok_or(())?;
        if offset > text.len() || !text.is_char_boundary(offset) {
            return Err(());
        }
        let mut end = offset.saturating_add(2 * 1024 * 1024).min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let more_text = end < text.len();
        let fragment = text[offset..end].to_owned();
        let position = if more_text {
            Some((index, end))
        } else if index + 1 < messages.len() {
            Some((index + 1, 0))
        } else {
            None
        };
        let next = match position {
            Some((index, offset)) => Some(format!(
                "message-fragment-v1:{}",
                URL_SAFE_NO_PAD.encode(
                    serde_json::to_vec(&FragmentCursor {
                        session: session.0.clone(),
                        native: source.map(str::to_owned),
                        index,
                        offset,
                        digest,
                    })
                    .map_err(|_| ())?
                )
            )),
            None => next,
        };
        message["text"] = json!(fragment);
        message["fragment"] = json!({"offset":offset,"last":!more_text});
        if serde_json::to_vec(&message).map_err(|_| ())?.len() > 16 * 1024 * 1024 {
            return Err(());
        }
        return Ok(
            json!({"session_ref":session.0,"page":{"messages":[message],"next_cursor":next,"complete":next.is_none(),"consistency":"live"}}),
        );
    }
    page["next_cursor"] = json!(next);
    page["complete"] = json!(next.is_none());
    page["consistency"] = json!("live");
    Ok(json!({"session_ref":session.0,"page":page}))
}
impl ScopedMessageReader for CodexReader {
    fn read_index_observation(
        &mut self,
        address: &SessionAddress,
        deadline: Instant,
    ) -> Result<Option<Value>, ()> {
        if self.instance_id() != address.instance.instance_id {
            return Err(());
        }
        self.read_index_observation_before(&address.native_session_id, deadline)
            .map(Some)
            .map_err(|_| ())
    }
    fn read_message_snapshot(
        &mut self,
        address: &SessionAddress,
    ) -> Result<Option<Vec<Value>>, ()> {
        if self.instance_id() != address.instance.instance_id {
            return Err(());
        }
        let scan = |reader: &mut Self| -> Result<Vec<Value>, ()> {
            let mut messages = Vec::new();
            let mut cursor: Option<String> = None;
            let mut seen = std::collections::HashSet::new();
            let mut ids = std::collections::HashSet::new();
            let mut bytes = 0usize;
            for _ in 0..1000 {
                let page = reader
                    .list_messages(&address.native_session_id, cursor.as_deref(), 100)
                    .map_err(|_| ())?;
                for message in page.data {
                    if !ids.insert((message.turn_id.clone(), message.id.clone())) {
                        return Err(());
                    }
                    let row = json!({"id":message.id,"turn_id":message.turn_id,"role":match message.role {NativeMessageRole::User=>"user",NativeMessageRole::Assistant=>"assistant"},"text":message.text});
                    bytes = bytes.checked_add(row.to_string().len()).ok_or(())?;
                    if bytes > 16 * 1024 * 1024 {
                        return Err(());
                    }
                    messages.push(row);
                }
                match page.next_cursor {
                    None => return Ok(messages),
                    Some(next) if !next.is_empty() && seen.insert(next.clone()) => {
                        cursor = Some(next)
                    }
                    _ => return Err(()),
                }
            }
            Err(())
        };
        let first = scan(self)?;
        if first != scan(self)? {
            return Err(());
        }
        Ok(Some(first))
    }
    fn read_workflow_turn(
        &mut self,
        address: &SessionAddress,
        expected_turn: Option<&str>,
    ) -> Result<Option<Value>, crate::workflows::WorkflowReadError> {
        if self.instance_id() != address.instance.instance_id {
            return Err(crate::workflows::WorkflowReadError::Unauthorized);
        }
        CodexReader::read_workflow_turn(self, &address.native_session_id, expected_turn)
            .map(Some)
            .map_err(crate::workflows::workflow_read_error)
    }

    fn read_messages(&mut self, address: &SessionAddress) -> Result<Value, ()> {
        if self.instance_id() != address.instance.instance_id {
            return Err(());
        }
        let page = self
            .list_messages(&address.native_session_id, None, 100)
            .map_err(|_| ())?;
        let messages:Vec<_>=page.data.into_iter().map(|m|json!({"id":m.id,"turn_id":m.turn_id,"role":match m.role {NativeMessageRole::User=>"user",NativeMessageRole::Assistant=>"assistant"},"text":m.text})).collect();
        Ok(
            json!({"messages":messages,"next_cursor":page.next_cursor,"backwards_cursor":page.backwards_cursor}),
        )
    }
}
pub struct ScopedReadApplication<R> {
    authority: ScopedAuthority,
    instance: InstanceRef,
    grants: Vec<Grant>,
    reader: Arc<Mutex<R>>,
    index_observation: IndexObservationSlot,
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
    pub(super) async fn finish_index_observation(&self) {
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
                }) => (session_ref, cursor, None),
                catalog::Request::Session(catalog::Session::Attachment {
                    session_ref,
                    message_id,
                    attachment_id,
                }) => (session_ref, None, Some((message_id, attachment_id))),
                _ => return None,
            };
            // This cursor requests the normal first page without indexing side effects.
            let read_only = cursor.as_deref() == Some("message-read-only-v1");
            let cursor = if read_only { None } else { cursor };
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
            let (address, _) = match self.authority.resolve_session_read(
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
            if read_only {
                let result = self.reader.lock().map_err(|_| ()).and_then(|mut reader| {
                    let messages = reader.read_message_snapshot(&address)?.ok_or(())?;
                    if serde_json::to_vec(&messages).map_err(|_| ())?.len() > 16 * 1024 * 1024 {
                        return Err(());
                    }
                    let current = self.authority.resolve_session_read(identity, &self.grants, &session, &self.instance).map_err(|_| ())?.0;
                    if current != address { return Err(()); }
                    Ok(json!({"session_ref":session.0,"page":{"messages":messages,"next_cursor":null,"complete":true}}))
                });
                return Some(match result {
                    Ok(data) => CallToolResult::structured(data),
                    Err(_) => CallToolResult::structured_error(json!({"code":"source_unavailable","effect":"none"})),
                });
            }
            let index_revision = self.authority.message_observation_revision(identity, &self.grants, &session, &self.instance).ok().filter(|_| !read_only);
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
                            let page = reader.read_messages(&address).map_err(|_| WorkflowReadError::ConnectionUnavailable)?;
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
            let needs_completion = !read_only && should_read_index_completion(has_page, changed)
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
                schedule_index_observation(&self.index_observation.0, move |deadline| {
                    let observed = (|| {
                        let mut reader = reader.try_lock().ok()?;
                        let revision = authority
                            .message_observation_revision(&identity, &grants, &session, &instance)
                            .ok()?;
                        let thread = reader.read_index_observation(&address, deadline).ok()??;
                        Some((thread, revision))
                    })();
                    if let Some((thread, revision)) = observed {
                        let rows = crate::search::observation::codex_turns(&thread);
                        let _ = authority.enrich_session_messages_at(
                            &identity, &grants, &session, &instance, &rows, &revision,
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

#[cfg(test)]
mod native_observation_tests {
    use super::*;

    #[test]
    fn optional_completion_read_preserves_short_circuit_policy() {
        for (page, changed, expected) in [
            (false, false, false),
            (false, true, false),
            (true, false, true),
            (true, true, false),
        ] {
            assert_eq!(should_read_index_completion(page, changed), expected);
        }
    }

    #[test]
    fn optional_observation_scheduling_policy_is_pure() {
        for (page, changed, completion, expected) in [
            (false, false, false, false),
            (false, false, true, false),
            (false, true, false, false),
            (false, true, true, false),
            (true, false, false, false),
            (true, false, true, true),
            (true, true, false, true),
            (true, true, true, true),
        ] {
            assert_eq!(
                should_schedule_index_observation(page, changed, completion),
                expected,
                "page={page} changed={changed} completion={completion}"
            );
        }
    }

    #[tokio::test]
    async fn optional_observation_has_one_pending_slot_and_does_not_queue_repeats() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let pending = Mutex::new(None);
        let calls = Arc::new(AtomicUsize::new(0));
        let (entered, started) = tokio::sync::oneshot::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let first = Arc::clone(&calls);
        schedule_index_observation(&pending, move |_| {
            first.fetch_add(1, Ordering::SeqCst);
            entered.send(()).unwrap();
            blocked.recv_timeout(Duration::from_secs(30)).unwrap();
        });
        started.await.unwrap();
        let second = Arc::clone(&calls);
        schedule_index_observation(&pending, move |_| {
            second.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        release.send(()).unwrap();
        let task = pending.lock().unwrap().take().unwrap();
        task.await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn observation_receives_complete_native_text_before_fragment_presentation() {
        let session = SessionRef("fixture-session".into());
        let text = format!("{}tailneedle", "x".repeat(2 * 1024 * 1024));
        let page = json!({"messages":[{"id":"a","role":"user","text":text}],"next_cursor":null});
        let digest = URL_SAFE_NO_PAD.encode(Sha256::digest(serde_json::to_vec(&page).unwrap()));
        let cursor = FragmentCursor {
            session: session.0.clone(),
            native: None,
            index: 0,
            offset: 0,
            digest,
        };
        let observed = std::cell::RefCell::new(Vec::new());
        let result = observed_native_page(&session, page, None, Some(cursor), |page| {
            *observed.borrow_mut() = crate::search::observation::message_observations(
                page["messages"].as_array().unwrap(),
            );
        })
        .unwrap();
        assert!(observed.borrow()[0].message.text.ends_with("tailneedle"));
        assert!(
            !result["page"]["messages"][0]["text"]
                .as_str()
                .unwrap()
                .contains("tailneedle")
        );
        assert_eq!(result["page"]["messages"][0]["fragment"]["offset"], 0);
        assert!(
            result["page"]["next_cursor"]
                .as_str()
                .unwrap()
                .starts_with("message-fragment-v1:")
        );
    }

    #[test]
    fn stale_fragment_does_not_observe_changed_native_page() {
        let session = SessionRef("fixture-session".into());
        let page = json!({"messages":[{"id":"a","role":"user","text":"changed"}],"next_cursor":null});
        let cursor = FragmentCursor { session: session.0.clone(), native: None, index: 0, offset: 0, digest: "stale".into() };
        let observed = std::cell::Cell::new(false);
        assert!(observed_native_page(&session, page, None, Some(cursor), |_| observed.set(true)).is_err());
        assert!(!observed.get());
    }
}
