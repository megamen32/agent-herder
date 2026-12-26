use super::{owner_policy::OwnerPolicy, owner_reads::authorize};
use herder::{
    adapters::{ahap_opencode::AhapOpenCode, claude::inventory::page},
    application::claude_web_parent::{cloud_channel, valid_session},
    auth::identity::{Caller, ConnectionIdentity},
    domain::address::SessionRef,
    mcp::{
        catalog::{Deliver, Request, Sessions},
        transport::{ApplicationFuture, ApplicationPort},
    },
};
use rmcp::model::CallToolResult;
use serde_json::{Value, json};
use std::sync::Arc;

/// Sends to the claude.ai sessions of this owner. The cloud takes a message for
/// a session only, so a registered session or channel is first turned into the
/// address of the session that answers there now.
pub(super) struct CloudDelivery {
    pub inner: Arc<dyn ApplicationPort>,
    pub adapter: Arc<AhapOpenCode>,
    pub policy: Arc<OwnerPolicy>,
}

/// The session a row stands for: itself, or the one its channel has now.
fn answering(native: &str, row: &Value) -> Option<String> {
    let session = if valid_session(native) { native } else { row["meta"]["sessionId"].as_str()? };
    valid_session(session).then(|| format!("claude-web:{session}"))
}

fn is_channel(native: &str) -> bool {
    cloud_channel(&format!("claude-web:{native}")).is_some()
}

impl CloudDelivery {
    /// `None` leaves the reference as it is: it is not a claude.ai one.
    async fn target(&self, identity: &ConnectionIdentity, reference: &str) -> Option<Result<String, ()>> {
        let native = match cloud_channel(reference) {
            Some(channel) => channel.to_owned(),
            None if reference.starts_with("session:") => {
                let session = SessionRef(reference.into());
                authorize(identity, &self.policy, &self.policy.instance, &session).ok()?.native_session_id
            }
            None => return None,
        };
        if valid_session(&native) {
            return answering(&native, &Value::Null).map(Ok);
        }
        if !is_channel(&native) {
            return None;
        }
        let (adapter, id) = (self.adapter.clone(), native.clone());
        let read = tokio::task::spawn_blocking(move || adapter.raw_call("getSession", json!({"id":id}))).await;
        let row = read.ok().and_then(Result::ok).unwrap_or_default();
        Some(answering(&native, &row).ok_or(()))
    }
}

impl ApplicationPort for CloudDelivery {
    fn call<'a>(&'a self, identity: &'a ConnectionIdentity, request: Request) -> ApplicationFuture<'a> {
        Box::pin(forward(self.inner.as_ref(), identity, request, async |reference: &str| self.target(identity, reference).await))
    }
}

async fn forward(
    inner: &dyn ApplicationPort, identity: &ConnectionIdentity, mut request: Request,
    resolve: impl AsyncFnOnce(&str) -> Option<Result<String, ()>>,
) -> Option<CallToolResult> {
    if let Request::Deliver(Deliver::Session { session_ref, .. } | Deliver::Receipt { session_ref, .. }) = &mut request {
        match resolve(session_ref).await {
            Some(Ok(target)) => *session_ref = target,
            Some(Err(())) => return Some(CallToolResult::structured_error(json!({
                "code":"channel_session_unknown","effect":"none",
                "message":"claude.ai did not say which session answers in this channel now. Nothing was sent; repeat the call."
            }))),
            None => {}
        }
    }
    inner.call(identity, request).await
}

pub(super) fn inventory(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    adapter: &AhapOpenCode,
    request: &Request,
) -> Option<CallToolResult> {
    let Request::Sessions(Sessions::Inventory {
        node_ref,
        instance_ref,
        cwd,
        cursor,
        limit,
        updated_since_ms,
        archived,
    }) = request
    else {
        return None;
    };
    let error = |code| {
        Some(CallToolResult::structured_error(
            json!({"code":code,"effect":"none"}),
        ))
    };
    if !matches!(identity.caller(), Caller::Principal(p) if p.id == policy.principal) {
        return error("unauthorized");
    }
    if node_ref != &policy.instance.node.0 || instance_ref != &policy.instance.instance_id {
        return error("owner_profile_mismatch");
    }
    let limit = limit.unwrap_or(100);
    if !(1..=200).contains(&limit) {
        return error("invalid_limit");
    }
    if cursor.is_some() || archived.is_some() || updated_since_ms.is_some() {
        return error("unsupported_inventory_filter");
    }
    let mut options = json!({"limit":limit});
    if let Some(cwd) = cwd {
        options["cwd"] = json!(cwd);
    }
    let rows = adapter.list_sessions(options).ok();
    let mut result = page(rows.as_ref(), cwd.as_deref(), limit as usize);
    result["instance_ref"] = json!(instance_ref);
    result["node_ref"] = json!(node_ref);
    Some(CallToolResult::structured(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn archived_session_is_replaced_on_the_next_channel_attempt() {
        use herder::auth::identity::{PrincipalId, VerifiedPrincipal};
        struct Sink;
        impl ApplicationPort for Sink {
            fn call<'a>(&'a self, _: &'a ConnectionIdentity, request: Request) -> ApplicationFuture<'a> {
                Box::pin(async move {
                    let Request::Deliver(Deliver::Session { session_ref, request_key, .. }) = request else { panic!() };
                    assert_eq!(request_key, "same-key");
                    Some(match session_ref.as_str() {
                        "claude-web:session_01Archived" => CallToolResult::structured_error(json!({"code":"cloud_session_archived","effect":"none"})),
                        "claude-web:session_01Current" => CallToolResult::structured(json!({"outcome":"delivered"})),
                        _ => panic!("{session_ref}"),
                    })
                })
            }
        }
        let identity = ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal { id: PrincipalId("owner".into()) }), None);
        for session in ["session_01Archived", "session_01Current"] {
            let request = herder::mcp::catalog::dispatch("deliver_message", json!({"session_ref":"claude-web:chan_01Room",
                "mode":"start","message":"report","request_key":"same-key"})).unwrap().request;
            let reply = forward(&Sink, &identity, request, async |reference: &str| {
                let row = json!({"meta":{"sessionId":session}});
                Some(answering(cloud_channel(reference).unwrap(), &row).ok_or(()))
            }).await.unwrap().structured_content.unwrap();
            if session == "session_01Archived" { assert_eq!(reply["effect"], "none"); }
            else { assert_eq!(reply["outcome"], "delivered"); }
        }
    }

    #[test]
    fn a_message_goes_to_the_session_that_answers_now() {
        let row = json!({"meta":{"sessionId":"session_01Now"}});
        for (native, row, to) in [
            ("session_01A", &Value::Null, Some("claude-web:session_01A")),
            ("chan_01A", &row, Some("claude-web:session_01Now")),
            ("cmsg_01A", &row, Some("claude-web:session_01Now")),
            ("chan_01A", &json!({"meta":{"sessionId":"../x"}}), None),
            ("chan_01A", &Value::Null, None),
        ] {
            assert_eq!(answering(native, row).as_deref(), to, "{native}");
        }
        assert!(is_channel("chan_01A") && !is_channel("session_01A") && !is_channel("chan_/x"));
    }
}
