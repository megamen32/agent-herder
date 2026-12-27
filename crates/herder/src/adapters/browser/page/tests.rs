use super::*;
use crate::application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use tokio_tungstenite::{
    accept_async, connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};

#[derive(Default)]
struct FakeMcp {
    calls: Mutex<Vec<(String, Value)>>,
    drop_cdp: AtomicBool,
    fail_claim: bool,
    false_click: bool,
    drop_upload: bool,
    guard_unknown: bool,
    no_literal: bool,
    lease_lost_once: AtomicBool,
    release_errors: Mutex<std::collections::VecDeque<&'static str>>,
    /// The scope of the saved page script; without one the script cannot be read.
    script_scope: Mutex<Option<Value>>,
}

impl BrowserMcp for FakeMcp {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        crate::adapters::browser::schema_check::assert_valid(tool, &args);
        self.calls.lock().unwrap().push((tool.into(), args.clone()));
        if tool == "browser_tab_release" {
            if let Some(message) = self.release_errors.lock().unwrap().pop_front() {
                return Err(ParentSinkError { code: "browser_chat_tool_error", retry_at: None, retry_after_ms: None, message: message.into() });
            }
        }
        if tool == "browser_tab_claim" && self.fail_claim {
            return Err(ParentSinkError::unknown("browser_chat_tool_error"));
        }
        if tool == "browser_cdp" && self.lease_lost_once.swap(false, Ordering::Relaxed) {
            return Err(ParentSinkError { code: "browser_chat_tool_error", retry_at: None, retry_after_ms: None, message: "LEASE_REQUIRED".into() });
        }
        if tool == "browser_cdp" && self.drop_cdp.load(Ordering::Relaxed) {
            return Err(ParentSinkError::unknown("browser_chat_transport_unknown"));
        }
        if tool == "browser_files_upload" && self.drop_upload {
            return Err(ParentSinkError::unknown("browser_chat_transport_unknown"));
        }
        match tool {
            "browser_tabs" if args["action"] == "create" => Ok(json!({
                "tab": {"tabId": 41}, "lease": {"leaseId": "lease-1"}, "sessionId": "session-1"
            })),
            "browser_tabs" if args["action"] == "list" => Ok(json!({
                "browserId": "browser",
                "tabs": [{"tabId": 41, "url": "https://chatgpt.com/"}],
                "leases": []
            })),
            "browser_tab_claim" => Ok(json!({
                "lease": {"leaseId": "lease-renewed"}, "sessionId": "session-1"
            })),
            "browser_cdp" if args.get("sessionId").is_some() => {
                Err(ParentSinkError::unknown("browser_chat_tool_error"))
            }
            "browser_cdp"
                if args["method"] == "Runtime.evaluate"
                    && args["params"]["expression"]
                        .as_str()
                        .is_some_and(|expression| {
                            expression.contains("__herderCdpInsertTextTicket")
                        }) =>
            {
                if self.no_literal && args["params"]["expression"].as_str().is_some_and(|e| e.contains("ClipboardEvent")) {
                    return Ok(json!({"result": {"value": false}}));
                }
                Ok(
                    json!({"result": {"value": if self.guard_unknown { json!("unknown") } else { json!(true) }}}),
                )
            }
            "browser_cdp"
                if args["method"] == "Runtime.evaluate"
                    && args["params"]["expression"] == "click" =>
            {
                Ok(json!({"result": {"value": !self.false_click}}))
            }
            "browser_cdp" => Ok(json!({"result": {"value": {
                "origin": "https://chatgpt.com", "path": "/", "href": "https://chatgpt.com/"
            }}})),
            "browser_files_upload" => Ok(json!({"uploaded": 1})),
            "browser_script_get" if self.script_scope.lock().unwrap().is_some() => Ok(json!({"scope": *self.script_scope.lock().unwrap()})),
            "browser_script_save" => Ok(json!({"armed": true, "script": {"name": args["name"]}})),
            "browser_script_events" => Ok(json!({"events": [{"name": "conversation", "data": {}}], "next": 7})),
            "browser_script_delete" => Ok(json!({"deleted": true})),
            // The bridge's list answer as the runner receives it: the structured content wraps the array.
            "browser_script_list" => {
                let row = |tab: u64| json!({"name": format!("herder-chatgpt-network-{tab}"), "updatedAt": 1, "scope": {"browserId": "sweep-browser", "tabId": tab}});
                Ok(json!({"value": [row(41), row(99)]}))
            }
            "browser_tab_release" | "browser_tabs" => Ok(Value::Null),
            _ => Err(ParentSinkError::unknown("browser_chat_tool_error")),
        }
    }
}

