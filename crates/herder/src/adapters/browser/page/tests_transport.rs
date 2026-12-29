#[tokio::test]
async fn direct_sites_never_issue_bezbrowser_cdp_commands() {
    let direct_methods = Arc::new(Mutex::new(Vec::new()));
    let direct_listener = crate::test_ports::loopback_listener_async();
    let direct_address = direct_listener.local_addr().unwrap();
    let direct_methods_for_server = Arc::clone(&direct_methods);
    let direct_server = tokio::spawn(async move {
        let (stream, _) = direct_listener.accept().await.unwrap();
        let mut socket = accept_async(stream).await.unwrap();
        for _ in 0..3 {
            let Some(Ok(Message::Text(frame))) = socket.next().await else {
                return;
            };
            let request: Value = serde_json::from_str(&frame).unwrap();
            direct_methods_for_server
                .lock()
                .unwrap()
                .push(request["method"].as_str().unwrap().to_owned());
            let result = if request["method"] == "Target.getTargetInfo" {
                json!({"targetInfo":{"targetId":"target","browserContextId":"context"}})
            } else {
                json!({"result":{"value":true}})
            };
            socket
                .send(Message::Text(
                    json!({"id":request["id"],"result":result})
                        .to_string()
                        .into(),
                ))
                .await
                .unwrap();
        }
    });
    let direct_identity = CdpTargetIdentity {
        node_id: "node".into(),
        instance_id: "instance".into(),
        browser_context_id: "context".into(),
        target_id: "target".into(),
    };
    let direct = CdpConnection::connect_page_with_timeout(
        &format!("ws://{direct_address}/devtools/page/target"),
        direct_identity,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    let mut direct = PageConnection::from(direct);
    direct
        .site("fill", json!({"cdpInput":true}), || "fill".into())
        .await
        .unwrap();
    direct
        .site("click", json!({"cdpClick":true}), || "click".into())
        .await
        .unwrap();
    direct.close().await;
    direct_server.await.unwrap();
    assert_eq!(
        direct_methods.lock().unwrap().as_slice(),
        [
            "Target.getTargetInfo",
            "Runtime.evaluate",
            "Runtime.evaluate"
        ]
    );
    assert!(direct_methods.lock().unwrap().iter().all(|method| {
        !method.starts_with("Input.")
            && !matches!(
                method.as_str(),
                "Emulation.setFocusEmulationEnabled"
                    | "Page.setWebLifecycleState"
                    | "Emulation.setIdleOverride"
            )
    }));
}

#[cfg(unix)]
#[tokio::test]
async fn extension_sites_never_issue_bezbrowser_cdp_commands() {
    let token = "a".repeat(32);
    let token_path =
        std::env::temp_dir().join(format!("herder-extension-token-{}", std::process::id()));
    let _ = std::fs::remove_file(&token_path);
    use std::{
        io::Write,
        os::unix::fs::{OpenOptionsExt, PermissionsExt},
    };
    let mut token_file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&token_path)
        .unwrap();
    token_file.write_all(token.as_bytes()).unwrap();
    assert_eq!(
        std::fs::metadata(&token_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let extension_address = crate::test_ports::loopback_listener_async()
        .local_addr()
        .unwrap();
    let link = ExtensionLink::bind(extension_address, &token_path, "zai")
        .await
        .unwrap();
    let mut request = format!("ws://{extension_address}/browser-extension")
        .into_client_request()
        .unwrap();
    request.headers_mut().insert(
        "Origin",
        "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            .parse()
            .unwrap(),
    );
    let (mut socket, _) = connect_async(request).await.unwrap();
    socket
        .send(Message::Text(
            json!({"type":"hello","version":1,"provider":"zai","token":token})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    assert!(socket.next().await.is_some());
    let extension_calls = Arc::new(Mutex::new(Vec::new()));
    let extension_calls_for_client = Arc::clone(&extension_calls);
    let client = tokio::spawn(async move {
        for _ in 0..2 {
            let Some(Ok(Message::Text(frame))) = socket.next().await else {
                return;
            };
            let request: Value = serde_json::from_str(&frame).unwrap();
            extension_calls_for_client
                .lock()
                .unwrap()
                .push(request["operation"].clone());
            socket
                .send(Message::Text(
                    json!({"id":request["id"],"ok":true,"result":true})
                        .to_string()
                        .into(),
                ))
                .await
                .unwrap();
        }
    });
    let mut extension = PageConnection::anchor(link, identity());
    extension
        .site("fill", json!({"cdpInput":true}), || "fill".into())
        .await
        .unwrap();
    extension
        .site("click", json!({"cdpClick":true}), || "click".into())
        .await
        .unwrap();
    client.await.unwrap();
    let _ = std::fs::remove_file(token_path);
    assert_eq!(extension_calls.lock().unwrap().as_slice(), ["site", "site"]);
    assert!(extension_calls.lock().unwrap().iter().all(|operation| {
        !matches!(
            operation.as_str(),
            Some("Input.insertText")
                | Some("Input.dispatchKeyEvent")
                | Some("Emulation.setFocusEmulationEnabled")
                | Some("Page.setWebLifecycleState")
                | Some("Emulation.setIdleOverride")
        )
    }));
}

#[cfg(not(unix))]
#[tokio::test]
async fn extension_token_without_native_authority_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let token = root.path().join("token");
    std::fs::write(&token, "a".repeat(32)).unwrap();
    let address = "127.0.0.1:1".parse().unwrap();
    match ExtensionLink::bind(address, &token, "zai").await {
        Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::Unsupported),
        Ok(_) => panic!("extension bound without native token authority"),
    }
}
