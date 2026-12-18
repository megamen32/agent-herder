use super::*;
pub(super) fn validate_alternate_route(
    boundary: &RecoveryBoundary,
    route: &RecoveryRoute,
) -> Result<(), SubmitError> {
    if !custom_provider_id(&boundary.provider) || !custom_provider_id(&route.provider) {
        return Err(not_sent(
            "Codex alternate recovery requires two custom provider IDs",
        ));
    }
    let saved = boundary
        .model
        .as_deref()
        .filter(|model| bounded_model_id(model));
    let selected = route
        .model
        .as_deref()
        .filter(|model| bounded_model_id(model));
    // A warm reattach can succeed while ignoring the override. A different
    // observed model is necessary to detect a reattach to the original route.
    if saved.is_none() || selected.is_none() || saved == selected {
        return Err(not_sent(
            "Codex alternate recovery requires a known, different model",
        ));
    }
    Ok(())
}

pub(super) fn bounded_model_id(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= MODEL_ID_LIMIT
        && model
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-/:$".contains(&byte))
}

pub(super) fn custom_provider_id(provider: &str) -> bool {
    !provider.is_empty()
        && provider.len() <= PROVIDER_ID_LIMIT
        && provider
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
        && !matches!(
            provider,
            "openai"
                | "amazon-bedrock"
                | "amazon-bedrock-runtime"
                | "gcp"
                | "ollama"
                | "ollama-chat"
                | "lmstudio"
        )
}

pub(super) fn confirmed_static_route(
    connection: &mut CodexConnection,
    provider: &str,
    cwd: &str,
    saved_provider: Option<&str>,
    proof: Option<&RecoveryQuotaProof<'_>>,
    deadline: Instant,
) -> Option<StaticResponsesRoute> {
    let proof = proof?;
    let providers = read_recovery_providers(connection, cwd, deadline)?;
    if let Some(saved_provider) = saved_provider {
        // Config layers can merge provider fields. Refuse definitions that
        // could retain a different auth mechanism, extra headers or transport.
        if !plain_responses_provider(&providers[saved_provider])
            || !provider_can_be_overridden(connection, saved_provider, deadline)
        {
            return None;
        }
    }
    let selected = static_responses_route(&providers[provider], provider)?;
    (&selected.credential == proof.credential && (proof.still_available)()).then_some(selected)
}

pub(super) fn read_recovery_providers(
    connection: &mut CodexConnection,
    cwd: &str,
    deadline: Instant,
) -> Option<Value> {
    if !Path::new(cwd).is_absolute() {
        return None;
    }
    let mut response = read_rpc(
        connection,
        "config/read",
        json!({"cwd":cwd,"includeLayers":false}),
        deadline,
    )
    .ok()?;
    let providers = response
        .get_mut("config")?
        .get_mut("model_providers")?
        .take();
    providers.is_object().then_some(providers)
}

pub(super) fn plain_responses_provider(config: &Value) -> bool {
    config["wire_api"] == "responses"
        && [
            "auth",
            "env_key",
            "gateway_oauth",
            "aws",
            "model_catalog_url",
            "project_id",
            "location",
            "credential_file",
            "capabilities",
        ]
        .into_iter()
        .all(|key| absent_or_null(config, key))
        && ["http_headers", "env_http_headers", "query_params"]
            .into_iter()
            .all(|key| {
                absent_or_null(config, key) || config[key].as_object().is_some_and(Map::is_empty)
            })
        && [
            "requires_openai_auth",
            "supports_websockets",
            "supports_standalone_web_search",
        ]
        .into_iter()
        .all(|key| {
            matches!(
                config.get(key),
                None | Some(Value::Null | Value::Bool(false))
            )
        })
}

