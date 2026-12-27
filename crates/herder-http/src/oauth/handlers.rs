use super::*;

pub(super) async fn as_metadata(State(service): State<Arc<OAuthService>>) -> Json<Value> {
    Json(json!({
        "issuer": service.issuer,
        "authorization_response_iss_parameter_supported": true,
        "authorization_endpoint": format!("{}/oauth/authorize", service.issuer),
        "token_endpoint": format!("{}/oauth/token", service.issuer),
        "registration_endpoint": format!("{}/oauth/register", service.issuer),
        "revocation_endpoint": format!("{}/oauth/revoke", service.issuer),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "token_endpoint_auth_methods_supported": ["none"],
        "code_challenge_methods_supported": ["S256"],
        "scopes_supported": [OWNER_SCOPE, OFFLINE_SCOPE],
    }))
}
pub(super) async fn register(
    State(service): State<Arc<OAuthService>>,
    request_id: RequestId,
    headers: HeaderMap,
    body: Result<axum::body::Bytes, BytesRejection>,
) -> Response {
    let body = match body {
        Ok(body) => body,
        Err(error) => {
            return request_id.respond(
                "oauth",
                REGISTER,
                "invalid_request",
                None,
                error.into_response(),
            );
        }
    };
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"));
    if !content_type {
        let response = (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Json(json!({"error":"invalid_client_metadata","error_description":"application/json is required"})),
        )
            .into_response();
        return request_id.respond("oauth", REGISTER, "invalid_request", None, response);
    }
    // Keep RFC 7591 error responses without putting parser text in the journal.
    let form: RegisterForm = match serde_json::from_slice(&body) {
        Ok(form) => form,
        Err(error) => {
            let response = (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":"invalid_client_metadata","error_description":error.to_string()})),
            )
                .into_response();
            return request_id.respond("oauth", REGISTER, "invalid_request", None, response);
        }
    };
    match service.register_client(form).await {
        Ok(value) => {
            let response = (StatusCode::CREATED, Json(&value)).into_response();
            request_id.respond(
                "oauth",
                REGISTER,
                "client_registered",
                value["client_id"].as_str(),
                response,
            )
        }
        Err(error) => {
            let response =
                (StatusCode::BAD_REQUEST, Json(json!({"error":error.wire}))).into_response();
            request_id.respond("oauth", REGISTER, error.reason, None, response)
        }
    }
}
pub(super) async fn authorize(
    State(service): State<Arc<OAuthService>>,
    request_id: RequestId,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
    query: Result<Query<AuthorizeQuery>, QueryRejection>,
) -> Response {
    let Query(query) = match query {
        Ok(query) => query,
        Err(error) => {
            return request_id.respond(
                "oauth",
                AUTHORIZE,
                "invalid_request",
                None,
                error.into_response(),
            );
        }
    };
    let client_id = query.client_id.clone();
    let state_value = query.state.clone();
    let redirect_uri = query.redirect_uri.clone();
    let (reason, response) = match service.begin(query, &headers).await {
        Ok(transaction) => {
            let response = Html(format!(
            "<html><body><h1>Connect BezHarness</h1><form method=\"post\" action=\"/oauth/consent\"><input type=\"hidden\" name=\"transaction\" value=\"{transaction}\"><input type=\"hidden\" name=\"client_id\" value=\"{}\"><input type=\"hidden\" name=\"redirect_uri\" value=\"{}\"><input type=\"hidden\" name=\"state\" value=\"{}\"><button>Allow</button></form></body></html>",
            html_escape(&client_id),
            html_escape(&redirect_uri),
            html_escape(&state_value),
        ))
        .into_response();
            ("authorization_started", response)
        }
        Err(error) if error.wire == "owner_sso_required" => {
            // Send the browser to owner SSO ourselves: a proxy-level redirect
            // puts the authorize URL into `rd` unencoded, so the SSO keeps only
            // the part before the first `&` and the flow comes back broken.
            let back = format!(
                "{}/oauth/authorize?{}",
                service.issuer(),
                raw.unwrap_or_default()
            );
            let login = std::env::var("AGENT_HERDER_SSO_LOGIN_URL")
                .unwrap_or_else(|_| OWNER_SSO_LOGIN.into());
            match reqwest::Url::parse_with_params(&login, [("rd", back.as_str())]) {
                Ok(url) => (error.reason, Redirect::to(url.as_str()).into_response()),
                Err(_) => ("owner_sso_redirect_invalid", oauth_error(error)),
            }
        }
        Err(error) => (error.reason, oauth_error(error)),
    };
    request_id.respond("oauth", AUTHORIZE, reason, Some(&client_id), response)
}
pub(super) async fn consent(
    State(service): State<Arc<OAuthService>>,
    request_id: RequestId,
    headers: HeaderMap,
    form: Result<Form<HashMap<String, String>>, FormRejection>,
) -> Response {
    let Form(form) = match form {
        Ok(form) => form,
        Err(error) => {
            return request_id.respond(
                "oauth",
                CONSENT,
                "invalid_request",
                None,
                error.into_response(),
            );
        }
    };
    let client = form.get("client_id").map(String::as_str);
    let (reason, response) = match service.approve(&form, &headers).await {
        Ok((code, redirect_uri)) => {
            let (Some(state), Ok(mut location)) =
                (form.get("state"), reqwest::Url::parse(&redirect_uri))
            else {
                let error = Denied::from("invalid_authorization_transaction");
                return request_id.respond(
                    "oauth",
                    CONSENT,
                    error.reason,
                    client,
                    oauth_error(error),
                );
            };
            let response_param = |key: &str| matches!(key, "code" | "state" | "iss");
            if let Some(query) = location.query()
                && location.query_pairs().any(|(key, _)| response_param(&key))
            {
                // Use decoded names to spot collisions, retaining the original bytes of other pairs.
                let mut decoded = location.query_pairs();
                let retained = query
                    .split('&')
                    .filter(|pair| {
                        pair.is_empty()
                            || decoded.next().is_some_and(|(key, _)| !response_param(&key))
                    })
                    .collect::<Vec<_>>()
                    .join("&");
                location.set_query((!retained.is_empty()).then_some(&retained));
            }
            location
                .query_pairs_mut()
                .append_pair("code", &code)
                .append_pair("state", state)
                .append_pair("iss", service.issuer());
            (
                "consent_granted",
                // The callback must receive a GET, not the owner's consent POST.
                Redirect::to(location.as_str()).into_response(),
            )
        }
        Err(error) => (error.reason, oauth_error(error)),
    };
    request_id.respond("oauth", CONSENT, reason, client, response)
}
pub(super) async fn token(
    State(service): State<Arc<OAuthService>>,
    request_id: RequestId,
    headers: HeaderMap,
    form: Result<Form<TokenForm>, FormRejection>,
) -> Response {
    let Form(mut form) = match form {
        Ok(form) => form,
        Err(error) => {
            return request_id.respond(
                "oauth",
                TOKEN,
                "invalid_request",
                None,
                error.into_response(),
            );
        }
    };
    if form.client_id.is_empty() {
        match basic_client_id(&headers) {
            Some(id) => form.client_id = id,
            None => {
                let response = (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({"error":"invalid_client"})),
                )
                    .into_response();
                let reason = if headers.contains_key(header::AUTHORIZATION) {
                    "malformed_client_authorization"
                } else {
                    "missing_client_id"
                };
                return request_id.respond("oauth", TOKEN, reason, None, response);
            }
        }
    }
    let client_id = form.client_id.clone();
    let result = if form.grant_type == "authorization_code" {
        service.exchange(form).await
    } else if form.grant_type == "refresh_token" {
        service.refresh(form).await
    } else {
        Err(Denied::new(
            "unsupported_grant_type",
            "unsupported_grant_type",
        ))
    };
    let (reason, response) = match result {
        Ok(value) => ("token_issued", Json(value).into_response()),
        Err(error) => (
            error.reason,
            (StatusCode::BAD_REQUEST, Json(json!({"error":error.wire}))).into_response(),
        ),
    };
    request_id.respond("oauth", TOKEN, reason, Some(&client_id), response)
}

