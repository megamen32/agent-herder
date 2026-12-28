//! Existing-session registration on the same trusted owner/adapter boundary
//! used by create and deliver. Request claims never establish a self binding.
use super::owner_policy::OwnerPolicy;
use herder::{
    application::scoped_stop::{
        GateError, ScopedAuthority,
        create_prompt::FreshSessionGrantPolicy,
        registration::{self, BoundedSessionProbe, RegistrationError, RegistrationRequest},
    },
    auth::identity::{Caller, ConnectionIdentity, Grant},
    domain::address::{InstanceRef, SessionRef},
    mcp::catalog::{Request, Session},
};
use rmcp::model::CallToolResult;
use rusqlite::ErrorCode;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::sync::Arc;

pub fn call<P: BoundedSessionProbe>(
    identity: &ConnectionIdentity,
    request: &Request,
    adapter: &P,
    policy: &Arc<OwnerPolicy>,
    instance: &InstanceRef,
    authority: &Arc<ScopedAuthority>,
    grants: &[Grant],
) -> Option<CallToolResult> {
    if !matches!(
        request,
        Request::Session(Session::Register { .. } | Session::Workspace { .. })
    ) {
        return None;
    }
    let Caller::Principal(principal) = identity.caller() else {
        return Some(error(RegistrationError::Unauthorized, None));
    };
    if principal.id != policy.principal || instance != &policy.instance {
        return Some(error(RegistrationError::Unauthorized, None));
    }
    let registration_key = match request {
        Request::Session(Session::Register { request_key, .. }) => Some(request_key.as_str()),
        _ => None,
    };
    let result = (|| {
        let now = registration::utc_now()?;
        match request {
            Request::Session(Session::Register {
                instance_ref,
                native_session_id,
                workspace,
                request_key,
                cloud_completion,
            }) => {
                if instance_ref != &instance.instance_id {
                    return Err(RegistrationError::IdentityMismatch);
                }
                let result = authority.register_existing(
                    identity,
                    grants,
                    adapter,
                    RegistrationRequest {
                        native_session_id,
                        workspace: workspace.as_ref(),
                        request_key,
                        now: &now,
                        wait: std::time::Duration::from_secs(5),
                    },
                )?;
                let session = SessionRef(result.session_ref.clone());
                let mut value =
                    serde_json::to_value(&result).map_err(|_| RegistrationError::Store)?;
                if let Some(callback) = cloud_completion {
                    value["cloud_completion_enrolled"] = json!(
                        authority
                            .callback_store(|mut writer| {
                                callback.enroll(&mut writer, &session, &now)
                            })
                            .is_ok_and(|result| result.is_ok())
                    );
                }
                value["is_self"] = json!(identity.require_self(Some(&session)).is_ok());
                value["identity_source"] = json!("authorized_native_registration");
                value["workspace_source"] = json!("session_declaration");
                value["message_target"] = json!({"tool":"deliver_message","session_ref":session.0});
                Ok(value)
            }
            Request::Session(Session::Workspace {
                session_ref,
                workspace,
                request_key,
            }) => {
                let session = SessionRef(session_ref.clone());
                let grant = policy
                    .session_write_grant(&principal.id, instance, &session)
                    .map_err(|_| RegistrationError::Gate(GateError::Unavailable))?
                    .ok_or(RegistrationError::Unauthorized)?;
                let result = authority.update_session_workspace(
                    identity,
                    &[grant],
                    &session,
                    instance,
                    workspace.as_ref(),
                    request_key,
                    &now,
                )?;
                Ok(
                    json!({"session_ref":session_ref,"workspace":result.workspace,
                    "workspace_revision":result.revision,"updated_at":result.updated_at,
                    "workspace_source":"session_declaration"}),
                )
            }
            _ => unreachable!("request ownership checked above"),
        }
    })();
    Some(match result {
        Ok(value) => CallToolResult::structured(value),
        Err(failure) => error(failure, registration_key),
    })
}

