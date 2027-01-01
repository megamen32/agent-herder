use super::*;

#[test]
fn only_fork_success_names_a_new_session() {
    let p = Profile::new("opencode", &["forkSession", "recover"]).unwrap();
    let fork = p.call("forkSession", json!({"id":"ses_root"})).unwrap();
    let child = json!({"ok":true,"sessionId":"ses_child"});
    assert!(fork.finish(Ok(child.clone())).is_ok());
    for bad in [
        json!({"ok":true}),
        json!({"ok":true,"sessionId":"ses_root"}),
    ] {
        assert!(fork.finish(Ok(bad)).is_err());
    }
    let recover = p.call("recover", json!({"id":"ses_root"})).unwrap();
    assert!(recover.finish(Ok(child)).is_err());
}

#[test]
fn partial_profile() {
    assert!(Profile::new("x", &["unknown"]).is_err());
    assert!(Profile::new("x", &["init", "init"]).is_err());
    let profile = Profile::new("chatgpt", &["getSession"]).unwrap();
    for method in ["unknown", "listSessions"] {
        assert_eq!(profile.call(method, json!({})).unwrap_err().code, -32601);
    }
}

#[test]
fn envelopes_and_handshake() {
    let p = Profile::new("zai", &["init"]).unwrap();
    use Phase::*;
    assert_eq!(p.dispatch(New, b"{").1.unwrap_err().code, -32700);
    for id in [json!(null), json!(1.2), json!([]), json!(true)] {
        let frame = json!({"jsonrpc":"2.0","id":id,"method":"init"});
        assert_eq!(
            p.dispatch(Ready, frame.to_string().as_bytes())
                .1
                .unwrap_err(),
            INVALID
        );
    }
    let hello = json!({"ahapVersion":"0.1","harness":"zai"});
    for phase in [New, Ready, Failed] {
        assert_eq!(p.route(phase, "init", json!({})).unwrap_err(), INVALID);
    }
    let init = p.route(PendingInit, "init", json!({})).unwrap();
    assert_eq!(p.advance(PendingInit, &init, false), Failed);
    assert_eq!(
        p.route(
            New,
            "initialize",
            json!({"ahapVersion":"0.1","harness":"chatgpt"})
        )
        .unwrap_err(),
        PARAMS
    );
    assert!(p
        .route(
            New,
            "initialize",
            json!({"ahapVersion":"0.2","harness":"zai"})
        )
        .is_ok());
    let major = p
        .route(
            New,
            "initialize",
            json!({"ahapVersion":"0.1","supportedAhapVersion":"1.0","harness":"zai"}),
        )
        .unwrap_err();
    assert_eq!(major.code, -32012);
    assert_eq!(major.message, "AHAP major differs: update this adapter");
    assert_eq!(p.route(Ready, "initialize", hello).unwrap_err(), PARAMS);
}

#[test]
fn browser_rejects_bad_params_before_invocation() {
    for (method, params) in [
        ("listSessions", json!({"options":{"limit":0}})),
        ("listSessions", json!({"options":{"cwd":"relative"}})),
        ("getRawTranscript", json!({"id":"\n"})),
        ("getSession", json!({"id":"a\u{7f}"})),
        ("getSessionMessages", json!({"id":"x","limit":201})),
        ("getSessionMessages", json!({"id":"x","limit":null})),
        ("createSession", json!({"options":{"name":"a","cwd":"."}})),
        (
            "sendMessage",
            json!({"id":"x","options":{"message":"x","queue":1}}),
        ),
        (
            "respondPermission",
            json!({"id":"x","sessionId":"y","permissionId":"p","response":"allow"}),
        ),
        ("pollEvents", json!([])),
    ] {
        assert_eq!(
            decode::params(method, params, true).unwrap_err(),
            PARAMS,
            "{method}"
        );
    }
}

#[test]
fn validate_results_and_retry_fences() {
    for (method, params, good, bad) in [
        ("init", json!({}), json!(null), json!(true)),
        (
            "pollEvents",
            json!({}),
            json!({"events":[],"dropped":1}),
            json!({"events":[]}),
        ),
        (
            "getSession",
            json!({"id":"x"}),
            json!({"id":"x"}),
            json!({"id":"y"}),
        ),
        (
            "respondPermission",
            json!({"sessionId":"x","permissionId":"p","response":"allow"}),
            json!({"ok":true}),
            json!({"ok":1}),
        ),
        ("listModels", json!({}), json!(["m"]), json!([1])),
        (
            "listExtensions",
            json!({"options":{"kind":"mcp","cwd":"/tmp/project"}}),
            json!([{"kind":"mcp","name":"m","scope":"project","status":"connected"}]),
            json!([{"kind":"mcp","name":"m"}]),
        ),
        (
            "applyExtension",
            json!({"options":{"change":"remove","kind":"mcp","name":"m"}}),
            json!({"outcome":"removed","changed":true,"scope":"global"}),
            json!({"outcome":"gone","changed":true,"scope":"global"}),
        ),
    ] {
        let call = Profile::new("x", &[method])
            .unwrap()
            .call(method, params)
            .unwrap();
        assert_eq!(call.finish(Ok(good.clone())), Ok(good));
        assert_eq!(call.finish(Ok(bad)), Err(BAD_RESULT));
        assert_eq!(call.finish(Err(UNKNOWN)).unwrap_err().code, -32603);
        assert_eq!(
            call.retry_allowed(1, true, true),
            matches!(method, "getSession" | "listModels" | "listExtensions")
        );
        assert!(!call.retry_allowed(0, true, true));
        assert!(!call.retry_allowed(1, false, true));
        assert!(!call.retry_allowed(1, true, false));
    }
}

