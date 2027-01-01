//! Exact scoped hold through the MCP application boundary.
//!
//! Authentication belongs to ingress; this application never interprets MCP
//! metadata as identity. Native interruption is reported only from the exact
//! Rust owner port and its durable receipt binding.
mod browser_input;
mod session_control;
pub(super) use browser_input::latest_input;
pub(super) mod stall;
#[cfg(test)]
mod tests;
pub use browser_input::BrowserInputInterrupt;
pub use session_control::{BackgroundStop, BoundedSessionStop, NativeStopReport};
use session_control::SessionStopIntent;

use crate::{
    application::scoped_stop::{
        BoundedNativeInterrupt, GateError, InterruptAttempt, InterruptDisposition, ScopedAuthority,
    },
    auth::identity::{Action, Caller, ConnectionIdentity, Grant, PrivateResource},
    domain::address::{InstanceRef, SessionAddress, SessionRef},
    mcp::{
        catalog,
        transport::{ApplicationFuture, ApplicationPort},
    },
};
use rmcp::model::CallToolResult;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::sync::Arc;

/// A scoped hold with optional native capabilities supplied by its owner.
pub struct ScopedStopApplication<C = NoNativeInterrupt> {
    authority: ScopedAuthority,
    instance: InstanceRef,
    grants: Vec<Grant>,
    control: StopControl<C>,
    session_control: Option<Arc<dyn BoundedSessionStop>>,
}
enum StopControl<C> {
    HoldOnly,
    Turn(Arc<C>),
    BrowserInput(Arc<dyn BrowserInputInterrupt>),
}
pub struct NoNativeInterrupt;
impl BoundedNativeInterrupt for NoNativeInterrupt {
    fn interrupt_exact(
        &self,
        _target: &crate::domain::address::SessionAddress,
        _native_turn_id: &str,
    ) -> InterruptAttempt {
        InterruptAttempt::DefinitelyNotSent
    }
}
impl ScopedStopApplication<NoNativeInterrupt> {
    /// The instance and grants come from server policy, never from a request.
    pub fn new(authority: ScopedAuthority, instance: InstanceRef, grants: Vec<Grant>) -> Self {
        Self {
            authority,
            instance,
            grants,
            control: StopControl::HoldOnly,
            session_control: None,
        }
    }

    pub fn new_with_browser_interrupt(
        authority: ScopedAuthority,
        instance: InstanceRef,
        grants: Vec<Grant>,
        control: Arc<dyn BrowserInputInterrupt>,
    ) -> Self {
        Self {
            authority,
            instance,
            grants,
            control: StopControl::BrowserInput(control),
            session_control: None,
        }
    }
}
impl<C> ScopedStopApplication<C> {
    /// Enable the exact native interrupt port owned by the Rust composition.
    /// The durable receipt binding is still derived inside this boundary.
    pub fn new_with_interrupt(
        authority: ScopedAuthority,
        instance: InstanceRef,
        grants: Vec<Grant>,
        control: Arc<C>,
    ) -> Self {
        Self {
            authority,
            instance,
            grants,
            control: StopControl::Turn(control),
            session_control: None,
        }
    }

    pub fn with_session_control(mut self, control: Arc<dyn BoundedSessionStop>) -> Self {
        self.session_control = Some(control);
        self
    }
}

enum ExactStop<'a> {
    Hold,
    Browser(&'a dyn BrowserInputInterrupt, &'a str),
    Session(&'a dyn BoundedSessionStop, &'a str),
}

enum ExactResult {
    Turn(InterruptDisposition),
    Session(Value),
}

