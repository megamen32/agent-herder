//! Session creation handler.

use super::*;

/// Discovery comes from the authenticated peer and has already been checked against its address.
/// Legacy AHAP adapters can declare the method without the explicit `create` flag.
pub(super) fn creation_options(metadata: &Value) -> Option<Value> {
    let caps = &metadata["capabilities"];
    let enabled = caps["create"] != false && advertises_create(metadata);
    enabled.then(|| json!({
        "reasoningEffort": caps["createOptions"]["reasoningEffort"] == true,
        "serviceTier": caps["createOptions"]["serviceTier"] == true,
        "preferModelVariants": caps["createOptions"]["preferModelVariants"] == true,
        "browser": caps["createOptions"]["browser"] == true,
    }))
}

fn accepts_options(options: &Value, request: &Value) -> bool {
    ["reasoningEffort", "serviceTier"].into_iter().all(|field| {
        request.get(field).is_none() || options[field] == true
    })
}

fn named_create_args(instance_ref: &str, name: &Value, cwd: &str, request: &Value) -> Value {
    let mut args = json!({"instance_ref": instance_ref, "name": name, "cwd": cwd});
    for field in ["model", "reasoningEffort", "serviceTier"] {
        if let Some(value) = request.get(field) {
            args[field] = value.clone();
        }
    }
    args
}

pub(super) async fn create(
    State(fleet): State<Arc<Fleet>>,
    Json(request): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let id = field(&request, "inputId")?;
    let host = field(&request, "hostId")?;
    let harness = field(&request, "harness")?;
    let _ = field(&request, "name")?;
    let cwd = field(&request, "cwd")?;
    if !std::path::Path::new(cwd).is_absolute() || !herder::adapters::profiles::valid_harness_id(harness) {
        return Err(invalid("invalid_create_request"));
    }
    let reject = |reason| {
        (
            StatusCode::CONFLICT,
            Json(json!({"inputId":id,"state":"not_attempted","retryable":false,"reason":reason})),
        )
    };
    let selected = fleet
        .everyone()
        .await
        .into_iter()
        .filter(|p| p.host == host && p.harness == harness);
    let mut peer = None;
    let mut unsupported_options = false;
    for candidate in selected {
        let Ok(meta) = candidate.metadata().await else { continue };
        let Some(options) = creation_options(&meta) else { continue };
        if !accepts_options(&options, &request) {
            unsupported_options = true;
            continue;
        }
        peer = Some(candidate);
        break;
    }
    let Some(peer) = peer else {
        return Ok(reject(if unsupported_options {
            "native_create_options_unsupported"
        } else {
            "native_create_unavailable"
        }));
    };
    let args = named_create_args(&peer.instance, &request["name"], cwd, &request);
    let result = peer.call("session_create_named", args).await;
    let (status, reply) = create_reply(
        result.as_ref().ok(),
        id,
        &peer.host,
        &peer.instance,
        &peer.harness,
    );
    Ok((status, Json(reply)))
}

/// Named create is correlated by the owner call, not by the page's input ID.
/// Verify the returned address before adding that ID to the browser receipt.
fn create_reply(
    row: Option<&Value>,
    id: &str,
    host: &str,
    instance: &str,
    harness: &str,
) -> (StatusCode, Value) {
    if let Some(row) = row {
        if row["effect"] == "none" {
            return (
                StatusCode::CONFLICT,
                json!({"inputId":id,"state":"not_attempted","reason":row["code"],"retryable":false}),
            );
        }
        let address = &row["address"];
        if row["state"] == "created"
            && address.pointer("/instance/node").and_then(Value::as_str) == Some(host)
            && address.pointer("/instance/instance_id").and_then(Value::as_str) == Some(instance)
            && let Some(native_id) = address["native_session_id"].as_str().filter(|v| !v.is_empty())
            && let Some(cwd) = row["launchCwd"]
                .as_str()
                .filter(|v| std::path::Path::new(v).is_absolute())
        {
            return (
                StatusCode::CREATED,
                json!({"inputId":id,"state":"created","launchCwd":cwd,"retryable":false,
                    "address":{"hostId":host,"harness":harness,"nativeSessionId":native_id}}),
            );
        }
    }
    (
        StatusCode::ACCEPTED,
        json!({"inputId":id,"state":"unknown","retryable":false,"reason":"native_creation_receipt_unverified"}),
    )
}

