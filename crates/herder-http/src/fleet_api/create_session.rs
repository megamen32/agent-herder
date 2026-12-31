//! Session creation handler.

use super::*;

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
    if !std::path::Path::new(cwd).is_absolute()
        || !herder::adapters::profiles::valid_harness_id(harness)
        || (harness != "codex"
            && (request.get("serviceTier").is_some() || request.get("reasoningEffort").is_some()))
    {
        return Err(invalid("invalid_create_request"));
    }
    let reject = |reason| {
        (
            StatusCode::CONFLICT,
            Json(json!({"inputId":id,"state":"not_attempted","retryable":false,"reason":reason})),
        )
    };
    let mut selected = fleet
        .everyone()
        .await
        .into_iter()
        .filter(|p| p.host == host && p.harness == harness);
    let mut peer = None;
    for candidate in selected {
        let Ok(meta) = candidate.metadata().await else { continue };
        if advertises_create(&meta)
        {
            peer = Some(candidate);
            break;
        }
    }
    let Some(peer) = peer else { return Ok(reject("native_create_unavailable")); };
    let args = named_create_args(&peer.instance, &request["name"], cwd, &request);
    let result = peer.call("session_create_named",args).await.map(|row| {
        if row["effect"] == "none" {
            json!({"inputId":id,"state":"not_attempted","reason":row["code"],"retryable":false})
        } else {
            json!({"inputId":id,"state":row["state"],"address":{"hostId":host,"harness":harness,"nativeSessionId":row["address"]["native_session_id"]},"launchCwd":row["launchCwd"],"retryable":false})
        }
    });
    if let Ok(receipt) = result
        && receipt["inputId"] == id
    {
        if receipt["state"] == "not_attempted" {
            return Ok((StatusCode::CONFLICT, Json(receipt)));
        }
        if receipt["state"] == "created"
            && receipt.pointer("/address/hostId") == Some(&json!(host))
            && receipt.pointer("/address/harness") == Some(&json!(harness))
            && receipt
                .pointer("/address/nativeSessionId")
                .and_then(Value::as_str)
                .is_some_and(|id| !id.is_empty())
            && receipt["launchCwd"]
                .as_str()
                .is_some_and(|v| std::path::Path::new(v).is_absolute())
        {
            return Ok((StatusCode::CREATED, Json(receipt)));
        }
    }
    Ok((
        StatusCode::ACCEPTED,
        Json(
            json!({"inputId":id,"state":"unknown","retryable":false,"reason":"native_creation_receipt_unverified"}),
        ),
    ))
}

// An AHAP handshake with a methods array is authoritative. The old
// native peer's boolean is only used when there is no AHAP methods array.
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
    fn named_create_args_does_not_forward_request_key() {
        let request = json!({"name":"worker","request_key":"idempotency","model":"m"});
        let args = named_create_args("instance", &request["name"], "/tmp/work", &request);
        assert!(args.get("request_key").is_none());
        assert_eq!(args["model"], "m");
    }
}