fn identity() -> CdpTargetIdentity {
    CdpTargetIdentity {
        node_id: "node".into(),
        instance_id: "instance".into(),
        browser_context_id: String::new(),
        target_id: String::new(),
    }
}

#[tokio::test]
async fn bezbrowser_claim_evaluate_and_list_are_identity_bound() {
    let fake = Arc::new(FakeMcp::default());
    let mut page = PageConnection::claim_bezbrowser(
        fake.clone(),
        "browser".into(),
        identity(),
        None,
        "https://chatgpt.com", None, None,
    )
    .await
    .unwrap();
    assert!(page.owns_target());
    assert_eq!(page.identity().target_id, "bezbrowser-tab-41");
    assert_eq!(
        page.location().await.unwrap()["origin"],
        "https://chatgpt.com"
    );
    assert_eq!(
        page.evaluate("location.origin").await.unwrap()["origin"],
        "https://chatgpt.com"
    );
    assert_eq!(page.list_targets().await.unwrap().len(), 1);
    let calls = fake.calls.lock().unwrap();
    assert_eq!(calls[0].0, "browser_tabs");
    assert_eq!(calls[0].1["active"], false);
    // A blank tab first: the network script is saved BEFORE the chat loads (one load, the script runs in it). The chat
    // is then entered through /chat (a plain `/` lands on /dots/home on some accounts).
    assert_eq!(calls[0].1["url"], "about:blank");
    let position = |wanted: &dyn Fn(&(String, Value)) -> bool| calls.iter().position(|call| wanted(call));
    let saved = position(&|(tool, _)| tool == "browser_script_save").expect("the script is saved");
    let entered = position(&|(tool, args)| tool == "browser_cdp" && args["params"]["expression"].as_str().is_some_and(|expression| expression.contains("location.assign") && expression.contains("https://chatgpt.com/chat"))).expect("the chat is entered");
    assert!(saved < entered, "the script is saved before the chat is entered: {saved} < {entered}");
    assert!(!calls.iter().any(|(_, args)| args["params"]["expression"].as_str().is_some_and(|expression| expression.contains("location.reload"))), "one load is enough: no reload");
    assert!(
        calls
            .iter()
            .filter(|(tool, _)| tool == "browser_cdp")
            .all(|(_, args)| args.get("sessionId").is_none())
    );
}

#[tokio::test]
async fn bezbrowser_uploads_inline_files_to_the_selected_remote_input() {
    let fake = Arc::new(FakeMcp::default());
    let bytes: Vec<u8> = (0..10 * 1024).map(|i| (i % 256) as u8).collect();
    let mut page = PageConnection::claim_bezbrowser(
        fake.clone(),
        "browser".into(),
        identity(),
        None,
        "https://chatgpt.com", None, None,
    )
    .await
    .unwrap();
    page.upload_files(
        "[data-herder-upload=\"ticket\"]",
        &[crate::domain::attachment::InlineAttachment {
            name: "proof-10k.txt".into(),
            mime_type: "text/plain".into(),
            data_base64: STANDARD.encode(&bytes),
        }],
    )
    .await
    .unwrap();
    let calls = fake.calls.lock().unwrap();
    let (_, args) = calls
        .iter()
        .find(|(tool, _)| tool == "browser_files_upload")
        .unwrap();
    assert_eq!(args["selector"], "[data-herder-upload=\"ticket\"]");
    assert_eq!(args["browserId"], "browser");
    assert_eq!(args["tabId"], 41);
    assert_eq!(args["leaseId"], "lease-1");
    assert_eq!(args["files"][0]["name"], "proof-10k.txt");
    assert_eq!(args["files"][0]["mimeType"], "text/plain");
    assert_eq!(
        STANDARD
            .decode(args["files"][0]["data"].as_str().unwrap())
            .unwrap(),
        bytes
    );
    assert_eq!(
        calls
            .iter()
            .filter(|(tool, _)| tool == "browser_files_upload")
            .count(),
        1
    );
}