pub(super) fn static_responses_route(config: &Value, provider: &str) -> Option<StaticResponsesRoute> {
    use sha2::{Digest, Sha256};
    if !custom_provider_id(provider) || !plain_responses_provider(config) {
        return None;
    }
    let endpoint = required_string(config, "base_url")?;
    let url = reqwest::Url::parse(endpoint).ok()?;
    // Require a literal loopback Responses endpoint with an explicit port.
    let port = url.port().filter(|port| *port != 0)?;
    if endpoint != format!("http://127.0.0.1:{port}/v1") {
        return None;
    }
    let key = required_string(config, "experimental_bearer_token")?;
    if key.len() < 20 || !key.bytes().all(|byte| byte.is_ascii_graphic()) {
        return None;
    }
    let sha256 = Sha256::digest(key.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Some(StaticResponsesRoute {
        credential: RecoveryCredential {
            endpoint: endpoint.to_owned(),
            sha256,
        },
        bearer: key.to_owned(),
    })
}

pub(super) fn provider_can_be_overridden(
    connection: &mut CodexConnection,
    saved_provider: &str,
    deadline: Instant,
) -> bool {
    // Managed definitions win over request config. An effective profile read
    // on its own does not show whether our session override can take priority.
    let Ok(response) = read_rpc(connection, "configRequirements/read", json!({}), deadline) else {
        return false;
    };
    match response.get("requirements") {
        Some(Value::Null) => true,
        Some(Value::Object(requirements)) => match requirements.get("modelProviders") {
            None | Some(Value::Null) => true,
            Some(Value::Object(providers)) => !providers.contains_key(saved_provider),
            _ => false,
        },
        _ => false,
    }
}

pub(super) fn require_cold_thread(
    connection: &mut CodexConnection,
    target: &SessionAddress,
    observation: &RecoveryObservation,
    deadline: Instant,
) -> Result<(), ReadError> {
    let boundary = &observation.boundary;
    let refusal =
        || ReadError("Codex alternate recovery requires a verified unloaded thread".into());
    let mut cursor: Option<String> = None;
    let mut seen_cursors = HashSet::new();
    for _ in 0..THREAD_PAGE_LIMIT {
        let page = read_rpc(
            connection,
            "thread/loaded/list",
            json!({"cursor": cursor, "limit": THREAD_PAGE_SIZE}),
            deadline,
        )?;
        let loaded = page["data"]
            .as_array()
            .filter(|loaded| loaded.len() <= THREAD_PAGE_SIZE)
            .ok_or_else(refusal)?;
        if loaded.iter().any(|id| {
            id.as_str()
                .is_none_or(|id| !valid_id(id) || id == target.native_session_id)
        }) {
            return Err(refusal());
        }
        if absent_or_null(&page, "nextCursor") {
            let reply = read_rpc(
                connection,
                "thread/read",
                json!({"threadId": target.native_session_id, "includeTurns": false}),
                deadline,
            )?;
            let thread = &reply["thread"];
            if thread["id"] == target.native_session_id
                && thread["cwd"] == boundary.cwd
                && thread["modelProvider"] == boundary.provider
                && thread["model"].as_str() == boundary.model.as_deref()
                && (thread["status"]["type"] == "notLoaded"
                    || thread["status"]["type"] == "systemError"
                        && thread["canAcceptDirectInput"] == true)
                && observation.matches_thread(thread, &target.native_session_id)
                && is_quiescent(thread)
            {
                return Ok(());
            }
            return Err(refusal());
        }
        let next = required_string(&page, "nextCursor")
            .filter(|next| seen_cursors.insert((*next).to_owned()))
            .ok_or_else(refusal)?;
        cursor = Some(next.to_owned());
    }
    Err(refusal())
}

pub(super) fn map_override_error(error: RpcError) -> SubmitError {
    // A native rejection can include input configuration. Keep the bearer
    // out of task diagnostics while preserving the existing outcome semantics.
    match map_rpc_error(error) {
        SubmitError::DefinitelyNotSent { .. } => {
            not_sent("Codex rejected the cold recovery override")
        }
        _ => SubmitError::OutcomeUnknown {
            receipt: None,
            reason: "Codex cold recovery resume outcome is unknown".into(),
        },
    }
}