// When a peer still exposes the full handshake the AHAP methods are
// authoritative. Compact discovery and native peers expose the create flag.
pub(super) fn advertises_create(meta: &Value) -> bool {
    match meta.pointer("/capabilities/methods") {
        Some(methods) => methods.as_array().is_some_and(|m| m.iter().any(|v| v == "createSession")),
        None => meta.pointer("/capabilities/create") == Some(&Value::Bool(true)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_adapter_declares_exact_create_options() {
        let fixture = |caps| json!({"harness":"fixture-unregistered","capabilities":caps});
        for (caps, expected) in [
            (json!({}), None),
            (json!({"create":false,"methods":["createSession"]}), None),
            (json!({"methods":["createSession"]}), Some(json!({"reasoningEffort":false,"serviceTier":false,"preferModelVariants":false,"browser":false}))),
            (json!({"create":true,"createOptions":{"serviceTier":true,"reasoningEffort":"yes","browser":true}}),
                Some(json!({"reasoningEffort":false,"serviceTier":true,"preferModelVariants":false,"browser":true}))),
        ] {
            assert_eq!(creation_options(&fixture(caps)), expected);
        }
        let options = json!({"serviceTier":true,"reasoningEffort":false});
        assert!(accepts_options(&options, &json!({"serviceTier":"fast"})));
        assert!(accepts_options(&options, &json!({"model":"m"})));
        assert!(!accepts_options(&options, &json!({"reasoningEffort":"high"})));
    }

    #[test]
    fn only_advertised_creation_is_available() {
        for (caps, expected) in [
            (json!({"methods":["createSession"]}), true),
            (json!({"methods":["getSession"],"create":true}), false),
            (json!({"methods":null,"create":true}), false),
            (json!({"create":true}), true),
            (json!({}), false),
        ] {
            assert_eq!(advertises_create(&json!({"capabilities":caps})), expected);
        }
    }

    #[test]
    fn create_reply_requires_an_exact_owner_receipt() {
        let row = json!({"state":"created","launchCwd":"/tmp/work","address":{
            "instance":{"node":"host","instance_id":"owner"},"native_session_id":"native"
        }});
        let reply = |row: Option<&Value>| create_reply(row, "input", "host", "owner", "new-harness");
        assert_eq!(
            reply(Some(&row)),
            (
                StatusCode::CREATED,
                json!({"inputId":"input","state":"created","launchCwd":"/tmp/work","retryable":false,
                    "address":{"hostId":"host","harness":"new-harness","nativeSessionId":"native"}}),
            ),
        );
        let refused = json!({"effect":"none","code":"invalid_named_target"});
        assert_eq!(reply(Some(&refused)).0, StatusCode::CONFLICT);
        assert_eq!(reply(None).0, StatusCode::ACCEPTED);
        for (path, value) in [
            ("/state", json!("unknown")),
            ("/launchCwd", json!("relative")),
            ("/address/instance/node", json!("other")),
            ("/address/instance/instance_id", json!("other")),
            ("/address/native_session_id", json!("")),
        ] {
            let mut unverified = row.clone();
            *unverified.pointer_mut(path).unwrap() = value;
            let (status, body) = reply(Some(&unverified));
            assert_eq!(status, StatusCode::ACCEPTED, "{path}");
            assert_eq!(body["state"], "unknown");
            assert_eq!(body["retryable"], false);
        }
    }

    #[test]
    fn named_create_args_does_not_forward_request_key() {
        let request = json!({"name":"worker","request_key":"idempotency","model":"m"});
        let args = named_create_args("instance", &request["name"], "/tmp/work", &request);
        assert!(args.get("request_key").is_none());
        assert_eq!(args["model"], "m");
    }
}
