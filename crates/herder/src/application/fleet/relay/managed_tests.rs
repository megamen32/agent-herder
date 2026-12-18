use super::*;
use std::{
    io::{Read, Write},
    net::TcpListener,
};

#[tokio::test]
async fn managed_descriptor_and_sse_use_authenticated_header_only_binding() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let target = "mcp:shell:fixture:child";
    let binding = "a".repeat(64);
    let expected_path = "/connection/bound.bWNwOnNoZWxsOmZpeHR1cmU6Y2hpbGQ/mcp";
    let server_binding = binding.clone();
    let server = std::thread::spawn(move || {
        for step in 0..4 {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut bytes = Vec::new();
            let mut buf = [0; 4096];
            let header_end = loop {
                let n = socket.read(&mut buf).unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&buf[..n]);
                if let Some(i) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                    break i + 4;
                }
            };
            let raw_headers = String::from_utf8(bytes[..header_end].to_vec()).unwrap();
            let headers = raw_headers.to_lowercase();
            assert!(headers.contains("authorization: bearer fixture-owner\r\n"));
            let length: usize = headers
                .lines()
                .find_map(|l| l.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            while bytes.len() < header_end + length {
                let n = socket.read(&mut buf).unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&buf[..n]);
            }
            let request: Value =
                serde_json::from_slice(&bytes[header_end..header_end + length]).unwrap();
            let id = request.get("id").cloned().unwrap_or(Value::Null);
            let body = match step {
                0 => json!({"jsonrpc":"2.0","id":id,"result":{}}).to_string(),
                1 => String::new(),
                2 => {
                    assert_eq!(request["params"]["name"], "discover");
                    assert_eq!(
                        request["params"]["arguments"],
                        json!({"query":target,"detail":"full"})
                    );
                    json!({"jsonrpc":"2.0","id":id,"result":{"structuredContent":{"servers":[{"server_id":target,"meta":{"parent_server_id":"shell:fixture","child_ref":"child"},"managed_connection":{"target":target,"endpoint":expected_path,"binding_generation":server_binding}}]}}}).to_string()
                }
                _ => {
                    assert!(raw_headers.starts_with(&format!("POST {expected_path} HTTP/1.1\r\n")));
                    assert!(!headers.lines().next().unwrap().contains(&server_binding));
                    assert!(headers.contains(&format!(
                        "gptadmin-connection-binding: {server_binding}\r\n"
                    )));
                    assert!(headers.contains("mcp-method: subscriptions/listen\r\n"));
                    assert!(headers.contains("mcp-protocol-version: 2026-07-28\r\n"));
                    assert_eq!(
                        request["params"]["_meta"]["io.modelcontextprotocol/clientInfo"]["version"],
                        env!("CARGO_PKG_VERSION")
                    );
                    format!(
                        "data: {}\n\ndata: {}\n\n",
                        json!({"jsonrpc":"2.0","method":"notifications/subscriptions/acknowledged","params":{"notifications":{"resourceSubscriptions":["fixture://inbox"]},"_meta":{"io.modelcontextprotocol/subscriptionId":id}}}),
                        json!({"jsonrpc":"2.0","method":"notifications/resources/updated","params":{"uri":"fixture://inbox","_meta":{"io.modelcontextprotocol/subscriptionId":id}}})
                    )
                }
            };
            let content_type = if step == 3 {
                "text/event-stream"
            } else {
                "application/json"
            };
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    let mut headers = HeaderMap::new();
    headers.insert(
        reqwest::header::AUTHORIZATION,
        HeaderValue::from_static("Bearer fixture-owner"),
    );
    let relay = Relay::new(
        Url::parse(&format!("http://{address}/mcp")).unwrap(),
        headers,
    )
    .unwrap();
    let descriptor = relay.managed_descriptor(target).await.unwrap();
    let mut stream = relay
        .managed_listen(&descriptor, "fixture://inbox")
        .await
        .unwrap();
    assert_eq!(stream.next_update().await.unwrap(), "fixture://inbox");
    server.join().unwrap();
}

#[test]
fn managed_descriptor_rejects_noncanonical_rows_and_digest_in_path() {
    let target = "mcp:shell:fixture:child";
    let path = "/connection/bound.bWNwOnNoZWxsOmZpeHR1cmU6Y2hpbGQ/mcp";
    let binding = "a".repeat(64);
    let row = json!({"server_id":target,"meta":{"parent_server_id":"shell:fixture","child_ref":"child"},"managed_connection":{"target":target,"endpoint":path,"binding_generation":binding}});
    let origin = Url::parse("https://owner.gptadmin.bezrabotnyi.com/mcp").unwrap();
    assert!(
        validate_managed_descriptor(&origin, target, &json!({"servers":[row.clone()]})).is_ok()
    );
    for bad in [
        format!("{path}?binding={binding}"),
        path.replace("/mcp", &format!(".{binding}/mcp")),
        "https://evil.example/mcp".into(),
        "/server/child/mcp".into(),
    ] {
        let mut altered = row.clone();
        altered["managed_connection"]["endpoint"] = bad.into();
        assert!(
            validate_managed_descriptor(&origin, target, &json!({"servers":[altered]})).is_err()
        );
    }
    assert!(
        validate_managed_descriptor(&origin, "child", &json!({"servers":[row.clone()]})).is_err()
    );
    assert!(
        validate_managed_descriptor(
            &origin,
            target,
            &json!({"servers":[row.clone(),row.clone()]})
        )
        .is_err()
    );
    assert!(
        validate_managed_descriptor(
            &origin,
            target,
            &json!({"servers":[row.clone(), {"server_id":"mcp:shell:other:child"}]})
        )
        .is_err()
    );
    assert!(
        validate_managed_descriptor(
            &Url::parse("http://owner.example/mcp").unwrap(),
            target,
            &json!({"servers":[row.clone()]})
        )
        .is_err()
    );
    let mut bad = row;
    bad["meta"]["child_ref"] = "other".into();
    assert!(validate_managed_descriptor(&origin, target, &json!({"servers":[bad]})).is_err());
}

#[tokio::test]
async fn managed_discovery_requires_owner_authorization_before_network() {
    let relay = Relay::new(
        Url::parse("https://owner.example/mcp").unwrap(),
        HeaderMap::new(),
    )
    .unwrap();
    assert!(matches!(
        relay.managed_descriptor("mcp:shell:fixture:child").await,
        Err("gptadmin_unauthorized")
    ));
}

#[test]
fn search_context_is_forwarded_to_exec_fixture() {
    let search = json!({
        "instructions": {"context": "Use gptadmin.exec only through the approved MCP seam."}
    });
    let context = instruction_context(&search).unwrap().to_owned();
    let exec = exec_arguments(
        "return await mcp.call(\"shell\",\"exec\",{});".into(),
        context,
    );

    assert_eq!(
        exec["context"],
        "Use gptadmin.exec only through the approved MCP seam."
    );
    assert_eq!(
        exec["code"],
        "return await mcp.call(\"shell\",\"exec\",{});"
    );
}

#[test]
fn missing_search_context_is_rejected() {
    assert_eq!(
        instruction_context(&json!({})),
        Err("gptadmin_instruction_context_missing")
    );
}
