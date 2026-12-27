use super::*;

const CHATGPT_REDIRECT: &str = "https://chatgpt.com/connector_platform_oauth_redirect";

#[tokio::test]
async fn warm_readers_see_grants_from_independent_writers() {
    let root = tempfile::tempdir().unwrap();
    let service = || {
        OAuthService::new(
            root.path().join("oauth.json"),
            "https://agent.example".into(),
            "https://agent.example/mcp".into(),
        )
    };
    let (reader, first, second) = (service(), service(), service());
    for service in [&reader, &first, &second] {
        assert_eq!(
            service
                .verify_access_token("fixture-missing")
                .await
                .unwrap(),
            None
        );
    }
    let (one, two) = tokio::join!(
        first.issue_local_token("owner"),
        second.issue_local_token("owner"),
    );
    let (one, two) = (one.unwrap(), two.unwrap());
    let cold = service();
    assert!(
        cold.verify_access_token(&one).await.unwrap().is_some()
            && cold.verify_access_token(&two).await.unwrap().is_some(),
        "a writer lost the other writer's grant"
    );
    assert!(
        reader.verify_access_token(&one).await.unwrap().is_some()
            && reader.verify_access_token(&two).await.unwrap().is_some(),
        "warm verifier missed a committed grant"
    );
    assert!(Arc::ptr_eq(
        &reader.load().await.unwrap(),
        &reader.load().await.unwrap()
    ));
    let response = revoke(
        State(Arc::new(first)),
        RequestId::new(),
        Ok(Form(RevokeForm {
            client_id: "local-token".into(),
            token: one.clone(),
        })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(reader.verify_access_token(&one).await.unwrap(), None);
    assert!(reader.verify_access_token(&two).await.unwrap().is_some());
}

#[tokio::test]
async fn a_revocation_that_was_not_saved_is_not_confirmed() {
    let root = tempfile::tempdir().unwrap();
    let blocked = root.path().join("file");
    std::fs::write(&blocked, "").unwrap();
    let service = Arc::new(OAuthService::new(
        blocked.join("oauth.json"),
        "https://agent.example".into(),
        "https://agent.example/mcp".into(),
    ));
    let base = serve(service.routes()).await;
    let answer = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{base}/oauth/revoke"))
        .form(&[("token", "any"), ("client_id", "client")])
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status(), 503);
}

#[tokio::test]
async fn pkce_exchange_persists_and_refresh_replay_revokes_grant() {
    let root = tempfile::tempdir().unwrap();
    let open = || {
        OAuthService::new(
            root.path().join("oauth.json"),
            "https://agent.example".into(),
            "https://agent.example/mcp".into(),
        )
    };
    let (service, other) = (open(), open());
    let client = service
        .register_client(RegisterForm {
            redirect_uris: vec![CHATGPT_REDIRECT.into()],
            client_name: Some("test".into()),
            token_endpoint_auth_method: Some("none".into()),
            grant_types: None,
            response_types: None,
            application_type: None,
        })
        .await
        .unwrap();
    let client_id = client["client_id"].as_str().unwrap().to_owned();
    let verifier = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-._~";
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let (lock, mut state) = service.begin_write().await.unwrap();
    state.codes.push(Code {
        hash: hash("code"),
        client_id: client_id.clone(),
        redirect_uri: CHATGPT_REDIRECT.into(),
        challenge,
        resource: service.resource.clone(),
        scopes: vec![OWNER_SCOPE.into(), OFFLINE_SCOPE.into()],
        subject: "owner".into(),
        expires_at: now() + CODE_TTL,
    });
    service.save(lock, state).await.unwrap();
    let (tokens, bearer) = tokio::join!(
        service.exchange(TokenForm {
            grant_type: "authorization_code".into(),
            client_id: client_id.clone(),
            code: Some("code".into()),
            redirect_uri: Some(CHATGPT_REDIRECT.into()),
            code_verifier: Some(verifier.into()),
            refresh_token: None,
            resource: Some(service.resource.clone()),
            scope: None,
        }),
        other.issue_local_token("owner"),
    );
    let tokens = tokens.unwrap();
    let bearer = bearer.unwrap();
    let access = tokens["access_token"].as_str().unwrap();
    let refresh = tokens["refresh_token"].as_str().unwrap().to_owned();
    assert_eq!(
        service.verify_access_token(access).await.unwrap(),
        Some(client_id.clone())
    );
    let rotated = other
        .refresh(TokenForm {
            grant_type: "refresh_token".into(),
            client_id: client_id.clone(),
            code: None,
            redirect_uri: None,
            code_verifier: None,
            refresh_token: Some(refresh.clone()),
            resource: Some(service.resource.clone()),
            scope: None,
        })
        .await
        .unwrap();
    assert_ne!(rotated["refresh_token"], refresh);
    // claude.ai may renew half an hour late: a night must not consist of such gaps.
    for issued in [&tokens, &rotated] {
        assert!(issued["expires_in"].as_u64().unwrap() >= 8 * 60 * 60, "{}", issued["expires_in"]);
    }
    assert!(
        service
            .refresh(TokenForm {
                grant_type: "refresh_token".into(),
                client_id,
                code: None,
                redirect_uri: None,
                code_verifier: None,
                refresh_token: Some(refresh),
                resource: Some(service.resource.clone()),
                scope: None
            })
            .await
            .is_err()
    );
    assert_eq!(service.verify_access_token(access).await.unwrap(), None);
    assert!(other.verify_access_token(&bearer).await.unwrap().is_some());
}

async fn serve(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{addr}")
}

#[tokio::test]
async fn connector_callbacks_complete_with_the_discovered_issuer() {
    let sso = serve(Router::new().route(
        "/check",
        get(|headers: HeaderMap| async move {
            if headers.get(header::COOKIE).is_some_and(|c| c == "sso=ok") {
                (StatusCode::NO_CONTENT, [("X-GPTAdmin-User", "owner")]).into_response()
            } else {
                StatusCode::UNAUTHORIZED.into_response()
            }
        }),
    ))
    .await;
    // SAFETY: the only test in this crate that reads these variables.
    unsafe {
        std::env::set_var("AGENT_HERDER_SSO_CHECK_URL", format!("{sso}/check"));
        std::env::set_var("AGENT_HERDER_SSO_LOGIN_URL", "https://sso.example/login");
    }
    let root = tempfile::tempdir().unwrap();
    let mut service = OAuthService::new(
        root.path().join("oauth.json"),
        "https://agent.example".into(),
        "https://agent.example/mcp".into(),
    );
    service.legacy_registry = Some(root.path().join("mcp-oauth-tokens.json"));
    let service = Arc::new(service);
    service.set_owner_subject("owner".into()).await;
    let base = serve(service.clone().routes()).await;
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    let mut discovery = Vec::new();
    for path in [
        "/.well-known/oauth-authorization-server",
        "/.well-known/oauth-authorization-server/mcp",
    ] {
        let meta: Value = http
            .get(format!("{base}{path}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(meta["issuer"], "https://agent.example");
        discovery.push(meta);
    }

    const CLAUDE: &str = "https://claude.ai/api/mcp/auth_callback";
    let reg = http
        .post(format!("{base}/oauth/register"))
        .json(&json!({"client_name":"Claude","redirect_uris":[CLAUDE],"grant_types":["authorization_code","refresh_token"],"response_types":["code"],"token_endpoint_auth_method":"client_secret_post","scope":"agent-herder:owner offline_access"}))
        .send()
        .await
        .unwrap();
    assert_eq!(reg.status(), StatusCode::CREATED);
    let reg: Value = reg.json().await.unwrap();
    assert_eq!(reg["token_endpoint_auth_method"], "none");
    let client_id = reg["client_id"].as_str().unwrap().to_owned();
    let callback = format!(
        "{}/callback",
        serve(Router::new().route("/callback", get(|| async { StatusCode::NO_CONTENT }),)).await
    );
    let browser = reqwest::Client::builder().no_proxy().build().unwrap();
    let legacy = root.path().join("mcp-oauth-tokens.json");
    std::fs::write(&legacy, json!({"schemaVersion":1,"clients":[{"clientId":"ahc_fixture","redirectUri":CHATGPT_REDIRECT},{"clientId":"ahc_loopback","redirectUri":callback}]}).to_string()).unwrap();
    std::fs::set_permissions(&legacy, std::fs::Permissions::from_mode(0o600)).unwrap();
    for (client_id, redirect, accepted) in [
        ("ahc_loopback".into(), callback.as_str(), true),
        (client_id, CLAUDE, true),
        ("ahc_fixture".into(), CHATGPT_REDIRECT, true),
        ("ahc_fixture".into(), CLAUDE, false),
        ("ahc_unknown".into(), CHATGPT_REDIRECT, false),
    ] {
        let verifier = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-._~";
        let state = "fixture+state /=%";
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let mut authorize = reqwest::Url::parse(&format!("{base}/oauth/authorize")).unwrap();
        authorize
            .query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &client_id)
            .append_pair("redirect_uri", redirect)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", state)
            .append_pair("scope", "agent-herder:owner offline_access");
        if redirect == CHATGPT_REDIRECT {
            authorize
                .query_pairs_mut()
                .append_pair("resource", service.resource());
        }

        // Not signed in: we redirect to SSO with the whole authorize URL in rd.
        let anon = http.get(authorize.clone()).send().await.unwrap();
        assert_eq!(anon.status(), StatusCode::SEE_OTHER);
        let login =
            reqwest::Url::parse(anon.headers()[header::LOCATION].to_str().unwrap()).unwrap();
        let rd = login
            .query_pairs()
            .find(|(k, _)| k == "rd")
            .unwrap()
            .1
            .into_owned();
        assert!(rd.starts_with("https://agent.example/oauth/authorize?"));
        assert!(rd.contains(&client_id) && rd.contains("code_challenge_method=S256"));

        let page = http
            .get(authorize)
            .header(header::COOKIE, "sso=ok")
            .send()
            .await
            .unwrap();
        if !accepted {
            assert_eq!(page.status(), StatusCode::BAD_REQUEST);
            assert!(!page.headers().contains_key(header::LOCATION));
            assert_eq!(
                page.json::<Value>().await.unwrap()["error"],
                "invalid_client"
            );
            continue;
        }
        assert_eq!(page.status(), StatusCode::OK);
        let html = page.text().await.unwrap();
        assert!(html.contains("<h1>Connect BezHarness</h1>"));
        let transaction = html
            .split_once("name=\"transaction\" value=\"")
            .and_then(|(_, rest)| rest.split('"').next())
            .unwrap()
            .to_owned();
        let form = [
            ("transaction", transaction.as_str()),
            ("client_id", client_id.as_str()),
            ("redirect_uri", redirect),
            ("state", state),
        ];
        let denied = http
            .post(format!("{base}/oauth/consent"))
            .form(&form)
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
        assert!(!denied.headers().contains_key(header::LOCATION));
        let mut tampered = form;
        tampered[3].1 = "wrong-state";
        let invalid = http
            .post(format!("{base}/oauth/consent"))
            .header(header::COOKIE, "sso=ok")
            .form(&tampered)
            .send()
            .await
            .unwrap();
        assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
        assert!(!invalid.headers().contains_key(header::LOCATION));
        let back_status = if redirect == callback {
            &browser
        } else {
            &http
        };
        let consent = back_status
            .post(format!("{base}/oauth/consent"))
            .header(header::COOKIE, "sso=ok")
            .form(&form)
            .send()
            .await
            .unwrap();
        let back = if redirect == callback {
            assert_eq!(
                consent.status(),
                StatusCode::NO_CONTENT,
                "callback must receive GET, not the consent POST"
            );
            consent.url().clone()
        } else {
            assert_eq!(consent.status(), StatusCode::SEE_OTHER);
            reqwest::Url::parse(consent.headers()[header::LOCATION].to_str().unwrap()).unwrap()
        };
        let mut returned_redirect = back.clone();
        returned_redirect.set_query(None);
        assert_eq!(returned_redirect.as_str(), redirect);
        let returned_issuers: Vec<_> = back
            .query_pairs()
            .filter_map(|(k, v)| (k == "iss").then_some(v))
            .collect();
        assert_eq!(returned_issuers, [service.issuer()]);
        let returned_states: Vec<_> = back
            .query_pairs()
            .filter_map(|(k, v)| (k == "state").then_some(v))
            .collect();
        assert_eq!(returned_states, [state]);
        let code = back
            .query_pairs()
            .find(|(k, _)| k == "code")
            .unwrap()
            .1
            .into_owned();

        let mut exchange = vec![
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("redirect_uri", redirect),
            ("code_verifier", verifier),
        ];
        let token = http.post(format!("{base}/oauth/token"));
        let token = if redirect == CHATGPT_REDIRECT {
            exchange.extend([
                ("client_id", client_id.as_str()),
                ("resource", service.resource()),
            ]);
            let mut wrong_resource = exchange.clone();
            wrong_resource.last_mut().unwrap().1 = "https://agent.example/other";
            let rejected = http
                .post(format!("{base}/oauth/token"))
                .form(&wrong_resource)
                .send()
                .await
                .unwrap();
            assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
            token
        } else {
            token.basic_auth(&client_id, Some(""))
        };
        let tokens = token.form(&exchange).send().await.unwrap();
        assert_eq!(tokens.status(), StatusCode::OK);
        let tokens: Value = tokens.json().await.unwrap();
        assert_eq!(
            service
                .verify_access_token(tokens["access_token"].as_str().unwrap())
                .await
                .unwrap()
                .as_deref(),
            Some(client_id.as_str())
        );
    }
    for meta in discovery {
        assert_eq!(meta["authorization_response_iss_parameter_supported"], true);
    }
}

#[test]
fn loopback_redirect_ignores_port() {
    assert!(same_redirect(
        "http://localhost:3118/callback",
        "http://localhost:4200/callback"
    ));
    assert!(same_redirect(
        "http://127.0.0.1/callback",
        "http://127.0.0.1:9/callback"
    ));
    assert!(!same_redirect(
        "http://localhost:1/callback",
        "http://localhost:1/other"
    ));
    assert!(!same_redirect(
        "https://a.example:1/cb",
        "https://a.example:2/cb"
    ));
}

#[test]
fn basic_client_id_accepts_case_insensitive_auth_scheme() {
    let mut headers = HeaderMap::new();
    let encoded = base64::engine::general_purpose::STANDARD.encode("registered-client:");
    headers.insert(
        header::AUTHORIZATION,
        format!("BASIC {encoded}").parse().unwrap(),
    );

    assert_eq!(
        basic_client_id(&headers).as_deref(),
        Some("registered-client")
    );
}
