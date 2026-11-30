//! Owner-scoped native ZCode queue reads and explicit revision-bound resume.
use super::{
    owner_policy::OwnerPolicy, owner_reads::authorize_reference, scoped_profile::OwnerProfile,
};
use herder::{
    adapters::zcode::connection::{
        ZcodeConnectionError, ZcodeInstance,
        queue::{QueueStatus, QueueSubscription},
    },
    application::scoped_stop::{
        ScopedAuthority,
        create_prompt::FreshSessionGrantPolicy,
        zcode_queue::{QueueAdmission, SessionQueue, automation_held},
    },
    auth::identity::{Caller, ConnectionIdentity},
    domain::address::InstanceRef,
};
use rmcp::model::CallToolResult;
use serde_json::json;
use std::path::PathBuf;

pub(super) struct NativeQueue {
    instance: ZcodeInstance,
    workspace: PathBuf,
}

impl NativeQueue {
    pub(super) fn from_profile(profile: &OwnerProfile, instance: &InstanceRef) -> Option<Self> {
        if profile.kind != "zcode"
            || profile.ahap_env.get("AHAP_ZCODE_TRANSPORT")?.as_str() != "official-server"
        {
            return None;
        }
        let workspace = PathBuf::from(profile.ahap_env.get("AHAP_ZCODE_CWD")?);
        workspace.is_absolute().then_some(Self {
            instance: ZcodeInstance::new(instance.clone(), profile.code_home.join(".zcode/server"))
                .ok()?,
            workspace,
        })
    }
}

pub(super) async fn call(
    op: &SessionQueue,
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    authority: &ScopedAuthority,
    native: Option<&NativeQueue>,
) -> CallToolResult {
    let target = op.target();
    let denied = |code| CallToolResult::structured_error(json!({"code":code,"effect":"none"}));
    if target.session_id.trim().is_empty()
        || target.session_id.len() > 512
        || target.host_id != policy.instance.node.0
        || policy.harness != "zcode"
    {
        return denied("owner_profile_mismatch");
    }
    let (session, address, _) =
        match authorize_reference(identity, policy, &policy.instance, &target.session_id) {
            Ok(binding) if binding.1.native_session_id == target.session_id => binding,
            Ok(_) => return denied("native_session_mismatch"),
            Err(code) => return denied(code),
        };
    let Caller::Principal(actor) = identity.caller() else {
        return denied("unauthorized");
    };
    let Some(native) = native else {
        return CallToolResult::structured(op.unavailable());
    };
    if native.instance.reference != address.instance {
        return denied("owner_profile_mismatch");
    }
    match op {
        SessionQueue::Get { .. } => {
            let Ok(Some(grant)) = policy.session_read_grant(&actor.id, &address.instance, &session)
            else {
                return denied("unauthorized");
            };
            let Ok(held) =
                authority.human_stop_held(identity, &[grant], &session, &address.instance)
            else {
                return CallToolResult::structured(op.unavailable());
            };
            let observation = herder::adapters::zcode::connection::workspace::observe_instance(
                native.instance.clone(),
                &address,
                &native.workspace,
            )
            .await;
            let Ok(mut sub) = QueueSubscription::open(
                native.instance.clone(),
                &native.workspace,
                &address.native_session_id,
            )
            .await
            else {
                let mut result = op.unavailable();
                result["runtimeObservation"] = observation;
                return CallToolResult::structured(result);
            };
            let can_resume = !held
                && !automation_held(&native.workspace)
                && sub.can_resume().await.unwrap_or(false);
            let state = sub.state();
            sub.close().await;
            CallToolResult::structured(
                json!({"target":target,"state":state,"canResume":can_resume,"humanStopHeld":held,"runtimeObservation":observation}),
            )
        }
        SessionQueue::Resume {
            input_id,
            expected_revision,
            ..
        } => {
            let Ok(Some(grant)) =
                policy.session_write_grant(&actor.id, &address.instance, &session)
            else {
                return denied("unauthorized");
            };
            let Ok((resolved, generation)) = authority.resolve_session(
                identity,
                std::slice::from_ref(&grant),
                &session,
                &address.instance,
            ) else {
                return denied("scope_unavailable");
            };
            if resolved != address {
                return denied("native_session_mismatch");
            }
            let mut attempt = match authority.prepare_zcode_queue(
                identity,
                &grant,
                &session,
                &address,
                &generation,
                input_id,
                *expected_revision,
            ) {
                Ok(QueueAdmission::Stored(result)) => return CallToolResult::structured(result),
                Ok(QueueAdmission::Pending(attempt)) => attempt,
                Err(_) => return denied("queue_admission_refused"),
            };
            let pending = || {
                CallToolResult::structured(
                    json!({"target":target,"inputId":input_id,"state":"unknown",
                "nonRetryable":true,"reconciliation":"same_key_native_query_pending"}),
                )
            };
            let Ok(mut sub) = QueueSubscription::open(
                native.instance.clone(),
                &native.workspace,
                &address.native_session_id,
            )
            .await
            else {
                if attempt.dispatch_epoch.is_some() {
                    return pending();
                }
                return CallToolResult::structured(op.unavailable());
            };
            if attempt
                .dispatch_epoch
                .as_ref()
                .is_some_and(|epoch| epoch != sub.log_epoch())
            {
                sub.close().await;
                return pending();
            }
            let outcome = sub
                .resume(
                    input_id,
                    *expected_revision,
                    attempt.allow_send && !automation_held(&native.workspace),
                    attempt.dispatch_epoch.is_some(),
                    |epoch| {
                        if automation_held(&native.workspace) {
                            return Err(ZcodeConnectionError::InvalidInstance);
                        }
                        attempt
                            .mark_dispatch(epoch)
                            .map_err(|_| ZcodeConnectionError::ProtocolError)
                    },
                )
                .await;
            sub.close().await;
            let outcome = match outcome {
                Ok(value) => value,
                Err(_) if attempt.dispatch_epoch.is_none() => {
                    return CallToolResult::structured(op.unavailable());
                }
                Err(_) => return pending(),
            };
            let accepted = matches!(outcome.status, QueueStatus::Accepted);
            let result = json!({"target":target,"inputId":input_id,"state":if accepted {"queued"} else {"not_attempted"},
                "nonRetryable":false,"outcome":outcome.status,"nativeState":outcome.state});
            match attempt.finish(&result, accepted) {
                Ok(()) => CallToolResult::structured(result),
                Err(_) => pending(),
            }
        }
    }
}