impl<C: BoundedNativeInterrupt + Send + Sync + 'static> ApplicationPort
    for ScopedStopApplication<C>
{
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            let catalog::Request::Stop(catalog::Stop::Stop {
                session_ref,
                request_key,
                expected_delivery_key,
            }) = request
            else {
                return None;
            };
            let session = SessionRef(session_ref);
            if identity
                .authorize(
                    &self.grants,
                    &PrivateResource::Session(session.clone()),
                    Action::Write,
                )
                .is_err()
            {
                return Some(CallToolResult::structured_error(
                    json!({"code":"unauthorized","effect":"none"}),
                ));
            }
            if request_key.is_empty()
                || request_key.len() > 4096
                || request_key.chars().any(char::is_control)
                || expected_delivery_key.as_ref().is_some_and(|key| {
                    key.is_empty() || key.len() > 4096 || key.chars().any(char::is_control)
                })
            {
                return Some(CallToolResult::structured_error(
                    json!({"code":"invalid_request","effect":"none"}),
                ));
            }
            let now = match super::mcp_deliver::utc_now() {
                Ok(v) => v,
                Err(_) => {
                    return Some(CallToolResult::structured_error(
                        json!({"code":"clock_unavailable","effect":"none"}),
                    ));
                }
            };
            if let Some(expected) = expected_delivery_key.as_deref() {
                match self.authority.delivery_superseded(identity, &session, expected) {
                    Ok(false) => (),
                    Ok(true) => return Some(CallToolResult::structured(
                        json!({"session_ref":session.0,"hold":"unchanged","native_interrupt":"required_or_reconcile"}),
                    )),
                    Err(_) => return Some(CallToolResult::structured_error(
                        json!({"code":"scope_unavailable","effect":"none"}),
                    )),
                }
            }
            // An explicit session stop may act without a delivery receipt.
            // A workflow cancelling one delivery must keep its exact-turn guard.
            if expected_delivery_key.is_none()
                && !crate::mcp::transport::hold_only_stop()
                && let Some(control) = self.session_control.clone()
            {
                let (authority, grants, instance, identity) =
                    (self.authority.clone(), self.grants.clone(), self.instance.clone(), identity.clone());
                let result = tokio::task::spawn_blocking(move || {
                    authority.stop_exact_session(
                        &identity, &grants, &session, &instance, &now,
                        ExactStop::Session(control.as_ref(), &request_key), None,
                    )
                }).await;
                return Some(match result {
                    Ok(Ok(ExactResult::Session(value))) if value.get("code").is_some() =>
                        CallToolResult::structured_error(value),
                    Ok(Ok(ExactResult::Session(value))) => CallToolResult::structured(value),
                    Ok(Err(GateError::Invalid)) => CallToolResult::structured_error(
                        json!({"code":"scope_unavailable","effect":"none"}),
                    ),
                    _ => CallToolResult::structured_error(
                        json!({"code":"stop_unavailable","effect":"unknown"}),
                    ),
                });
            }
            let stop_exact = |browser: Option<&dyn BrowserInputInterrupt>| {
                self.authority.stop_exact_session(
                    identity,
                    &self.grants,
                    &session,
                    &self.instance,
                    &now,
                    browser.map_or(ExactStop::Hold, |control| ExactStop::Browser(control, &request_key)),
                    expected_delivery_key.as_deref(),
                ).map(|result| match result {
                    ExactResult::Turn(disposition) => disposition,
                    ExactResult::Session(_) => unreachable!("only a session-scoped control returns a session receipt"),
                })
            };
            let result = match &self.control {
                _ if crate::mcp::transport::hold_only_stop() => stop_exact(None),
                StopControl::HoldOnly => stop_exact(None),
                StopControl::BrowserInput(control) => stop_exact(Some(control.as_ref())),
                StopControl::Turn(control) => {
                    let binding = match self.authority.find_native_interrupt_binding(
                        identity,
                        &self.grants,
                        &session,
                        &self.instance,
                        expected_delivery_key.as_deref().unwrap_or(&request_key),
                        expected_delivery_key.is_some(),
                    ) {
                        Ok(Some(binding)) => Some(binding),
                        Ok(None) => None,
                        Err(_) => {
                            return Some(CallToolResult::structured_error(
                                json!({"code":"scope_unavailable","effect":"none"}),
                            ));
                        }
                    };
                    if let Some(binding) = binding {
                        let principal = match identity.caller() {
                            Caller::Principal(principal) => principal.id.0.clone(),
                            _ => {
                                return Some(CallToolResult::structured_error(
                                    json!({"code":"unauthorized","effect":"none"}),
                                ));
                            }
                        };
                        let receipt_binding = crate::application::reconcile::ReceiptBinding {
                            intent_id: &binding.intent_id,
                            principal: &principal,
                            target_ref: &session.0,
                            request_key: &binding.request_key,
                            address: &binding.address,
                        };
                        self.authority.stop_session_and_interrupt(
                            identity,
                            &self.grants,
                            &receipt_binding,
                            "mcp_stop",
                            &now,
                            control.as_ref(),
                        )
                    } else {
                        stop_exact(None)
                    }
                }
            };
            match result {
                Ok(InterruptDisposition::HeldBeforeHandoff) => Some(CallToolResult::structured(
                    json!({"session_ref":session.0,"hold":"active","native_interrupt":"not_attempted_no_known_handoff"}),
                )),
                Ok(InterruptDisposition::InterruptAcknowledged) => {
                    Some(CallToolResult::structured(
                        json!({"session_ref":session.0,"hold":"active","native_interrupt":"acknowledged","effect":"confirmed"}),
                    ))
                }
                Ok(InterruptDisposition::InterruptNotSent) => Some(CallToolResult::structured(
                    json!({"session_ref":session.0,"hold":"active","native_interrupt":"not_sent"}),
                )),
                Ok(InterruptDisposition::InterruptUnknown) => Some(CallToolResult::structured(
                    json!({"session_ref":session.0,"hold":"active","native_interrupt":"required_or_reconcile"}),
                )),
                Err(GateError::Invalid) => Some(CallToolResult::structured_error(
                    json!({"code":"scope_unavailable","effect":"none"}),
                )),
                Err(_) => Some(CallToolResult::structured_error(
                    json!({"code":"stop_unavailable","effect":"unknown"}),
                )),
            }
        })
    }
}