#[test]
fn legacy_read_stream_preserves_native_ids_filters_and_bytes() {
    let methods = [
        "init",
        "listSessions",
        "getRawTranscript",
        "getSessionMessages",
    ];
    let profile = Profile::new("chatgpt", &methods).unwrap();
    let input = br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"harness":"chatgpt","ahapVersion":"0.1"}}
{"jsonrpc":"2.0","id":2,"method":"init"}
{"jsonrpc":"2.0","id":3,"method":"listSessions","params":{"options":{"limit":1,"cwd":"/tmp/project"}}}
{"jsonrpc":"2.0","id":"raw","method":"getRawTranscript","params":{"id":"existing"}}
{"jsonrpc":"2.0","id":5,"method":"getRawTranscript","params":{"id":"missing"}}
{"jsonrpc":"2.0","id":6,"method":"getRawTranscript","params":{"id":""}}
{"jsonrpc":"2.0","id":7,"method":"listProjects"}
{"jsonrpc":"2.0","id":8,"method":"getSessionMessages","params":{"id":"chatgpt::native%2Fid","limit":25}}
{"jsonrpc":"2.0","id":9,"method":"shutdown"}
{"jsonrpc":"2.0","id":10,"method":"init"}
"#;
    let raw = json!({"bytes_base64":"AP/DKAo=","complete":false,"source":{"kind":"native-api","location":"fixture:exact","format":"jsonl"},"timestampCoverage":"partial","limitations":["native page incomplete"]});
    let mut output = Vec::new();
    stdio::serve(&profile, &input[..], &mut output, |call| {
        let id = call.params.id.as_deref();
        Ok(match call.method() {
            "init" => Value::Null,
            "listSessions" => {
                assert_eq!(
                    call.params.options,
                    Some(json!({"limit":1,"cwd":"/tmp/project"}))
                );
                json!([{"id":"existing"},{"id":"extra"}])
            }
            "getRawTranscript" if id == Some("missing") => Value::Null,
            "getRawTranscript" if id == Some("existing") => raw.clone(),
            "getSessionMessages"
                if id == Some("chatgpt::native%2Fid") && call.params.limit == Some(25) =>
            {
                json!([])
            }
            _ => panic!("unexpected call {call:?}"),
        })
    })
    .unwrap();
    let frames: Vec<Value> = serde_json::Deserializer::from_slice(&output)
        .into_iter()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(frames.len(), 9);
    assert_eq!(
        frames[0]["result"]["capabilities"]["methods"],
        json!(methods)
    );
    assert_eq!(frames[2]["result"], json!([{"id":"existing"}]));
    assert_eq!(frames[3], json!({"jsonrpc":"2.0","id":"raw","result":raw}));
    assert_eq!(frames[4].get("result"), Some(&Value::Null));
    assert_eq!(frames[5]["error"]["code"], -32602);
    assert_eq!(frames[6]["error"]["code"], -32601);
    assert_eq!(frames[7]["result"], json!([]));
}
#[test]
fn watchdog_queue_needs_runtime_support() {
    for enabled in [false, true] {
        let p = Profile::new("port", &["getSession"])
            .unwrap()
            .with_synthetic_queue(enabled);
        let init = p.initialize_result();
        assert_eq!(
            init["capabilities"]["nativeAutomaticContinuation"].as_str(),
            enabled.then_some("synthetic-queue-v1")
        );
    }
}

#[test]
fn turn_observation_must_echo_the_exact_scope() {
    let profile = Profile::new("example", &["observeTurn"]).unwrap();
    let schema = by_name("observeTurn").unwrap().result_schema();
    let observation = serde_json::to_value(crate::workflows::AskObservation::default()).unwrap();
    for (selector, reply_turn, session, ok) in [
        (Some("turn"), Some("turn"), "session", true),
        (Some("turn"), Some("other"), "session", false),
        (Some("turn"), None, "session", false),
        (Some("turn"), Some("turn"), "other", false),
        (None, None, "session", true),
        (None, Some("turn"), "session", false),
    ] {
        let mut params = json!({"id":"session"});
        if let Some(turn) = selector {
            params["turnId"] = json!(turn);
        }
        let call = profile.call("observeTurn", params).unwrap();
        let mut reply = json!({"sessionId":session,"observation":observation});
        if let Some(turn) = reply_turn {
            reply["turnId"] = json!(turn);
        }
        assert!(jsonschema::is_valid(&schema, &reply), "{reply}");
        assert_eq!(call.finish(Ok(reply)).is_ok(), ok);
    }
    for args in [
        json!({"id":"session","turnId":""}),
        json!({"id":"session","turnId":null}),
        json!({"id":"session","lastMessageId":42}),
        json!({"id":"session","intent":"send"}),
    ] {
        assert!(profile.call("observeTurn", args).is_err());
    }
}
