use super::*;

#[test]
fn discovery_and_errors_use_the_current_mcp_envelope() {
    let profile = Profile::new("opencode", &["init", "listSessions"]).unwrap();
    let meta = json!({(binding::VERSION_KEY):binding::VERSION,(binding::CAPABILITIES_KEY):{}});
    let inputs = [
        json!({"jsonrpc":"2.0","id":"info","method":"server/discover","params":{"_meta":meta}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{"_meta":meta}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"_meta":meta,"name":"unknown"}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/list","params":{"_meta":{}}}),
        json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}}),
        binding::Wire::Mcp.request(5, "initialize", &json!({"harness":"opencode","ahapVersion":"0.1"})).unwrap(),
        binding::Wire::Mcp.request(6, "init", &json!({})).unwrap(),
        binding::Wire::Mcp.request(7, "listSessions", &json!({})).unwrap(),
    ].into_iter().map(|frame| Ok(Input::Request(format!("{frame}\n").into_bytes())));
    let mut output = Vec::new();
    serve(&profile, inputs, &mut output, |call| match call.method() {
        "init" => Observation::Reply(Ok(Value::Null)),
        "listSessions" => Observation::Reply(Err(fault(-32000, "unavailable"))),
        _ => panic!("unexpected adapter invocation"),
    })
    .unwrap();
    let frames: Vec<Value> = std::str::from_utf8(&output)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(frames.len(), 7);
    assert_eq!(frames[0]["id"], "info");
    assert_eq!(
        frames[0]["result"]["supportedVersions"],
        json!([binding::VERSION])
    );
    assert_eq!(frames[1]["result"]["tools"].as_array().unwrap().len(), 3);
    // MCP 2026-07-28 CacheableResult requires hints on both discovery results.
    // No cache may reuse our adapter's profile across authorization contexts.
    for result in [&frames[0]["result"], &frames[1]["result"]] {
        assert_eq!(result["ttlMs"], 0);
        assert_eq!(result["cacheScope"], "private");
    }
    assert_eq!(frames[2]["error"]["code"], -32602);
    assert_eq!(frames[3]["error"]["code"], -32022);
    assert_eq!(
        frames[4]["result"]["structuredContent"]["harness"],
        "opencode"
    );
    assert_eq!(
        frames[5]["result"].get("structuredContent"),
        Some(&Value::Null)
    );
    assert_eq!(frames[6]["result"]["isError"], true);
    assert_eq!(
        binding::Wire::Mcp.reply(frames[6].clone()).unwrap()["error"]["code"],
        -32000
    );
}

#[test]
fn oversized_tool_result_reports_loss_without_retry_evidence() {
    let frame = reply(json!("big"), Ok(binding::complete(json!("x".repeat(8192)))));
    let bytes = bounded(frame, 1024).unwrap();
    assert!(bytes.len() < 1024);
    let wrapped: Value = serde_json::from_slice(&bytes).unwrap();
    let error = binding::Wire::Mcp.reply(wrapped).unwrap();
    assert_eq!(error["id"], "big");
    assert_eq!(error["error"]["code"], -32001);
    assert!(error["error"].get("data").is_none());
}

#[test]
fn mcp_request_transition_routes_without_an_io_adapter() {
    let profile = Profile::new("opencode", &["init", "listSessions"]).unwrap();
    let mut connection = Connection::mcp(&profile);
    let meta = json!({(binding::VERSION_KEY):binding::VERSION,(binding::CAPABILITIES_KEY):{}});
    let cases = [
        (
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":meta}}),
            1,
            None,
        ),
        (
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{"_meta":meta,"cursor":"bad"}}),
            2,
            Some(-32602),
        ),
        (
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"_meta":meta,"name":"unknown"}}),
            3,
            Some(-32602),
        ),
        (
            binding::Wire::Mcp
                .request(4, "initialize", &json!({"harness":"other","ahapVersion":"0.1"}))
                .unwrap(),
            4,
            Some(-32602),
        ),
        (
            json!({"jsonrpc":"2.0","id":5,"method":"unknown","params":{"_meta":meta}}),
            5,
            Some(-32601),
        ),
    ];
    for (frame, id, error) in cases {
        let input = Input::Request(format!("{frame}\n").into_bytes());
        let Step::Emit(reply) = transition(&profile, &mut connection, input).unwrap() else {
            panic!("request {id} must reply without invoking the provider");
        };
        assert_eq!(reply["id"], id);
        if let Some(code) = error {
            assert_eq!(reply["error"]["code"], code);
        } else {
            let names: Vec<_> = reply["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|tool| tool["name"].as_str().unwrap())
                .collect();
            assert_eq!(names, vec![binding::DESCRIBE, "ahap_init", "ahap_list_sessions"]);
        }
    }

    let notification = Input::Request(
        b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\"}\n".to_vec(),
    );
    assert!(matches!(
        transition(&profile, &mut connection, notification).unwrap(),
        Step::Ignore
    ));
    let unterminated = Input::Request(b"{}".to_vec());
    assert!(matches!(
        transition(&profile, &mut connection, unterminated),
        Err(error) if error.kind() == io::ErrorKind::InvalidData
    ));

    let init = binding::Wire::Mcp.request(6, "init", &json!({})).unwrap();
    let Step::Invoke(id, call) = transition(
        &profile,
        &mut connection,
        Input::Request(format!("{init}\n").into_bytes()),
    )
    .unwrap()
    else {
        panic!("init must return an invocation rather than perform one");
    };
    assert_eq!(id, 6);
    assert_eq!(call.method(), "init");
    let init = connection.complete(&profile, id, call, Observation::Reply(Ok(Value::Null)));
    assert_eq!(tool_response(init)["result"]["structuredContent"], Value::Null);

    let list = binding::Wire::Mcp.request(7, "listSessions", &json!({})).unwrap();
    let Step::Invoke(id, call) = transition(
        &profile,
        &mut connection,
        Input::Request(format!("{list}\n").into_bytes()),
    )
    .unwrap()
    else {
        panic!("listSessions must return a typed provider invocation");
    };
    assert_eq!(id, 7);
    assert_eq!(call.method(), "listSessions");
    let response =
        connection.complete(&profile, id, call, Observation::Reply(Err(fault(-32000, "unavailable"))));
    assert_eq!(tool_response(response)["result"]["isError"], true);
}
