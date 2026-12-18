//! Pure routing helpers for owner delivery and session-target resolution.
use super::super::{owner_enroll::profiles::profile, owner_policy::OwnerPolicy};
use herder::{
    application::scoped_stop::{
        wait_automation::WaitAutomationApplication,
        zcode_queue::{QueueTarget, SessionQueue, ZcodeHarness},
    },
    auth::identity::ConnectionIdentity,
    domain::adapter::SendMode,
    mcp::{
        catalog::{self},
        transport::ApplicationPort,
    },
};

pub(crate) fn zcode_queue_request(request: &catalog::Request) -> Option<SessionQueue> {
    let target = |host_id: &str, harness: &str, session_id: &str| {
        profile(harness).native_queue.then(|| QueueTarget {
            host_id: host_id.to_owned(),
            harness: ZcodeHarness::Zcode,
            session_id: session_id.to_owned(),
        })
    };
    match request {
        catalog::Request::Session(catalog::Session::QueueGet {
            host_id,
            harness,
            session_id,
        }) => target(host_id, harness, session_id).map(|target| SessionQueue::Get { target }),
        catalog::Request::Session(catalog::Session::QueueResume {
            host_id,
            harness,
            session_id,
            input_id,
            expected_revision,
        }) => target(host_id, harness, session_id).map(|target| SessionQueue::Resume {
            target,
            input_id: input_id.clone(),
            expected_revision: *expected_revision,
        }),
        _ => None,
    }
}

fn canonical_host_id(value: &str) -> &str {
    match value {
        "104.bezrabotnyi.com" | "remote-ssh-discovered:104.bezrabotnyi.com" => {
            "roomhacker-server-100"
        }
        "44.bezrabotnyi.com" | "remote-ssh-discovered:44.bezrabotnyi.com" => "server-44",
        "88.bezrabotnyi.com" | "remote-ssh-discovered:88.bezrabotnyi.com" => "roomhacker-server-88",
        other => other,
    }
}
/// Resolve an ordinary envelope at the receiving owner before invoking its scoped writer.
/// The authenticated connection supplies the grants. The sender is receipt attribution.
pub(crate) async fn deliver_to_owner(
    identity: &ConnectionIdentity,
    operation: catalog::Deliver,
    policy: &OwnerPolicy,
    mode: SendMode,
    resolver: &WaitAutomationApplication,
    writer: &dyn ApplicationPort,
) -> Option<rmcp::model::CallToolResult> {
    use rmcp::model::CallToolResult;
    use serde_json::json;

    let catalog::Deliver::Envelope {
        target,
        sender,
        input_id,
        message,
        attachments,
        settings,
    } = operation
    else {
        return writer
            .call(identity, catalog::Request::Deliver(operation))
            .await;
    };
    if canonical_host_id(&target.host_id) != canonical_host_id(&policy.instance.node.0)
        || target.harness != policy.harness
    {
        return Some(CallToolResult::structured_error(json!({
            "code":"owner_profile_mismatch","effect":"none",
            "message":"delivery envelope target does not match the configured owner"
        })));
    }
    let resolve = catalog::Session::Resolve {
        harness: target.harness,
        native_session_id: target.native_session_id,
        node_ref: Some(policy.instance.node.0.clone()),
    };
    let unregistered = || {
        CallToolResult::structured_error(json!({
            "code":"native_session_not_registered","effect":"none"
        }))
    };
    let Some(resolved) = resolver
        .call(identity, catalog::Request::Session(resolve))
        .await
    else {
        return Some(unregistered());
    };
    if resolved.is_error == Some(true) {
        return Some(resolved);
    }
    let Some(mapping) = resolved.structured_content else {
        return Some(unregistered());
    };
    if mapping["owner"]["instance_ref"].as_str() != Some(&policy.instance.instance_id) {
        return Some(CallToolResult::structured_error(
            json!({"code":"owner_profile_mismatch","effect":"none"}),
        ));
    }
    let Some(session_ref) = mapping["session_ref"].as_str() else {
        return Some(unregistered());
    };
    let mode = match mode {
        SendMode::Queue => catalog::DeliveryMode::Queue,
        SendMode::Start => catalog::DeliveryMode::Start,
        SendMode::Current => {
            return Some(CallToolResult::structured_error(
                json!({"code":"unsupported_delivery_mode","effect":"none"}),
            ));
        }
    };
    let session = catalog::Deliver::Session {
        settings,
        session_ref: session_ref.to_owned(),
        message,
        attachments,
        mode,
        request_key: input_id,
        sender: Some(sender),
        expected_turn: None,
    };
    writer
        .call(identity, catalog::Request::Deliver(session))
        .await
}