fn error(error: RegistrationError, registration_key: Option<&str>) -> CallToolResult {
    let (code, message, correction) = match &error {
        RegistrationError::Unauthorized => (
            "unauthorized",
            "The configured owner does not have access to this session.",
            "Use the exact instance_ref or an authorized registered session_ref.",
        ),
        RegistrationError::InvalidInput => (
            "invalid_registration",
            "The session identity, request key or workspace is invalid.",
            "Provide the exact native session ID, a nonempty request_key and an absolute workspace path with its node_ref.",
        ),
        RegistrationError::ProbeUnavailable | RegistrationError::IdentityMismatch => (
            "native_identity_unverified",
            "The configured adapter could not verify this exact native session.",
            "Check the selected provider, browser profile/account and native session ID. No native conversation was created or messaged.",
        ),
        RegistrationError::RequestKeyConflict => (
            "idempotency_conflict",
            "This request_key is already bound to different registration or workspace data.",
            "Replay the original request unchanged, or use a new request_key for a new operation.",
        ),
        RegistrationError::UnverifiedExistingSession => (
            "session_provenance_unavailable",
            "The existing binding has no valid ownership proof for this caller.",
            "Restore the original owner profile and registration provenance; a native ID alone does not grant access.",
        ),
        RegistrationError::Gate(GateError::Busy) => (
            "authority_busy",
            "Another scoped operation currently holds the session authority gate.",
            "Retry the same request_key after the current operation finishes.",
        ),
        RegistrationError::Gate(_)
        | RegistrationError::Store
        | RegistrationError::Sqlite { .. } => (
            "registration_store_unavailable",
            "The authoritative registration store could not complete this operation.",
            "Check the pinned owner authority and read the session registry before replaying the same request_key.",
        ),
    };
    let mut receipt =
        json!({"code":code,"message":message,"effect":"none","correction":correction});
    if let Some(key) = registration_key {
        let (class, sqlite_code, retryable, effect_unknown) = match error {
            RegistrationError::Sqlite {
                code,
                extended_code,
                commit_unverified,
            } => {
                let class = match code {
                    Some(ErrorCode::DatabaseBusy) => "sqlite_busy",
                    Some(ErrorCode::DatabaseLocked) => "sqlite_locked",
                    Some(ErrorCode::ConstraintViolation) => "sqlite_constraint",
                    Some(ErrorCode::ReadOnly) => "sqlite_readonly",
                    Some(ErrorCode::SystemIoFailure) => "sqlite_io",
                    Some(ErrorCode::DiskFull) => "sqlite_full",
                    Some(ErrorCode::DatabaseCorrupt) => "sqlite_corrupt",
                    Some(ErrorCode::CannotOpen) => "sqlite_cannot_open",
                    Some(ErrorCode::SchemaChanged) => "sqlite_schema",
                    _ => "sqlite_error",
                };
                let retryable = !commit_unverified
                    && matches!(
                        code,
                        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
                    );
                (class, extended_code, retryable, commit_unverified)
            }
            RegistrationError::Store => ("registration_store", None, false, false),
            _ => return CallToolResult::structured_error(receipt),
        };
        let effect = if effect_unknown { "unknown" } else { "none" };
        receipt["effect"] = json!(effect);
        receipt["error_class"] = json!(class);
        receipt["sqlite_code"] = json!(sqlite_code);
        receipt["retryable"] = json!(retryable);
        if retryable {
            receipt["correction"] =
                json!("Retry the same request_key after database contention clears.");
        }
        let fingerprint: String = Sha256::digest(key)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        herder::qlog!(
            "herder registration_failure {}",
            json!({
                "tool":"session_register", "request_key_sha256":fingerprint,
                "code":code, "error_class":class, "sqlite_code":sqlite_code, "retryable":retryable, "effect":effect,
            })
        );
    } else if matches!(
        error,
        RegistrationError::Store | RegistrationError::Sqlite { .. }
    ) {
        receipt["effect"] = json!("unknown");
    }
    CallToolResult::structured_error(receipt)
}