pub(crate) fn oauth_error(error: Denied) -> Response {
    let status = match error.wire.as_str() {
        "owner_sso_required" => StatusCode::UNAUTHORIZED,
        "owner_sso_unavailable" => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::BAD_REQUEST,
    };
    (status, Json(json!({"error":error.wire}))).into_response()
}
pub(super) async fn revoke(
    State(service): State<Arc<OAuthService>>,
    request_id: RequestId,
    form: Result<Form<RevokeForm>, FormRejection>,
) -> Response {
    let Form(form) = match form {
        Ok(form) => form,
        Err(error) => {
            return request_id.respond(
                "oauth",
                REVOKE,
                "invalid_request",
                None,
                error.into_response(),
            );
        }
    };
    let _operation = service.operation.lock().await;
    let outcome = match service.begin_write().await {
        Ok((lock, mut state)) => {
            let digest = hash(&form.token);
            let grant_id = state
                .access
                .iter()
                .find(|token| token.hash == digest)
                .map(|token| token.grant_id.clone())
                .or_else(|| {
                    state
                        .refresh
                        .iter()
                        .find(|token| token.hash == digest)
                        .map(|token| token.grant_id.clone())
                });
            if let Some(grant_id) = grant_id.filter(|id| {
                state
                    .grants
                    .iter()
                    .any(|grant| grant.id == *id && grant.client_id == form.client_id)
            }) {
                for grant in &mut state.grants {
                    if grant.id == grant_id {
                        grant.revoked = true;
                    }
                }
                for token in &mut state.access {
                    if token.grant_id == grant_id {
                        token.revoked = true;
                    }
                }
                for token in &mut state.refresh {
                    if token.grant_id == grant_id {
                        token.revoked = true;
                    }
                }
                match service.save(lock, state).await {
                    Ok(()) => Ok("token_revoked"),
                    Err(error) => Err(Denied::from(error).reason),
                }
            } else {
                Ok("no_matching_grant")
            }
        }
        Err(error) => Err(Denied::from(error).reason),
    };
    // RFC 7009: 503 tells the client that the token still exists and to ask again.
    let (reason, status) = match outcome {
        Ok(reason) => (reason, StatusCode::OK),
        Err(reason) => (reason, StatusCode::SERVICE_UNAVAILABLE),
    };
    request_id.respond(
        "oauth",
        REVOKE,
        reason,
        Some(&form.client_id),
        status.into_response(),
    )
}