/// An automatic stop came too late: its delivery was sent, and the session has
/// taken another one since. A delivery not sent yet is no such case, its stop
/// must still hold the session.
fn superseded(latest: Option<&str>, expected: &str, expected_sent: bool) -> bool {
    expected_sent && latest.is_some_and(|latest| latest != expected)
}

impl ScopedAuthority {
    /// Whether a newer delivery replaced the one this stop is for. Such a stop
    /// writes nothing: a hold would take the newer work's waits away.
    fn delivery_superseded(
        &self,
        identity: &ConnectionIdentity,
        session: &SessionRef,
        expected: &str,
    ) -> Result<bool, GateError> {
        let Caller::Principal(principal) = identity.caller() else {
            return Err(GateError::Invalid);
        };
        let (_gate, writer) = self.lock_wait()?;
        let latest = browser_input::latest_input(writer.connection(), &session.0)?;
        let sent = writer.connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM intents i JOIN humanstop_dispatches d ON d.intent_id=i.intent_id
             WHERE i.principal=?1 AND i.target=?2 AND i.request_key=?3
               AND i.state IN ('dispatching','admitted','confirmed','unknown') AND d.phase IN ('handing_off','finished'))",
            params![principal.id.0, session.0, expected],
            |row| row.get(0),
        ).map_err(|_| GateError::Store)?;
        Ok(superseded(latest.as_ref().map(|(_, key, _, _)| key.as_str()), expected, sent))
    }

    /// Interrupt an exact automated delivery without creating or releasing a human hold.
    pub(super) fn watchdog_interrupt_browser(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
        request_key: &str,
        now: &str,
        expected_delivery_key: &str,
        control: &dyn BrowserInputInterrupt,
        observed: Option<&super::wait_sources::SessionProof>,
    ) -> Result<InterruptDisposition, GateError> {
        identity
            .authorize(
                grants,
                &PrivateResource::Session(session.clone()),
                Action::Write,
            )
            .map_err(|_| GateError::Invalid)?;
        let Caller::Principal(principal) = identity.caller() else {
            return Err(GateError::Invalid);
        };
        if [request_key, now, expected_delivery_key]
            .iter()
            .any(|s| s.is_empty() || s.len() > 4096 || s.chars().any(char::is_control))
        {
            return Err(GateError::Invalid);
        }
        let (_gate, mut writer) = self.lock_wait()?;
        if !super::wait_automation::WaitAutomationApplication::blocking_rules_locked(
            &writer,
            &principal.id.0,
            &session.0,
            instance,
        )
        .map_err(|_| GateError::Store)?
        .is_empty()
        {
            return Err(GateError::Unavailable);
        }
        if let Some(proof) = observed
            && (proof.session_ref != session.0
                || proof.stop_epochs
                    != super::wait_sources::stop_epochs(writer.connection(), &session.0)
                        .map_err(|_| GateError::Store)?)
        {
            return Err(GateError::Unavailable);
        }
        let tx = writer
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| GateError::Store)?;
        let target: Option<(String, String)> = tx.query_row(
            "SELECT b.native_session_id,s.scope_generation FROM humanstop_sessions s JOIN session_bindings b ON b.session_ref=s.session_ref WHERE s.session_ref=?1 AND s.authority_generation=?2 AND b.node_ref=?3 AND b.instance_id=?4 AND length(b.native_session_id)>0 AND EXISTS(SELECT 1 FROM humanstop_scopes WHERE session_ref=s.session_ref AND scope_ref='global') AND EXISTS(SELECT 1 FROM humanstop_scopes WHERE session_ref=s.session_ref AND scope_ref='session:'||s.session_ref)",
            params![session.0,self.generation,instance.node.0,instance.instance_id], |r| Ok((r.get(0)?,r.get(1)?))
        ).optional().map_err(|_| GateError::Store)?;
        let (native_session_id, generation) = target.ok_or(GateError::Invalid)?;
        if observed.is_some_and(|p| {
            p.scope_generation != generation || p.owner.native_session_id != native_session_id
        }) {
            return Err(GateError::Unavailable);
        }
        let address = SessionAddress {
            instance: instance.clone(),
            native_session_id,
        };
        if self
            .migration_for_address(&tx, &address, request_key)?
            .blocked
            || self
                .migration_for_address(&tx, &address, expected_delivery_key)?
                .blocked
        {
            return Err(GateError::Unavailable);
        }
        let binding = crate::application::reconcile::ReceiptBinding {
            intent_id: "watchdog",
            principal: &principal.id.0,
            target_ref: &session.0,
            request_key: "watchdog-check",
            address: &address,
        };
        if super::scope_held(&tx, &binding)? {
            return Err(GateError::Unavailable);
        }
        let request_path = self.db.with_extension("human-requests.sqlite");
        match std::fs::symlink_metadata(&request_path) {
            Ok(metadata) if metadata.file_type().is_file() => {
                let scope = crate::application::human_request::Scope {
                    principal: principal.id.0.clone(),
                    generation: generation.clone(),
                    instance: instance.instance_id.clone(),
                    session_ref: session.0.clone(),
                    native_session_id: address.native_session_id.clone(),
                };
                let store = crate::application::human_request::Store::open(&request_path)
                    .map_err(|_| GateError::Unavailable)?;
                if store
                    .has_outstanding(&scope)
                    .map_err(|_| GateError::Unavailable)?
                {
                    return Err(GateError::Unavailable);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            _ => return Err(GateError::Unavailable),
        }
        let attempt = browser_input::reserve(
            &tx,
            control,
            &session.0,
            &address,
            &generation,
            &principal.id.0,
            request_key,
            now,
            Some(expected_delivery_key),
            false,
        )?;
        stall::pin(&tx, &binding, &generation, request_key, now)?;
        tx.commit().map_err(|_| GateError::Store)?;
        attempt.finish(writer.connection(), control, &address, now)
    }

    /// Wait for the canonical gate, then validate exact scoped membership and
    /// commit the hold under that same guard. No DB transaction spans the wait.
    fn stop_exact_session(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
        now: &str,
        native: ExactStop<'_>,
        expected_delivery_key: Option<&str>,
    ) -> Result<ExactResult, GateError> {
        identity
            .authorize(
                grants,
                &PrivateResource::Session(session.clone()),
                Action::Write,
            )
            .map_err(|_| GateError::Invalid)?;
        let (_gate, mut writer) = self.lock_wait()?;
        let tx = writer
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| GateError::Store)?;
        let target: Option<(String, String)> = tx.query_row(
            "SELECT b.native_session_id,s.scope_generation FROM humanstop_sessions s
             JOIN session_bindings b ON b.session_ref=s.session_ref
             WHERE s.session_ref=?1 AND s.authority_generation=?2 AND b.node_ref=?3
             AND b.instance_id=?4 AND length(b.native_session_id)>0
             AND EXISTS(SELECT 1 FROM humanstop_scopes WHERE session_ref=s.session_ref AND scope_ref='global')
             AND EXISTS(SELECT 1 FROM humanstop_scopes WHERE session_ref=s.session_ref AND scope_ref='session:'||s.session_ref)",
            params![session.0,self.generation,instance.node.0,instance.instance_id],
            |r| Ok((r.get(0)?,r.get(1)?)),
        ).optional().map_err(|_| GateError::Store)?;
        let (native_session_id, generation) = target.ok_or(GateError::Invalid)?;
        if now.is_empty() {
            return Err(GateError::Invalid);
        }
        let address = SessionAddress { instance: instance.clone(), native_session_id };
        let session_stop = if let ExactStop::Session(control, request_key) = native {
            let Caller::Principal(principal) = identity.caller() else {
                return Err(GateError::Invalid);
            };
            let intent = SessionStopIntent {
                principal: &principal.id.0, session, address: &address,
                request_key, binding_generation: &generation,
            };
            if let Some(result) = intent.previous(&tx)? {
                return Ok(ExactResult::Session(result));
            }
            Some((intent, control))
        } else {
            None
        };
        let scope = format!("session:{}", session.0);
        tx.execute("INSERT INTO humanstop_holds(scope_ref,reason,created_at,released_at) VALUES (?1,'mcp_stop',?2,NULL) ON CONFLICT(scope_ref) DO UPDATE SET reason=excluded.reason,created_at=excluded.created_at,released_at=NULL",params![scope,now]).map_err(|_|GateError::Store)?;
        super::process_automation::cancel_for_stop(&tx, &scope, now)?;
        super::wait_automation::cancel_for_stop(&tx, &scope, now)?;
        if let Some((intent, control)) = session_stop {
            tx.commit().map_err(|_| GateError::Store)?;
            return intent.dispatch(&mut writer, control, now).map(ExactResult::Session);
        }
        if let ExactStop::Browser(control, request_key) = native {
            let Caller::Principal(principal) = identity.caller() else {
                return Err(GateError::Invalid);
            };
            let attempt = browser_input::reserve(
                &tx,
                control,
                &session.0,
                &address,
                &generation,
                &principal.id.0,
                request_key,
                now,
                expected_delivery_key,
                true,
            )?;
            // Commit both the hold and the interrupt fence before the one AHAP call.
            // The pinned gate stays held across native I/O and its durable outcome.
            tx.commit().map_err(|_| GateError::Store)?;
            return attempt.finish(writer.connection(), control, &address, now).map(ExactResult::Turn);
        }
        let possible:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM intents WHERE target=?1 AND state IN ('dispatching','admitted','unknown','confirmed'))",[&session.0],|r|r.get(0)).map_err(|_|GateError::Store)?;
        tx.commit().map_err(|_| GateError::Store)?;
        Ok(ExactResult::Turn(if possible {
            InterruptDisposition::InterruptUnknown
        } else {
            InterruptDisposition::HeldBeforeHandoff
        }))
    }
}

#[test]
fn only_a_sent_delivery_with_a_newer_one_after_it_is_superseded() {
    for (latest, sent, expected) in [
        (Some("new"), true, true),
        (Some("old"), true, false),
        (Some("new"), false, false),
        (None, true, false),
        (None, false, false),
    ] {
        assert_eq!(superseded(latest, "old", sent), expected, "{latest:?} {sent}");
    }
}
