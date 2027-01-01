use super::*;

async fn response(request: reqwest::RequestBuilder, expected: u16) -> Value {
    let reply = request
        .header(reqwest::header::COOKIE, "owner=test")
        .send()
        .await
        .unwrap();
    let status = reply.status().as_u16();
    let body = reply.text().await.unwrap();
    assert_eq!(status, expected, "{body}");
    serde_json::from_str(&body).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn profile_only_ahap_adapter_creates_sends_answers_and_stops_on_owner_pages() {
    // This name is not present in the core manifest or web picker.
    let harness = "fixture-fennec";
    let host = "fixture-host";
    let dir = tempfile::Builder::new()
        .prefix("herder-profile-ahap-")
        .tempdir_in(std::env::var_os("HOME").unwrap())
        .unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let (db, gate) = seed(&root);
    let executable = root.join("adapter");
    fs::copy(env!("CARGO_BIN_EXE_http-test-peer"), &executable).unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    let profile = root.join("profile.json");
    private(
        &profile,
        &json!({
            "database":db, "gate":gate, "generation":"generation",
            "owner":{"kind":harness,"principal":"owner","node":host,"instance":"own-fennec",
                "executable":executable,"code_home":root,"cwd":root,"restrict_cwd":true,
                "ahap_args":["--profile-ahap",host]}
        })
        .to_string(),
    );
    let list = write_list(&root, &[&profile]);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sso = format!("http://{}/check", listener.local_addr().unwrap());
    let auth = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new()
                .fallback(|| async { (StatusCode::NO_CONTENT, [("X-GPTAdmin-User", "owner")]) }),
        )
        .await
    });
    let herder = spawn(&root, &[&profile], &list, &sso);
    let base = &herder.base;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    let hosts = response(client.get(format!("{base}/api/fleet/hosts")), 200).await;
    assert!(
        hosts["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["hostId"] == host && row["createHarnesses"] == json!([harness])),
        "{hosts}"
    );

    let create = response(client.post(format!("{base}/api/fleet/create")).json(&json!({
        "inputId":"create-from-page","harness":harness,"hostId":host,"name":"Fixture Chat","cwd":root
    })), 201).await;
    assert_eq!(create["inputId"], "create-from-page", "{create}");
    assert_eq!(create["state"], "created", "{create}");
    assert_eq!(
        create["address"],
        json!({"hostId":host,"harness":harness,"nativeSessionId":"native-fixture"})
    );
    let chat = format!("{base}/api/sessions/{harness}/native-fixture");
    let sent = response(client.post(format!("{chat}/message")).json(&json!({
        "inputId":"send-from-page","hostId":host,"message":"fixture message","mode":"queue","humanRequested":true
    })), 200).await;
    assert_eq!(sent["admitted"], true, "{sent}");
    let rendered = response(client.get(format!("{chat}/details?hostId={host}")), 200).await;
    assert_eq!(
        rendered["messages"][0]["text"], "fixture message",
        "{rendered}"
    );

    let permission = response(
        client.get(format!("{chat}/permissions-actionable?hostId={host}")),
        200,
    )
    .await;
    assert_eq!(permission["state"], "actionable", "{permission}");
    assert_eq!(permission["permissionId"], "allow-fixture", "{permission}");
    let answered = response(
        client
            .post(format!("{chat}/permissions/allow-fixture"))
            .json(&json!({
                "hostId":host,"response":"allow","detailHash":permission["detailHash"]
            })),
        200,
    )
    .await;
    assert_eq!(answered["state"], "request_gone", "{answered}");

    let stop = response(
        client.post(format!("{chat}/stop")).json(&json!({
            "inputId":"stop-from-page","hostId":host
        })),
        200,
    )
    .await;
    assert_eq!(stop["nativeInterrupt"], "acknowledged", "{stop}");
    println!("profile-only AHAP: discovered, created, delivered, answered, stopped");
    drop(herder);
    auth.abort();
    let _ = auth.await;
}