#[tokio::test]
async fn bezbrowser_upload_outcome_unknown_is_not_repeated() {
    let fake = Arc::new(FakeMcp {
        drop_upload: true,
        ..Default::default()
    });
    let mut page = PageConnection::claim_bezbrowser(
        fake.clone(),
        "browser".into(),
        identity(),
        None,
        "https://chatgpt.com", None, None,
    )
    .await
    .unwrap();
    let result = page
        .upload_files(
            "[data-herder-upload=\"ticket\"]",
            &[crate::domain::attachment::InlineAttachment {
                name: "proof.txt".into(),
                mime_type: "text/plain".into(),
                data_base64: STANDARD.encode(b"proof"),
            }],
        )
        .await;
    assert!(matches!(result, Err(CdpError::OutcomeUnknown { .. })));
    assert_eq!(
        fake.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(tool, _)| tool == "browser_files_upload")
            .count(),
        1
    );
}

#[tokio::test]
async fn bezbrowser_upload_guard_blocks_text_when_submit_is_unknown() {
    let fake = Arc::new(FakeMcp {
        guard_unknown: true,
        ..Default::default()
    });
    let mut page = PageConnection::claim_bezbrowser(
        fake.clone(),
        "browser".into(),
        identity(),
        None,
        "https://chatgpt.com", None, None,
    )
    .await
    .unwrap();
    let result = page
        .site(
            "fill",
            json!({"cdpInput":true,"cdpUploadGuard":true,
        "id":null,"scope":"scope","ticket":"ticket","text":"must not be inserted"}),
            || "fill".into(),
        )
        .await;
    assert!(matches!(result, Err(CdpError::OutcomeUnknown { .. })));
    assert!(
        !fake
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|(tool, args)| tool == "browser_cdp" && args["method"] == "Input.insertText")
    );
}

#[tokio::test]
async fn bezbrowser_fill_types_literal_text_and_falls_back_to_cdp_input() {
  for no_literal in [false, true] {
    let fake = Arc::new(FakeMcp { no_literal, ..FakeMcp::default() });
    let mut page = PageConnection::claim_bezbrowser(
        fake.clone(),
        "browser".into(),
        identity(),
        None,
        "https://chatgpt.com", None, None,
    )
    .await
    .unwrap();

    page.site(
        "fill",
        json!({"cdpInput": true, "text": "PONG", "ticket": "ticket-1"}),
        || "fill".into(),
    )
    .await
    .unwrap();

    let calls = fake.calls.lock().unwrap();
    let by_cdp = calls.iter().any(|(tool, args)| {
        tool == "browser_cdp"
            && args["method"] == "Input.insertText"
            && args["params"]["text"] == "PONG"
    });
    assert_eq!(by_cdp, no_literal);
    assert!(calls.iter().any(|(tool, args)| {
        tool == "browser_cdp"
            && args["method"] == "Runtime.evaluate"
            && args["params"]["expression"]
                .as_str()
                .is_some_and(|expression| expression.contains("__herderCdpInsertTextTicket"))
    }));
  }
}

#[tokio::test]
async fn bezbrowser_click_uses_the_provider_submit_control() {
    let fake = Arc::new(FakeMcp::default());
    let mut page = PageConnection::claim_bezbrowser(
        fake.clone(),
        "browser".into(),
        identity(),
        None,
        "https://chatgpt.com", None, None,
    )
    .await
    .unwrap();

    page.site("click", json!({"cdpClick": true}), || "click".into())
        .await
        .unwrap();

    let calls = fake.calls.lock().unwrap();
    assert!(calls.iter().any(|(tool, args)| {
        tool == "browser_cdp"
            && args["method"] == "Runtime.evaluate"
            && args["params"]["expression"] == "click"
    }));
    assert!(!calls.iter().any(|(tool, args)| {
        tool == "browser_cdp" && args["method"] == "Input.dispatchKeyEvent"
    }));
}

