use super::*;

pub(in super::super) fn status_from_session<E, F>(
    identity: &ConnectionIdentity,
    request: &catalog::Request,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
    native: &F,
) -> Option<CallToolResult>
where
    E: Into<ReadFailure>,
    F: Fn(&str, Value) -> Result<Value, E>,
{
    let catalog::Request::Export(catalog::Export::Export { session_ref, options, .. }) = request else {
        return None;
    };
    if !options.observation_only {
        return None;
    }
    let (canonical, address, _) = match authorize_reference(identity, policy, instance, session_ref) {
        Ok(value) => value,
        Err(code) => return Some(error(code)),
    };
    let read = native("getSession", json!({"id": address.native_session_id})).map_err(Into::into);
    let snapshot = owner_status::session_snapshot(
        &policy.harness, &instance.instance_id, &address.native_session_id, read,
    );
    Some(CallToolResult::structured(observe(policy, &canonical.0, snapshot)))
}

pub(in super::super) fn observe(policy: &super::OwnerPolicy, child: &str, observation: Value) -> Value {
    project(observation, child, receipts(policy, child))
}

/// Only used after the request has passed its fresh session grant check.
pub(in super::super) fn receipts(policy: &super::OwnerPolicy, child: &str) -> super::ReadResult<Vec<Value>> {
    policy.callback_cache.receipts(&policy.db, child, || {
        super::read_store(policy).and_then(|db| {
            herder::application::completion::session_callbacks(&db, child)
                .map_err(|_| "scope_unavailable")
        })
    })
}

fn project(mut observation: Value, child: &str, receipts: super::ReadResult<Vec<Value>>) -> Value {
    observation["session_ref"] = json!(child);
    observation["callbacks"] = Value::Array(receipts.unwrap_or_else(|code| {
        observation["callback_warning"] = json!(code);
        Vec::new()
    }));
    observation
}

#[test]
fn handoff_delivery_authoritative_projection() {
    let observed = json!({"status":"idle","session_ref":"wrong","callbacks":[{"state":"acked"}],
        "model":"fixture-model","lastActivityAt":100,"status_authoritative":true,
        "limit":42,"meta":{"contextTokens":12,"cutChars":3,"turnTimes":[10]}});
    let receipts = vec![json!({"child":"c","parent":"p","state":"acked"})];
    assert_eq!(
        project(observed.clone(), "c", Ok(receipts.clone())),
        json!({"status":"idle","session_ref":"c","callbacks":receipts,
            "model":"fixture-model","lastActivityAt":100,"status_authoritative":true,
            "limit":42,"meta":{"contextTokens":12,"cutChars":3,"turnTimes":[10]}})
    );
    let unavailable = project(observed, "c", Err("scope_unavailable"));
    assert_eq!(unavailable["callbacks"], json!([]));
    assert_eq!(unavailable["callback_warning"], "scope_unavailable");
}
