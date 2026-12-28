use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use herder::adapters::ahap_contract::{
    Capabilities, ClaudeCancellation, DeliveryMode, Role, SessionMessageView,
};
use herder::adapters::ahap_dispatch::Profile;
use herder::adapters::{
    ahap::{AhapClient, AhapConfig},
    cdp::CdpConnection,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio_tungstenite::{connect_async, tungstenite::Message};

const SESSION: &str = "fixture-chat";
const INPUT: &str = "fixture-user";

fn check_profile(raw: Value) -> Result<(), &'static str> {
    let caps: Capabilities = serde_json::from_value(raw).map_err(|_| "invalid declarations")?;
    // These two existing private browser extensions cannot go through the shared registry.
    let methods: Vec<_> = caps
        .methods
        .iter()
        .map(String::as_str)
        .filter(|m| !matches!(*m, "getRecoveryBoundary" | "getMessageAttachment"))
        .collect();
    Profile::new("chatgpt", &methods).map_err(|_| "unknown method")?;
    if caps.delivery_modes.as_deref() != Some(&[DeliveryMode::Queue])
        || methods.contains(&"stopTurn")
    {
        return Err("unexpected delivery or stop semantics");
    }
    if caps.native_protocol.as_deref() != Some("direct-cdp") || caps.methods.len() != 9 {
        return Err("unexpected browser profile");
    }
    for required in [
        "init",
        "getSessionMessages",
        "cancelTurn",
        "listSessions",
        "getSession",
        "createSession",
        "sendMessage",
        "getRecoveryBoundary",
        "getMessageAttachment",
    ] {
        if !caps.methods.iter().any(|m| m == required) {
            return Err(required);
        }
    }
    if caps.control_capabilities.and_then(|c| c.cancel_turn) != Some(true) {
        return Err("cancel flag");
    }
    Ok(())
}

fn check_read(raw: Value, current: &str) -> Result<(), &'static str> {
    let rows: Vec<SessionMessageView> =
        serde_json::from_value(raw).map_err(|_| "invalid history")?;
    let [user, answer] = rows.as_slice() else {
        return Err("missing turn");
    };
    if rows.iter().any(|m| {
        m.session_id.as_deref() != Some(SESSION) || m.native_message_id.as_deref() != Some(&m.id)
    }) || user.id != INPUT
        || user.role != Role::User
        || answer.role != Role::Assistant
        || answer.id != "answer"
        || answer.text.as_deref() != Some(current)
    {
        return Err("wrong turn or stale history");
    }
    Ok(())
}

fn check_cancel(raw: Value, input: &str, expected: bool) -> Result<(), &'static str> {
    let receipt: ClaudeCancellation = serde_json::from_value(raw).map_err(|_| "invalid receipt")?;
    if receipt.session_id != SESSION
        || receipt.input_message_id != input
        || receipt.cancelled != expected
    {
        return Err("wrong cancellation receipt");
    }
    Ok(())
}

#[test]
fn observations_bind_history_and_stop_to_the_current_turn() {
    let rows = json!([
        {"id":INPUT,"nativeMessageId":INPUT,"sessionId":SESSION,"role":"user","parts":[]},
        {"id":"answer","nativeMessageId":"answer","sessionId":SESSION,"role":"assistant","text":"fresh","parts":[]}
    ]);
    assert_eq!(check_read(rows.clone(), "fresh"), Ok(()));
    assert!(check_read(rows.clone(), "newer").is_err());
    for key in ["sessionId", "nativeMessageId", "id", "role"] {
        let mut bad = rows.clone();
        bad[0][key] = json!("assistant");
        assert!(check_read(bad, "fresh").is_err());
    }
    for bad in [Value::Null, json!([]), json!({})] {
        assert!(check_read(bad.clone(), "fresh").is_err());
        assert!(check_cancel(bad, INPUT, true).is_err());
    }
    let receipt = json!({"sessionId":SESSION,"inputMessageId":INPUT,"cancelled":true});
    assert_eq!(check_cancel(receipt.clone(), INPUT, true), Ok(()));
    assert!(check_cancel(receipt.clone(), "other", true).is_err());
    assert!(check_cancel(receipt.clone(), INPUT, false).is_err());
    assert!(
        check_cancel(
            json!({"sessionId":"other","inputMessageId":INPUT,"cancelled":true}),
            INPUT,
            true
        )
        .is_err()
    );
}

