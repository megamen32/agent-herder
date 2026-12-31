use super::*;
use axum::{middleware, Router};
use herder::application::coordination::mailbox::{self, Context};
use rmcp::{
    transport::streamable_http_server::{
        session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
    },
    ServerHandler,
};

#[test]
fn the_projection_orders_letters_and_rejects_another_audiences_cursor() {
    let channel = herder::application::coordination::channel::fold(concat!(
        "{\"from\":\"writer\",\"text\":\"broadcast\"}\n",
        "{\"from\":\"reader\",\"text\":\"own\"}\n",
        "{\"from\":\"writer\",\"text\":\"private\",\"to\":[\"other\"]}\n",
        "{\"from\":\"writer\",\"text\":\"direct\",\"to\":[\"reader\"]}\n"
    ));
    let audience = Audience {
        topic: "fixture".into(),
        recipient: "reader".into(),
    };
    assert_eq!(audience.position(&audience.cursor(3)), Some(3));
    assert_eq!(audience.position("v1:fixture:other:3"), None);
    assert_eq!(replay_start(&channel, None, None), (4, false));
    assert_eq!(replay_start(&channel, Some(99), None), (4, true));
    let now = chrono::DateTime::from_timestamp(1, 0).unwrap();
    let frames = occurrences(&json!(7), &audience, &channel, 0, now);
    let letters: Vec<_> = frames
        .iter()
        .map(|frame| frame["params"]["data"]["letter"].clone())
        .collect();
    assert_eq!(letters, [json!(1), json!(4)]);
}

#[derive(Clone)]
struct TestHandler;
impl ServerHandler for TestHandler {}

async fn frame(stream: &mut reqwest::Response, buffered: &mut String) -> Value {
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            if let Some((head, rest)) = buffered.split_once("\n\n") {
                let value = head
                    .lines()
                    .find_map(|line| line.strip_prefix("data: "))
                    .map(|line| serde_json::from_str(line).unwrap());
                *buffered = rest.to_owned();
                if let Some(value) = value {
                    return value;
                }
            } else {
                let chunk = stream
                    .chunk()
                    .await
                    .unwrap()
                    .expect("event stream still open");
                // All emitted values in this fixture are ASCII.
                buffered.push_str(std::str::from_utf8(&chunk).unwrap());
            }
        }
    })
    .await
    .expect("event or heartbeat")
}

#[tokio::test]
async fn one_letter_wakes_the_subscribed_test_agent_with_a_resumable_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path().join("channels"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let origin = format!("http://{addr}");
    let url = format!("{origin}/mcp");
    let oauth = Arc::new(OAuthService::new(
        dir.path().join("oauth.json"),
        origin.clone(),
        url.clone(),
    ));
    let token = oauth.issue_local_token("agent-herder-owner").await.unwrap();
    let fleet = Arc::new(crate::fleet_api::Fleet {
        local_host: "host".into(),
        profile: "instance".into(),
        principal: "fixture".into(),
        sender: None,
        peers: vec![],
        local_peers: None,
    });
    let service = StreamableHttpService::new(
        move || {
            Ok(crate::neighbour_tools::Fleet::new(
                Arc::new(TestHandler),
                ("host", "instance"),
                false,
                &[],
                None,
                fleet.clone(),
            )
            .with_mail_events(true))
        },
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true)
            .with_allowed_hosts([addr.to_string()]),
    );
    let protect = crate::access::prepare(
        crate::access::Config::OAuth {
            issuer: origin,
            resource: url.clone(),
        },
        addr,
        false,
        oauth.clone(),
    )
    .unwrap();
    let app = protect(Router::new().nest_service("/mcp", service).layer(
        middleware::from_fn_with_state(MailEvents::new(store.clone(), oauth), route),
    ));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::new();
    let request = |method: &str, mut params: Value| {
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion":VERSION,
            "io.modelcontextprotocol/clientCapabilities":{"extensions":{(EXTENSION):{}}}
        });
        let mut call = client
            .post(&url)
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", VERSION)
            .header("mcp-method", method);
        if let Some(name) = params["name"].as_str() {
            call = call.header("mcp-name", name);
        }
        call.json(&json!({"jsonrpc":"2.0","id":7,"method":method,"params":params}))
    };
    let discovered: Value = request("server/discover", json!({}))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        discovered["result"]["capabilities"]["extensions"][EXTENSION],
        json!({}),
        "{discovered}"
    );
    let listed: Value = request("events/list", json!({}))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed["result"]["events"][0]["delivery"], json!(["push"]));
    let subscribe = |cursor: Value| {
        request(
            "events/stream",
            json!({
                "name":NAME,"arguments":{"topic":"fixture","recipient":"reader"},
                "cursor":cursor,"heartbeatMs":5000
            }),
        )
    };
    assert_eq!(
        subscribe(Value::Null).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );

    let mut subscribed = subscribe(Value::Null)
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(subscribed.status(), StatusCode::OK);
    let mut buffer = String::new();
    let active = frame(&mut subscribed, &mut buffer).await;
    assert_eq!(active["method"], "notifications/events/active");
    assert_eq!(active["params"]["_meta"][SUBSCRIPTION], 7);

    let ctx = Context::now("mcp:test".into()).unwrap();
    let letter = json!({"topic":"fixture","me":"writer","text":"mail for the test agent",
        "to":["reader"],"tag":"important","nonce":"one-letter"});
    for _ in 0..2 {
        mailbox::call(&store, "mailbox_post", letter.clone(), &ctx).unwrap();
    }
    let event = frame(&mut subscribed, &mut buffer).await;
    assert_eq!(event["method"], "notifications/events/event");
    assert_eq!(event["params"]["_meta"][SUBSCRIPTION], 7);
    assert_eq!(
        event["params"]["data"],
        json!({"topic":"fixture","letter":1})
    );
    assert!(!event.to_string().contains("mail for the test agent"));
    // The test agent accepts one wake and keeps its receipt. The transport's
    // acknowledgement is only subscription setup, not an accepted agent turn.
    let inbox = mailbox::call(
        &store,
        "mailbox_read",
        json!({"topic":event["params"]["data"]["topic"],"me":"reader","cursor":0}),
        &ctx,
    )
    .unwrap();
    assert_eq!(inbox["posts"][0]["text"], "mail for the test agent");
    let receipt_path = dir.path().join("test-agent-receipt.json");
    let receipt =
        json!({"turns":1,"eventId":event["params"]["eventId"],"cursor":event["params"]["cursor"]});
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&receipt_path)
        .unwrap();
    serde_json::to_writer(file, &receipt).unwrap();
    drop(subscribed);
    let receipt: Value = serde_json::from_slice(&std::fs::read(receipt_path).unwrap()).unwrap();
    assert_eq!(receipt["eventId"], "fixture:1");
    assert_eq!(receipt["turns"], 1);

    let mut resumed = subscribe(receipt["cursor"].clone())
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    let mut buffer = String::new();
    let active = frame(&mut resumed, &mut buffer).await;
    assert_eq!(active["params"]["truncated"], false);
    assert_eq!(active["params"]["cursor"], receipt["cursor"]);
    let next = frame(&mut resumed, &mut buffer).await;
    assert_eq!(next["method"], "notifications/events/heartbeat", "{next}");
    assert_eq!(next["params"]["cursor"], receipt["cursor"]);
    server.abort();
}
