//! Session creation handler.

use super::*;

/// Discovery comes from the authenticated peer and has already been checked against its address.
/// Legacy AHAP adapters can declare the method without the explicit `create` flag.
pub(super) fn creation_options(metadata: &Value) -> Option<Value> {
    let caps = &metadata["capabilities"];
    let enabled = caps["create"].as_bool().unwrap_or_else(|| {
        caps["methods"].as_array().is_some_and(|methods| methods.iter().any(|m| m == "createSession"))
    });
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
    if !std::path::Path::new(cwd).is_absolute() {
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
        return Ok(reject(if unsupported_options { "native_create_options_unsupported" } else { "native_create_unavailable" }));
    };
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
    fn named_create_args_does_not_forward_request_key() {
        let request = json!({"name":"worker","request_key":"idempotency","model":"m"});
        let args = named_create_args("instance", &request["name"], "/tmp/work", &request);
        assert!(args.get("request_key").is_none());
        assert_eq!(args["model"], "m");
    }
}