#[tokio::test]
async fn bezbrowser_click_does_not_dispatch_enter_when_composer_rejects() {
    let fake = Arc::new(FakeMcp {
        false_click: true,
        ..Default::default()
    });
    let mut page = PageConnection::claim_bezbrowser(
        fake.clone(),
        "browser".into(),
        identity(),
        None,
        "https://chatgpt.com", None, None,
    )
    .await
    .unwrap();

    page.site("click", json!({"cdpClick": true}), || "click".into())
        .await
        .unwrap();

    assert!(!fake.calls.lock().unwrap().iter().any(|(tool, args)| {
        tool == "browser_cdp" && args["method"] == "Input.dispatchKeyEvent"
    }));
}

#[tokio::test]
async fn direct_and_extension_sites_never_issue_bezbrowser_cdp_commands() {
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


/// A tab that is created for a chat enters the chat itself: one load of the site, not the entry route and then the chat.
#[tokio::test]
async fn a_tab_created_for_a_chat_lands_on_the_chat_in_one_load() {
    let fake = Arc::new(FakeMcp::default());
    let landing = "https://chatgpt.com/c/6b2afb70-b850-83e8-b66f-5bb23c7e83fa".to_owned();
    let page = LANDING
        .scope(landing.clone(), PageConnection::claim_bezbrowser(fake.clone(), "browser".into(), identity(), None, "https://chatgpt.com", None, None))
        .await;
    assert!(page.is_ok());
    let calls = fake.calls.lock().unwrap();
    assert_eq!(calls[0].1["url"], "about:blank");
    let enters: Vec<String> = calls
        .iter()
        .filter_map(|(tool, args)| (tool == "browser_cdp").then(|| args["params"]["expression"].as_str()).flatten())
        .filter(|expression| expression.contains("location.assign"))
        .map(str::to_owned)
        .collect();
    assert_eq!(enters.len(), 1, "one navigation: {enters:?}");
    assert!(enters[0].contains(&landing) && !enters[0].contains("/chat\""), "{enters:?}");
}

/// A tab that was opened blank for the script and cannot enter the chat is closed, never left on `about:blank` to fill
/// the profile (the limit of tabs counts it).
#[tokio::test]
async fn a_tab_that_cannot_enter_the_chat_is_closed_not_left_blank() {
    let fake = Arc::new(FakeMcp::default());
    fake.drop_cdp.store(true, Ordering::Relaxed);
    let result = PageConnection::claim_bezbrowser(
        fake.clone(), "browser".into(), identity(), None, "https://chatgpt.com", None, None,
    )
    .await;
    assert!(result.is_err());
    let calls = fake.calls.lock().unwrap();
    assert_eq!(calls[0].1["url"], "about:blank");
    assert!(
        calls.iter().any(|(tool, args)| tool == "browser_tabs" && args["action"] == "close" && args["tabId"] == 41),
        "the blank tab is closed: {calls:?}"
    );
}

#[tokio::test]
async fn the_network_script_is_saved_for_our_tab_so_that_it_outlives_the_lease_and_read_by_cursor() {
    let fake = Arc::new(FakeMcp::default());
    let mut page = PageConnection::claim_bezbrowser(
        fake.clone(), "browser".into(), identity(), None, "https://chatgpt.com", None, None,
    )
    .await
    .unwrap();
    assert!(page.install_network_script(true).await);
    let (events, next) = page.network_events(3).await.unwrap();
    assert_eq!((events.len(), next), (1, 7));
    page.remove_network_script().await;
    let calls = fake.calls.lock().unwrap();
    let save = calls.iter().find(|(tool, _)| tool == "browser_script_save").unwrap();
    assert_eq!(save.1["name"], "herder-chatgpt-network-41");
    assert_eq!((save.1["world"].as_str(), save.1["runAt"].as_str()), (Some("MAIN"), Some("document_start")));
    // Bound to the tab, not to the lease: a script bound to a lease stops (and its events are dropped) when the runner
    // releases the tab, and every turn after the first one is then unseen (live 23.12).
    // Exactly `{tabId}`: the tool refuses any other key in `scope` (the browser is the top-level `browserId`), and a
    // refused save left every new tab without its script (live 23.12, armed=false).
    assert_eq!(save.1["scope"], serde_json::json!({"tabId": 41}));
    assert_eq!(save.1["browserId"], "browser");
    assert!(save.1["code"].as_str().is_some_and(|code| code.contains("backend-api")));
    let read = calls.iter().find(|(tool, args)| tool == "browser_script_events" && args["since"] == 3).unwrap();
    assert_eq!((read.1["tabId"].as_u64(), read.1["since"].as_u64()), (Some(41), Some(3)));
    assert!(calls.iter().any(|(tool, args)| tool == "browser_script_delete" && args["name"] == "herder-chatgpt-network-41"));
}

#[tokio::test]
async fn a_tab_that_is_not_ours_gets_the_script_for_the_lease_and_the_tab_at_once() {
    let fake = Arc::new(FakeMcp::default());
    let mut page = PageConnection::claim_bezbrowser(
        fake.clone(), "browser".into(), identity(), None, "https://chatgpt.com", None, None,
    )
    .await
    .unwrap();
    assert!(page.install_network_script(false).await);
    let calls = fake.calls.lock().unwrap();
    let saves: Vec<_> = calls.iter().filter(|(tool, _)| tool == "browser_script_save").collect();
    let last = saves.last().unwrap();
    // Bridge 0.8.6: both keys inject the script into the loaded page now and keep the scope of the tab after the lease ends.
    assert_eq!(last.1["scope"], serde_json::json!({"leaseId": "lease-1", "tabId": 41}));
}


#[tokio::test]
async fn the_sweep_deletes_the_script_of_a_closed_tab_from_the_bridges_wrapped_list() {
    let fake = Arc::new(FakeMcp::default());
    let mut page = PageConnection::claim_bezbrowser(fake.clone(), "sweep-browser".into(), identity(), None, "https://chatgpt.com", None, None).await.unwrap();
    page.sweep_network_scripts().await;
    let deleted: Vec<Value> = fake.calls.lock().unwrap().iter().filter(|(tool, _)| tool == "browser_script_delete").map(|(_, args)| args["name"].clone()).collect();
    assert_eq!(deleted, vec![json!("herder-chatgpt-network-99")]);
}

#[tokio::test]
async fn a_refused_tab_release_retries_only_the_same_lease_once() {
    for (case, errors, expected) in [
        ("retry", vec!["FIXTURE_TEMPORARY"], 2),
        ("double", vec!["FIXTURE_TEMPORARY","FIXTURE_TEMPORARY"], 2),
        ("gone-lease", vec!["LEASE_REQUIRED"], 1),
        ("gone-tab", vec!["TAB_NOT_FOUND"], 1),
        ("ok", vec![], 1),
    ] {
        let fake = Arc::new(FakeMcp { release_errors: Mutex::new(errors.into()), ..FakeMcp::default() });
        let page = PageConnection::claim_bezbrowser(fake.clone(), format!("release-{case}"), identity(), None, "https://chatgpt.com", None, None)
            .await.unwrap();
        page.close().await;
        let calls = fake.calls.lock().unwrap();
        let releases: Vec<_> = calls.iter().filter(|(tool,_)| tool=="browser_tab_release").map(|(_,args)| args).collect();
        assert_eq!(releases.len(),expected,"{case}");
        assert!(releases.iter().all(|args| *args == releases[0]), "retry must not claim or change the lease");
    }
}

#[tokio::test]
async fn a_new_user_prevents_the_second_release() {
    let fake = Arc::new(FakeMcp { release_errors: Mutex::new(vec!["FIXTURE_TEMPORARY"].into()), ..FakeMcp::default() });
    release_tab(fake.clone(), "release-new-user", 41, "lease-1", ||
        !fake.calls.lock().unwrap().iter().any(|(tool,_)| tool == "browser_tab_release")).await;
    assert_eq!(fake.calls.lock().unwrap().iter().filter(|(tool,_)| tool == "browser_tab_release").count(),1);
}
