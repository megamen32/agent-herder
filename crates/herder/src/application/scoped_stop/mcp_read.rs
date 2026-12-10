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
use rmcp::model::CallToolResult;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};

/// Trusted composition supplies a reader for exactly the selected instance.
pub trait ScopedMessageReader: Send {
    fn read_messages(&mut self, address: &SessionAddress) -> Result<Value, ()>;
    /// Internal bounded completion metadata; never added to public message pages.
    fn read_index_observation(&mut self, _address: &SessionAddress) -> Result<Option<Value>, ()> {
        Ok(None)
    }
    fn read_message_snapshot(&mut self, _address: &SessionAddress) -> Result<Option<Vec<Value>>, ()> {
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
impl ScopedMessageReader for CodexReader {
    fn read_index_observation(&mut self, address: &SessionAddress) -> Result<Option<Value>, ()> {
        if self.instance_id() != address.instance.instance_id { return Err(()); }
        self.read_thread_with_turns(&address.native_session_id).map(Some).map_err(|_| ())
    }
    fn read_message_snapshot(&mut self, address: &SessionAddress) -> Result<Option<Vec<Value>>, ()> {
        if self.instance_id() != address.instance.instance_id { return Err(()); }
        let scan = |reader: &mut Self| -> Result<Vec<Value>, ()> {
            let mut messages = Vec::new();
            let mut cursor: Option<String> = None;
            let mut seen = std::collections::HashSet::new();
            let mut ids = std::collections::HashSet::new();
            let mut bytes = 0usize;
            for _ in 0..1000 {
                let page = reader.list_messages(&address.native_session_id, cursor.as_deref(), 100).map_err(|_| ())?;
                for message in page.data {
                    if !ids.insert((message.turn_id.clone(), message.id.clone())) { return Err(()); }
                    let row = json!({"id":message.id,"turn_id":message.turn_id,"role":match message.role {NativeMessageRole::User=>"user",NativeMessageRole::Assistant=>"assistant"},"text":message.text});
                    bytes = bytes.checked_add(row.to_string().len()).ok_or(())?;
                    if bytes > 16 * 1024 * 1024 { return Err(()); }
                    messages.push(row);
                }
                match page.next_cursor {
                    None => return Ok(messages),
                    Some(next) if !next.is_empty() && seen.insert(next.clone()) => cursor = Some(next),
                    _ => return Err(()),
                }
            }
            Err(())
        };
        let first = scan(self)?;
        if first != scan(self)? { return Err(()); }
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
            if let Some(result) = self.authority.indexed_session_call(identity, &self.grants, &self.instance, &request) {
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
            if cursor.as_deref().is_some_and(|c| !workflow_turn && (!c.starts_with("message-snapshot-v1:") || c.len() > 4096)) {
                return Some(CallToolResult::structured_error(
                    json!({"code":"unsupported_cursor","effect":"none"}),
                ));
            }
            if let Some(cursor) = cursor.as_deref().filter(|_| !workflow_turn) {
                let valid = cursor.strip_prefix("message-snapshot-v1:")
                    .and_then(|encoded| URL_SAFE_NO_PAD.decode(encoded).ok())
                    .and_then(|decoded| serde_json::from_slice::<(String, usize)>(&decoded).ok())
                    .is_some_and(|(snapshot, offset)| !snapshot.is_empty() && offset > 0 && offset % 100 == 0);
                if !valid {
                    return Some(CallToolResult::structured_error(json!({"code":"unsupported_cursor","effect":"none"})));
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
                            let _ = index_authority.enrich_session_messages(&index_identity, &index_grants, &session, &index_instance, &rows);
                            let observation = codex_ask_observation(&turn, expected_turn.as_deref(), None);
                            json!({"workflow_turn":turn["turns"][0]["id"],"observation":observation})
                        }
                        None => {
                            let page = reader.read_messages(&address).map_err(|_| WorkflowReadError::ConnectionUnavailable)?;
                            let rows = page["messages"].as_array().map(|rows| crate::search::observation::message_observations(rows)).unwrap_or_default();
                            let _ = index_authority.observe_message_observations(&index_identity, &index_grants, &session, &index_instance, &rows, page["complete"] == true);
                            json!({"session_ref":session.0,"page":page})
                        },
                    })
                }).await.unwrap_or(Err(WorkflowReadError::ConnectionUnavailable));
                return Some(match result {
                    Ok(mut data) => {
                        if data.get("page").is_some() {
                            data["page"] = crate::search::observation::public_page(data["page"].take());
                        }
                        CallToolResult::structured(data)
                    },
                    Err(error) => CallToolResult::structured_error(
                        json!({"code":error.code(),"effect":"none"}),
                    ),
                });
            }
            let index_changed = std::cell::Cell::new(false);
            let result = self.reader.lock().map_err(|_| ()).and_then(|mut reader| {
                if let Some((message, file)) = attachment {
                    let data = reader.read_attachment(&address, &message, &file)?;
                    Ok(json!({"session_ref":session.0,"message_id":message,"attachment_id":file,
                        "name":data.name,"mime_type":data.mime_type,"data_base64":data.data_base64}))
                } else {
                    let initial = if cursor.is_none() { Some(reader.read_messages(&address)?) } else { None };
                    if let Some(page) = initial.as_ref().filter(|page| page["next_cursor"].is_null()) {
                        if serde_json::to_vec(&page["messages"]).map_err(|_| ())?.len() > 16 * 1024 * 1024 {
                            return Err(());
                        }
                        let rows = page["messages"].as_array().map(|rows| crate::search::observation::message_observations(rows)).unwrap_or_default();
                        index_changed.set(self.authority.observe_message_observations(identity, &self.grants, &session, &self.instance, &rows, page["complete"] != false).is_ok_and(|changed| changed > 0));
                        return Ok(json!({"session_ref":session.0,"page":page}));
                    }
                    if let Some(messages) = reader.read_message_snapshot(&address)? {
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
                    index_changed.set(self.authority.observe_message_observations(identity, &self.grants, &session, &self.instance, &rows, true).is_ok_and(|changed| changed > 0));
                    Ok(json!({"session_ref":session.0,"page":{"messages":&messages[offset..end],"next_cursor":next,"backwards_cursor":null,"complete":next.is_none()}}))
                    } else if cursor.is_some() {
                        Ok(json!({"code":"unsupported_cursor","effect":"none"}))
                    } else {
                        let page = initial.ok_or(())?;
                        let rows = page["messages"].as_array().map(|rows| crate::search::observation::message_observations(rows)).unwrap_or_default();
                        index_changed.set(self.authority.observe_message_observations(identity, &self.grants, &session, &self.instance, &rows, false).is_ok_and(|changed| changed > 0));
                        Ok(json!({"session_ref":session.0,"page":page}))
                    }
                }
            });
            if result.as_ref().is_ok_and(|data| data.get("page").is_some())
                && (index_changed.get() || self.authority.needs_completion_observation(identity, &self.grants, &session, &self.instance))
                && let Ok(Some(thread)) = self.reader.lock().map_err(|_| ()).and_then(|mut reader| reader.read_index_observation(&address))
            {
                let rows = crate::search::observation::codex_turns(&thread);
                let _ = self.authority.enrich_session_messages(identity, &self.grants, &session, &self.instance, &rows);
            }
            match result {
                Ok(data) if data.get("code").is_some() => Some(CallToolResult::structured_error(data)),
                Ok(mut data) => {
                    if data.get("page").is_some() {
                        data["page"] = crate::search::observation::public_page(data["page"].take());
                    }
                    Some(CallToolResult::structured(data))
                },
                Err(_) => Some(CallToolResult::structured_error(
                    json!({"code":"source_unavailable","effect":"none"}),
                )),
            }
        })
    }
}