#[test]
fn declarations_require_exact_browser_controls() {
    let caps = json!({"nativeProtocol":"direct-cdp","methods":["init","getSessionMessages","cancelTurn","listSessions","getSession","createSession","sendMessage","getRecoveryBoundary","getMessageAttachment"],
        "controlCapabilities":{"cancelTurn":true},"deliveryModes":["queue"]});
    assert!(check_profile(caps.clone()).is_ok());
    for (index, replacement) in [
        (0, "initAgain"),
        (1, "getSession"),
        (2, "stopTurn"),
        (2, "unknown"),
        (7, "pollEvents"),
    ] {
        let mut bad = caps.clone();
        bad["methods"][index] = json!(replacement);
        assert!(check_profile(bad).is_err());
    }
    let mut bad = caps.clone();
    bad["deliveryModes"] = json!(["sync"]);
    assert!(check_profile(bad).is_err());
    let mut bad = caps;
    bad["controlCapabilities"]["cancelTurn"] = json!(false);
    assert!(check_profile(bad).is_err());
}

// HTML's dialog submission hides the stop control only when the real page driver clicks it.
const PAGE: &str = r#"<!doctype html><div data-message-author-role="user" data-message-id="fixture-user">question</div>
<dialog open><form method="dialog"><textarea id="prompt-textarea"></textarea>
<button data-testid="stop-button" value="stopped">Stop</button></form></dialog>"#;

#[tokio::test]
#[ignore = "requires Chrome; uses a new private profile with intercepted provider responses"]
async fn isolated_chatgpt_tab() {
    tokio::time::timeout(Duration::from_secs(45), exercise())
        .await
        .expect("browser deadline");
}

