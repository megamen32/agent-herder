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