async fn exercise() {
    let home = tempfile::tempdir().unwrap();
    let mut chrome = tokio::process::Command::new(
        std::env::var_os("CHROME").unwrap_or_else(|| "google-chrome".into()),
    )
    .args([
        "--headless",
        "--remote-debugging-port=0",
        "--remote-allow-origins=http://127.0.0.1:19805",
        "--disable-background-networking",
        "--host-resolver-rules=MAP * ~NOTFOUND",
        "--no-first-run",
        "--disable-extensions",
    ])
    .arg(format!("--user-data-dir={}", home.path().display()))
    .arg("about:blank")
    .kill_on_drop(true)
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
    let mut lines = BufReader::new(chrome.stderr.take().unwrap()).lines();
    let endpoint = loop {
        let line = lines
            .next_line()
            .await
            .unwrap()
            .expect("Chrome exited before CDP");
        if let Some(url) = line.strip_prefix("DevTools listening on ") {
            break url.to_owned();
        }
    };
    let mut browser =
        CdpConnection::connect_browser_with_origin_port(&endpoint, "local", "reference", 19805)
            .await
            .unwrap();
    let ctx = browser
        .command(
            "Target.createBrowserContext",
            json!({"disposeOnDetach":true}),
        )
        .await
        .unwrap();
    let context = ctx["browserContextId"].as_str().unwrap();
    let tab = browser
        .command(
            "Target.createTarget",
            json!({"url":"about:blank","browserContextId":context}),
        )
        .await
        .unwrap();
    let target = tab["targetId"].as_str().unwrap();
    browser.attach_target(target, context).await.unwrap();
    let root = endpoint.split_once("/devtools/").unwrap().0;
    let (mut socket, _) = connect_async(format!("{root}/devtools/page/{target}"))
        .await
        .unwrap();
    // Wait for interception before navigation, including on slow Chrome startup.
    for (id, method) in [(1, "Fetch.enable"), (2, "Page.enable")] {
        socket
            .send(Message::text(
                json!({"id":id,"method":method,"params":{}}).to_string(),
            ))
            .await
            .unwrap();
        loop {
            let frame = socket.next().await.unwrap().unwrap();
            let event: Value = serde_json::from_slice(&frame.into_data()).unwrap();
            if event["id"] == id {
                assert!(event["result"].is_object(), "{event}");
                break;
            }
        }
    }
    socket
        .send(Message::text(
            json!({"id":3,"method":"Page.navigate","params":{
        "url":format!("https://chatgpt.com/c/{SESSION}")}})
            .to_string(),
        ))
        .await
        .unwrap();
    let fresh = Arc::new(AtomicBool::new(false));
    let revision = fresh.clone();
    let (ready, loaded) = tokio::sync::oneshot::channel();
    let provider = tokio::spawn(async move {
        let mut ready = Some(ready);
        let mut id = 4;
        while let Some(frame) = socket.next().await {
            let frame = frame.unwrap();
            if !frame.is_text() {
                continue;
            }
            let event: Value = serde_json::from_slice(&frame.into_data()).unwrap();
            assert!(event.get("error").is_none(), "{event}");
            if event["id"] == 3 {
                assert!(event["result"]["errorText"].is_null(), "{event}");
            }
            if event["method"] == "Page.loadEventFired"
                && id > 4
                && let Some(tx) = ready.take()
            {
                tx.send(()).unwrap();
            }
            if event["method"] != "Fetch.requestPaused" {
                continue;
            }
            let request = &event["params"];
            let url = request["request"]["url"].as_str().unwrap();
            let path = url
                .strip_prefix("https://chatgpt.com")
                .unwrap()
                .split('?')
                .next()
                .unwrap();
            let (status, mime, body) = match path {
                "/c/fixture-chat" => (200, "text/html", PAGE.to_owned()),
                "/api/auth/session" => (
                    200,
                    "application/json",
                    json!({"account":{"id":"fixture"},"accessToken":"fixture"}).to_string(),
                ),
                "/backend-api/conversations" => (
                    200,
                    "application/json",
                    json!({"items":[{"id":SESSION,"is_generating":false}]}).to_string(),
                ),
                "/backend-api/conversations/fixture-chat" => {
                    let text = if revision.load(Ordering::SeqCst) {
                        "updated"
                    } else {
                        "first"
                    };
                    (
                        200,
                        "application/json",
                        json!({"conversation_id":SESSION,"is_generating":false,"messages":[
                            {"id":INPUT,"author":{"role":"user"},"content":{"parts":["question"]}},
                            {"id":"answer","author":{"role":"assistant"},"content":{"parts":[text]}}
                        ]})
                        .to_string(),
                    )
                }
                _ => (404, "text/plain", String::new()),
            };
            let reply = json!({"id":id,"method":"Fetch.fulfillRequest","params":{
                "requestId":request["requestId"],"responseCode":status,"body":STANDARD.encode(body),
                "responseHeaders":[{"name":"Content-Type","value":mime}]}});
            socket.send(Message::text(reply.to_string())).await.unwrap();
            id += 1;
        }
    });
    loaded.await.unwrap();
    let cfg = AhapConfig {
        instance_id: "reference".into(),
        harness: "chatgpt".into(),
        executable: env!("CARGO_BIN_EXE_herder-browser").into(),
        args: "--harness chatgpt --node local --instance reference"
            .split_whitespace()
            .map(String::from)
            .collect(),
        cwd: home.path().into(),
        timeout: Duration::from_secs(10),
        env: vec![
            ("HOME".into(), home.path().to_str().unwrap().into()),
            ("AHAP_BROWSER_TRANSPORT".into(), "direct-cdp".into()),
            (
                "AHAP_BROWSER_ACCOUNT_SCOPE".into(),
                Sha256::digest(b"fixture")
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect(),
            ),
            ("AHAP_BROWSER_CDP_WS_URL".into(), endpoint),
            ("AHAP_BROWSER_CDP_ORIGIN_PORT".into(), "19805".into()),
            ("AHAP_BROWSER_CDP_CONTEXT_ID".into(), context.into()),
            ("AHAP_BROWSER_CDP_TARGET_ID".into(), target.into()),
        ],
    };
    tokio::task::spawn_blocking(move || {
        let client = AhapClient::open_lazy_init(cfg).unwrap();
        check_profile((*client.capabilities()).clone()).unwrap();
        for current in ["first", "updated"] {
            fresh.store(current == "updated", Ordering::SeqCst);
            let rows = client
                .call("getSessionMessages", json!({"id":SESSION}))
                .unwrap();
            check_read(rows, current).unwrap();
        }
        for (input, expected) in [("wrong", false), (INPUT, true)] {
            let receipt = client
                .call("cancelTurn", json!({"id":SESSION,"inputMessageId":input}))
                .unwrap();
            check_cancel(receipt, input, expected).unwrap();
        }
    })
    .await
    .unwrap();
    let dialog = browser.command("DOM.getDocument", json!({})).await.unwrap();
    let open = browser
        .command(
            "DOM.querySelector",
            json!({"nodeId":dialog["root"]["nodeId"],"selector":"dialog[open]"}),
        )
        .await
        .unwrap();
    assert_eq!(open["nodeId"], 0);
    let closed = browser
        .command(
            "DOM.querySelector",
            json!({"nodeId":dialog["root"]["nodeId"],"selector":"dialog:not([open])"}),
        )
        .await
        .unwrap();
    assert_ne!(closed["nodeId"], 0);
    provider.abort();
    let _ = browser.command("Browser.close", json!({})).await;
    chrome.wait().await.unwrap();
}
