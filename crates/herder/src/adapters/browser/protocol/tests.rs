//! Browser RPC protocol tests.

use super::*;
use crate::adapters::cdp::CdpTargetIdentity;

#[tokio::test]
async fn pending_answer_hint_does_not_block_cancel_on_the_same_ahap_connection() {
    tokio::task::LocalSet::new().run_until(async {
        use crate::application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError};
        use std::sync::{Arc, Condvar, Mutex, atomic::{AtomicBool, Ordering}};
        use tokio::{io::{AsyncBufReadExt, AsyncWriteExt, BufReader}, sync::Notify, time::{Duration, timeout}};

        const REMOTE: &str = "c0010000-0000-4000-8000-000000000001";
        #[derive(Default)]
        struct Browser {
            entered: Notify,
            released: Mutex<bool>,
            release: Condvar,
            cancelled_before_release: AtomicBool,
            calls: Mutex<Vec<String>>,
        }
        impl Browser {
            fn hold_poll(&self) {
                self.entered.notify_one();
                let mut released = self.released.lock().unwrap();
                while !*released {
                    released = self.release.wait(released).unwrap();
                }
            }
        }
        impl BrowserMcp for Browser {
            fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
                crate::adapters::browser::schema_check::assert_valid(tool, &args);
                // A script saved into one of our own leases is the network script; anything else is global.
                self.calls.lock().unwrap().push(if tool == "browser_script_save" && (!args["scope"]["leaseId"].is_null() || !args["scope"]["tabId"].is_null()) { "browser_script_save_scoped".to_owned() } else { tool.to_owned() });
                let value = match tool {
                    "browser_tabs" if args["action"] == "create" => json!({"tab":{"tabId":1},"lease":{"leaseId":"lease-1"}}),
                    "browser_tabs" | "browser_tab_release" => if args["action"] == "list" { json!({"tabs":[],"leases":[]}) } else { Value::Null },
                    "browser_tab_claim" => json!({"lease":{"leaseId":"lease-1"}}),
                    "browser_status" => json!({"browsers":[{"browserId":"fixture","userScripts":"available"}]}),
                    "browser_script_save" => json!({"armed": false}),
                    "browser_script_delete" => json!({"deleted": true}),
                    "browser_script_events" => {
                        if args["waitMs"].as_u64().unwrap_or(0) > 0 { self.hold_poll(); }
                        json!({"next":0,"events":[]})
                    }
                    "browser_cdp" if args["method"] == "Runtime.evaluate" => {
                        let expression = args["params"]["expression"].as_str().unwrap();
                        let observed = if expression.contains("herder.reserved") { json!(true) } else if expression.contains("herder.answer_ready.observe") {
                            assert_eq!(args["browserId"], "fixture");
                            assert_eq!(args["tabId"], 1);
                            assert_eq!(args["leaseId"], "lease-1");
                            self.hold_poll();
                            let options: Value = serde_json::from_str(expression.rsplit_once(").observe(").unwrap().1.strip_suffix(')').unwrap()).unwrap();
                            json!({"owner":options["owner"],"documentId":options["documentId"],
                                "deadlineMs":options["deadlineMs"],"available":true,"cleaned":true,"next":0,"events":[],"state":null})
                        } else if expression.contains("herder.answer_ready.probe") {
                            json!({"clockMs":1000,"documentId":"fixture-document","origin":"https://chatgpt.com","route":REMOTE})
                        } else if expression.contains("herder.answer_ready.stop") {
                            // A cleanup acknowledgement is independent of the deliberately held
                            // poll receipt. The test releases that receipt only after cancel.
                            let options: Value = serde_json::from_str(expression.rsplit_once(").stop(").unwrap().1.strip_suffix(')').unwrap()).unwrap();
                            json!({"owner":options["owner"],"documentId":options["documentId"],
                                "deadlineMs":options["deadlineMs"],"stopped":true,"settled":true})
                        } else if expression.contains("herder.chatgpt.archive") {
                            assert_eq!(args["leaseId"], "lease-1");
                            json!({"origin":"https://chatgpt.com","scope":"0".repeat(64),"id":REMOTE,"state":"archived"})
                        } else if expression.contains("herder.chatgpt.activity") {
                            json!({"origin":"https://chatgpt.com","scope":"0".repeat(64),
                                "value":{"id":REMOTE,"activity":"busy"}})
                        } else if expression.contains("herder.chatgpt.cancel") {
                            self.cancelled_before_release.store(!*self.released.lock().unwrap(), Ordering::SeqCst);
                            json!({"origin":"https://chatgpt.com","scope":"0".repeat(64),
                                "value":{"id":REMOTE,"inputMessageId":"input","stopped":true}})
                        } else if expression.contains("location.pathname") {
                            json!({"origin":"https://chatgpt.com","path":format!("/c/{REMOTE}"),"href":format!("https://chatgpt.com/c/{REMOTE}")})
                        } else {
                            json!({"origin":"https://chatgpt.com","scope":"0".repeat(64)})
                        };
                        json!({"result":{"value":observed}})
                    }
                    "browser_cdp" => json!({}),
                    _ => panic!("unexpected fixture tool: {tool}"),
                };
                Ok(value)
            }
        }

        let home = tempfile::tempdir().unwrap();
        let browser = Arc::new(Browser::default());
        let mut cfg = config(Provider::ChatGpt);
        cfg.endpoint = "https://chatgpt.com".into();
        cfg.browser_id = Some("fixture".into()); cfg.bezbrowser_namespace = Some("fixture".into());
        cfg.bezbrowser = Some(browser.clone());
        cfg.home = home.path().into();
        cfg.cwd = home.path().into();
        let (client, server) = tokio::io::duplex(16 * 1024);
        let (read, mut write) = tokio::io::split(client);
        let (server_read, server_write) = tokio::io::split(server);
        let serving = tokio::task::spawn_local(serve(cfg, BufReader::new(server_read), server_write));
        for (id, method, params) in [
            (1, "initialize", json!({"harness":"chatgpt","ahapVersion":"0.1"})),
            (2, "init", json!({})),
            (7, "createSession", json!({"options":{"name":"fixture","cwd":"/fixture"}})),
            (3, "getSession", json!({"id":REMOTE})),
        ] {
            let frame = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
            write.write_all(format!("{frame}\n").as_bytes()).await.unwrap();
        }
        let entered = timeout(Duration::from_secs(30), browser.entered.notified()).await;
        // Send cancel only after the optional operation has entered its barrier.
        // Both requests use this same sequential AHAP connection.
        let cancel = json!({"jsonrpc":"2.0","id":4,"method":"cancelTurn",
            "params":{"id":REMOTE,"inputMessageId":"input"}});
        write.write_all(format!("{cancel}\n").as_bytes()).await.unwrap();
        let mut lines = BufReader::new(read).lines();
        let response = timeout(Duration::from_secs(30), async {
            loop {
                let line = lines.next_line().await.unwrap().expect("AHAP reply");
                let value: Value = serde_json::from_str(&line).unwrap();
                if value["id"] == 4 { break value; }
            }
        }).await;
        // Always release the owned barrier before asserting, including the RED path.
        *browser.released.lock().unwrap() = true;
        browser.release.notify_all();
        write.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"shutdown\",\"params\":{}}\n").await.unwrap();
        let finished = timeout(Duration::from_secs(30), serving).await;
        assert!(entered.is_ok(), "fixture never reached the optional poll");
        let response = response.expect("cancel must finish while the optional poll is held");
        assert_eq!(response["result"]["cancelled"], true);
        assert!(browser.cancelled_before_release.load(Ordering::SeqCst));
        finished.unwrap().unwrap().unwrap();
        assert!(!browser.calls.lock().unwrap().iter().any(|tool| tool == "browser_script_save"));
    }).await;
}

#[test]
fn legacy_ahap_messages_strip_index_evidence_and_opt_in_uses_a_sidecar() {
    let legacy = json!([{"id":"answer","role":"assistant","text":"done"}]);
    let mut internal = legacy.clone();
    internal[0]["_herder_index"] =
        json!({"phase":null,"completionStatus":"finished_successfully","endTurn":true});
    assert_eq!(message_response(internal.clone(), false).unwrap(), legacy);
    let envelope = message_response(internal, true).unwrap();
    assert_eq!(envelope["messages"], legacy);
    assert_eq!(envelope["index_observations"][0]["id"], "answer");
    assert_eq!(
        envelope["index_observations"][0]["metadata"]["endTurn"],
        true
    );
    assert_eq!(message_response(json!([]), false).unwrap(), json!([]));
}

pub(super) fn config(provider: Provider) -> Config {
    Config {
        provider,
        endpoint: String::new(),
        scope: "0".repeat(64),
        origin_port: None,
        extension: None,
        browser_id: None,
        bezbrowser_namespace: None,
        bezbrowser_legacy_namespace: None,
        bezbrowser: None,
        identity: CdpTargetIdentity {
            node_id: "n".into(),
            instance_id: "i".into(),
            browser_context_id: "c".into(),
            target_id: "t".into(),
        },
        home: "/unused".into(),
        cwd: "/unused".into(),
    }
}

#[tokio::test]
async fn activity_reports_a_provider_429_and_a_bridge_pause_differently() {
    use crate::application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError};
    use std::sync::Arc;
    const CHAT: &str = "c0010000-0000-4000-8000-000000000001";
    struct Browser(bool);
    impl BrowserMcp for Browser {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            Ok(match tool {
                "browser_tabs" if args["action"] == "list" => json!({"tabs":[],"leases":[]}),
                "browser_tabs" if args["action"] == "create" => json!({
                    "tab":{"tabId":1}, "lease":{"leaseId":"activity-anchor"}
                }),
                "browser_cdp" if args["method"] == "Runtime.evaluate" => {
                    let expression = args["params"]["expression"].as_str().unwrap();
                    let mut page = json!({"origin":"https://chatgpt.com","scope":"a".repeat(64)});
                    if expression.contains("herder.chatgpt.activity") {
                        if self.0 {
                            return Err(ParentSinkError {
                                code:"browser_chat_tool_error", retry_at:None,
                                retry_after_ms:Some(7250), message:"owner_read_cooling_down".into(),
                            });
                        }
                        page["error"] = json!("provider");
                        page["status"] = json!(429);
                        page["retryAfter"] = json!("600");
                    }
                    json!({"result":{"value":page}})
                }
                "browser_script_save" | "browser_script_delete" => json!({"armed":false}),
                "browser_script_list" => json!({"value":[]}),
                "browser_script_events" => json!({"events":[],"next":0}),
                _ => json!({}),
            })
        }
    }
    for (bridge, code, ms) in [(false, "rate_limited", 600_000), (true, "local_read_pause", 7_250)] {
        let home = tempfile::tempdir().unwrap();
        let mut cfg = config(Provider::ChatGpt);
        let browser = format!("fixture-activity-limit-{bridge}");
        cfg.home = home.path().into();
        cfg.endpoint = "https://chatgpt.com".into();
        cfg.bezbrowser = Some(Arc::new(Browser(bridge)));
        cfg.browser_id = Some(browser.clone());
        cfg.bezbrowser_namespace = Some(browser.clone());
        cfg.identity.browser_context_id = browser;
        cfg.identity.target_id = "bezbrowser-anchor".into();
        cfg.scope = "a".repeat(64);
        let sessions = Sessions::open(&cfg).await.unwrap();
        let mut runner = Runner {
            config: cfg, initialized: true, ready: true, sessions: Some(sessions),
            reopen: None, closing: Default::default(),
        };
        let request = json!({"jsonrpc":"2.0","id":1,"method":"getSession",
            "params":{"id":format!("chatgpt::{CHAT}")}}).to_string() + "\n";
        let mut output = Vec::new();
        super::serve::serve_with(
            &mut runner, tokio::io::BufReader::new(request.as_bytes()), &mut output,
            std::time::Duration::from_secs(8),
        ).await.unwrap();
        let reply: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(reply["error"]["data"], json!({"error":code,"retry_after_ms":ms}), "{reply}");
    }
}

#[tokio::test]
async fn bounded_frames_resynchronize_without_opening_a_browser() {
    for provider in [Provider::ChatGpt, Provider::Zai] {
        let mut input = vec![b'x'; MAX_FRAME + 27];
        input.push(b'\n');
        for (id, method, params) in [
            (1, "sendMessage", json!({})),
            (
                2,
                "initialize",
                json!({"harness":provider.name(),"ahapVersion":"0.1"}),
            ),
            (3, "getSession", json!({"id":"unknown"})),
            (4, "interrupt", json!({})),
            (5, "shutdown", json!({})),
        ] {
            serde_json::to_writer(
                &mut input,
                &json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
            )
            .unwrap();
            input.push(b'\n');
        }
        let mut output = Vec::new();
        serve(config(provider), input.as_slice(), &mut output)
            .await
            .unwrap();
        let frames: Vec<Value> = serde_json::Deserializer::from_slice(&output)
            .into_iter()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(frames.len(), 6);
        assert_eq!(frames[0]["error"]["code"], -32001);
        assert_eq!(frames[1]["error"]["code"], -32600);
        assert_eq!(frames[2]["result"]["harness"], provider.name());
        let caps =
            crate::domain::harness_caps::HarnessCaps::from_init(&frames[2]["result"]).unwrap();
        assert_eq!(caps.single_turn, matches!(provider, Provider::ChatGpt));
        assert_eq!(frames[3]["error"]["code"], -32600);
        assert_eq!(frames[4]["error"]["code"], -32601);
        assert_eq!(frames[5]["result"], Value::Null);
    }
}

#[test]
fn refuses_to_reinterpret_current_turn_or_attached_content_as_a_plain_send() {
    for incompatible in [
        json!({"steer":true}),
        json!({"activeTurnOnly":true}),
        json!({"start":true}),
        json!({"queue":false}),
        json!({"attachments":["file"]}),
        json!({"expectedTurnId":"stale"}),
    ] {
        let mut options = json!({"message":"hello","inputId":"key"});
        options
            .as_object_mut()
            .unwrap()
            .extend(incompatible.as_object().unwrap().clone());
        assert_eq!(
            send_options(Provider::ChatGpt, &options),
            Err(RpcError::Invalid)
        );
    }
    assert_eq!(
        send_options(
            Provider::ChatGpt,
            &json!({"inputId":"key","message":"  exact text  ","queue":true})
        ),
        Ok(("  exact text  ", "key", vec![]))
    );
}

#[test]
fn attachment_only_input_respects_the_native_composer() {
    let value = json!({"message":"","queue":true,"inputId":"file-only",
        "attachments":[{"name":"data.bin","mime_type":"application/octet-stream","data_base64":"AP8="}]});
    assert_eq!(send_options(Provider::Zai, &value), Err(RpcError::Invalid));
    let (text, key, files) = send_options(Provider::ChatGpt, &value).unwrap();
    assert_eq!((text, key), ("", "file-only"));
    assert_eq!(files[0].data_base64, "AP8=");
    assert_eq!(
        send_options(Provider::ChatGpt, &json!({"message":"","inputId":"empty"})),
        Err(RpcError::Invalid)
    );
}

/// A create that stays in flight for minutes (the receipt wait) must not hold a listing or a read
/// back, and the calls that are not reads keep their order.
#[tokio::test]
async fn a_read_is_answered_while_a_write_is_in_flight_and_writes_keep_their_order() {
    use super::serve::{Dispatcher, serve_with};
    use std::sync::Arc;
    use tokio::{io::{AsyncBufReadExt, AsyncWriteExt, BufReader}, sync::Notify, time::{Duration, timeout}};

    struct Fake {
        started: Arc<Notify>,
        gate: Arc<Notify>,
        order: Vec<String>,
    }
    impl Dispatcher for Fake {
        type Busy = ();
        fn busy(&self) {}
        async fn answer_while_busy(_: &(), method: &str, _: &Value) -> Option<Result<Value, RpcError>> {
            match method {
                "listSessions" => Some(Ok(json!(["drafts only"]))),
                "getSession" | "getSessionMessages" => Some(Err(RpcError::Unavailable)),
                _ => None,
            }
        }
        async fn dispatch(&mut self, method: &str, _: &Value) -> Result<Value, RpcError> {
            self.order.push(method.to_owned());
            if method == "createSession" {
                self.started.notify_one();
                self.gate.notified().await;
            }
            Ok(json!({"method": method}))
        }
        async fn tab_ask(&self, _: &Value) -> Value {
            Value::Null
        }
        async fn finish(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    tokio::task::LocalSet::new().run_until(async {
        let (started, gate) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let (client, server) = tokio::io::duplex(16 * 1024);
        let (read, mut write) = tokio::io::split(client);
        let (server_read, server_write) = tokio::io::split(server);
        let mut fake = Fake { started: started.clone(), gate: gate.clone(), order: Vec::new() };
        let serving = tokio::task::spawn_local(async move {
            serve_with(&mut fake, BufReader::new(server_read), server_write, Duration::from_millis(100)).await.unwrap();
            fake.order
        });
        let send = |id: u64, method: &str| format!("{}\n", json!({"jsonrpc":"2.0","id":id,"method":method,"params":{}}));
        write.write_all(send(1, "createSession").as_bytes()).await.unwrap();
        timeout(Duration::from_secs(5), started.notified()).await.expect("the create started");
        for (id, method) in [(2, "listSessions"), (3, "getSession"), (4, "sendMessage"), (5, "archiveSession")] {
            write.write_all(send(id, method).as_bytes()).await.unwrap();
        }
        let mut lines = BufReader::new(read).lines();
        async fn read_json<R: tokio::io::AsyncBufRead + Unpin>(lines: &mut tokio::io::Lines<R>) -> Value {
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap()
        }
        // While the create is in flight: the two reads are answered, in order, and nothing else.
        let list = timeout(Duration::from_secs(5), read_json(&mut lines)).await.expect("the listing was answered while the create waited");
        assert_eq!((list["id"].as_u64(), list["result"][0].as_str()), (Some(2), Some("drafts only")));
        let get = timeout(Duration::from_secs(5), read_json(&mut lines)).await.expect("the read was answered while the create waited");
        assert_eq!((get["id"].as_u64(), get["error"]["code"].as_i64()), (Some(3), Some(-32000)));
        gate.notify_one();
        let mut rest = Vec::new();
        for _ in 0..3 {
            rest.push(timeout(Duration::from_secs(5), read_json(&mut lines)).await.unwrap()["id"].as_u64().unwrap());
        }
        assert_eq!(rest, [1, 4, 5], "the create finishes first, then the queued calls in the order they came");
        write.shutdown().await.unwrap();
        let order = timeout(Duration::from_secs(5), serving).await.unwrap().unwrap();
        assert_eq!(order, ["createSession", "sendMessage", "archiveSession"]);
    }).await;
}

/// Three chats at once, one with a long send: the chat a tab shows is read at once from that tab, the chat nobody shows is
/// refused as busy with the name of the call that holds the runner and for how long (it is not a failure of the chat).
#[tokio::test]
async fn a_chat_that_a_tab_shows_is_read_while_another_chat_is_written_and_the_other_is_told_what_holds_the_runner() {
    use super::serve::{Dispatcher, serve_with};
    use std::sync::Arc;
    use tokio::{io::{AsyncBufReadExt, AsyncWriteExt, BufReader}, sync::Notify, time::{Duration, timeout}};

    struct Fake { started: Arc<Notify>, gate: Arc<Notify> }
    impl Dispatcher for Fake {
        type Busy = ();
        fn busy(&self) {}
        async fn answer_while_busy(_: &(), method: &str, params: &Value) -> Option<Result<Value, RpcError>> {
            match (method, params["id"].as_str()) {
                ("getSessionMessages", Some("shown")) => Some(Ok(json!([{"id": "m1", "role": "assistant"}]))),
                ("getSessionMessages", _) => Some(Err(RpcError::Busy)),
                _ => None,
            }
        }
        async fn dispatch(&mut self, method: &str, _: &Value) -> Result<Value, RpcError> {
            if method == "sendMessage" {
                self.started.notify_one();
                self.gate.notified().await;
            }
            Ok(json!({"method": method}))
        }
        async fn tab_ask(&self, _: &Value) -> Value { Value::Null }
        async fn finish(&mut self) -> std::io::Result<()> { Ok(()) }
    }

    tokio::task::LocalSet::new().run_until(async {
        let (started, gate) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let (client, server) = tokio::io::duplex(16 * 1024);
        let (read, mut write) = tokio::io::split(client);
        let (server_read, server_write) = tokio::io::split(server);
        let mut fake = Fake { started: started.clone(), gate: gate.clone() };
        let serving = tokio::task::spawn_local(async move {
            serve_with(&mut fake, BufReader::new(server_read), server_write, Duration::from_millis(100)).await.unwrap();
        });
        let send = |id: u64, method: &str, chat: &str| format!("{}\n", json!({"jsonrpc":"2.0","id":id,"method":method,"params":{"id":chat}}));
        write.write_all(send(1, "sendMessage", "writing").as_bytes()).await.unwrap();
        timeout(Duration::from_secs(5), started.notified()).await.expect("the send started");
        write.write_all(send(2, "getSessionMessages", "shown").as_bytes()).await.unwrap();
        write.write_all(send(3, "getSessionMessages", "nobody-shows").as_bytes()).await.unwrap();
        let mut lines = BufReader::new(read).lines();
        async fn next<R: tokio::io::AsyncBufRead + Unpin>(lines: &mut tokio::io::Lines<R>) -> Value {
            serde_json::from_str(&timeout(Duration::from_secs(5), lines.next_line()).await.expect("answered while the send waited").unwrap().unwrap()).unwrap()
        }
        let shown = next(&mut lines).await;
        assert_eq!((shown["id"].as_u64(), shown["result"][0]["id"].as_str()), (Some(2), Some("m1")), "read from its tab, not refused");
        let refused = next(&mut lines).await;
        assert_eq!(refused["id"].as_u64(), Some(3));
        assert_eq!(refused["error"]["data"]["error"], "runner_busy_with_a_write");
        assert_eq!(refused["error"]["data"]["busyMethod"], "sendMessage", "the refusal names the call in flight");
        assert!(refused["error"]["data"]["busyForMs"].as_u64().is_some());
        gate.notify_one();
        write.shutdown().await.unwrap();
        timeout(Duration::from_secs(5), serving).await.unwrap().unwrap();
    }).await;
}

/// The page of the account listed a chat and a Dot by itself: herder names them, tells their row and opens no tab for them.
#[tokio::test]
async fn chats_the_page_listed_are_in_the_inventory_without_a_tab() {
    use crate::application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError};
    use std::sync::{Arc, Mutex};
    const CHAT: &str = "6b26a218-9318-83eb-be97-1b9b22e4ae43";
    const BOUND: &str = "c0010000-0000-4000-8000-000000000001";
    struct Browser(Mutex<Vec<String>>);
    impl BrowserMcp for Browser {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            crate::adapters::browser::schema_check::assert_valid(tool, &args);
            self.0.lock().unwrap().push(format!("{tool}:{}", args["action"].as_str().unwrap_or_default()));
            Ok(match tool {
                "browser_script_events" => {
                    let dot = format!("{}~{}", "a".repeat(64), "b".repeat(32));
                    let rows = json!([{"id": CHAT, "title": "Разбор счетов", "at": "2026-12-24T10:00:00Z", "origin": null}, {"id": BOUND, "title": "Сверка расходов"}, {"dot": dot, "title": "Точка", "primary": true}]);
                    json!({"events": [{"name": "ready", "data": {}}, {"name": "chats", "ts": 1, "data": {"chats": rows}}], "next": 2})
                }
                "browser_tabs" => json!({"tabs": [], "leases": []}),
                _ => json!({}),
            })
        }
    }
    let home = tempfile::tempdir().unwrap();
    let browser = Arc::new(Browser(Mutex::default()));
    let mut cfg = config(Provider::ChatGpt);
    cfg.browser_id = Some("fixture".into());
    cfg.bezbrowser_namespace = Some("fixture".into());
    cfg.bezbrowser = Some(browser.clone());
    cfg.home = home.path().into();
    let drafts = super::super::sessions::Sessions::store(&cfg);
    let draft = drafts.create("Initial prompt").unwrap();
    drafts.begin(&draft.id).unwrap();
    drafts.bind(&draft.id, BOUND, "input-1", "bezbrowser-tab-2").unwrap();
    let draft_id = format!("chatgpt::{}", draft.id.replacen(':', "%3A", 1));
    let frames = [
        ("initialize", json!({"harness":"chatgpt","ahapVersion":"0.1"})),
        ("init", json!({})),
        ("listSessions", json!({})),
        ("listSessions", json!({"options": {"inventory": true}})),
        ("getSession", json!({"id": format!("chatgpt::{CHAT}")})),
        ("shutdown", json!({})),
    ];
    let input: String = frames.iter().enumerate()
        .map(|(id, (method, params))| format!("{}\n", json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))).collect();
    let mut output = Vec::new();
    serve(cfg, input.as_bytes(), &mut output).await.unwrap();
    let answers: Vec<Value> = String::from_utf8(output).unwrap().lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    let listed: Vec<_> = answers[3]["result"].as_array().unwrap_or_else(|| panic!("{answers:?}")).iter().map(|row| (row["id"].as_str().unwrap(), row["title"].as_str().unwrap())).collect();
    let dot = format!("chatgpt::dot_{}_{}", "a".repeat(64), "b".repeat(32));
    assert_eq!(listed, [(format!("chatgpt::{CHAT}").as_str(), "Разбор счетов"), (dot.as_str(), "Dot")]);
    let row = &answers[4]["result"];
    assert_eq!((row["title"].as_str(), row["status"].as_str(), row["lastActivity"].as_str()), (Some("Разбор счетов"), Some("unknown"), Some("2026-12-24T10:00:00.000Z")), "{answers:?}");
    assert_eq!(row["meta"]["noOpenTab"], true);
    // Herder did not create them: the account's own chat is a person's, so is the Dot.
    let signs: Vec<_> = answers[3]["result"].as_array().unwrap().iter().map(|row| row["meta"]["startSign"].as_str()).collect();
    assert_eq!(signs, [Some("client_chat"), Some("dot")], "{answers:?}");
    assert_eq!(row["meta"]["startSign"], "client_chat");
    let rows = answers[2]["result"].as_array().unwrap_or_else(|| panic!("{answers:?}"));
    let bound = rows.iter().filter(|row| row["id"] == draft_id).collect::<Vec<_>>();
    assert_eq!(bound.len(), 1, "{rows:?}");
    assert_eq!(bound[0]["title"], "Сверка расходов");
    let calls = browser.0.lock().unwrap();
    assert!(calls.iter().all(|call| call == "browser_script_events:" || call == "browser_tabs:list"), "no tab, no request: {calls:?}");
}

/// An account whose runner is always at work is still looked at: the listing answers with what is known and looks behind the answer.
#[tokio::test]
async fn a_listing_while_the_runner_is_busy_takes_in_what_the_page_listed() {
    use crate::application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError};
    const CHAT: &str = "6b26a218-9318-83eb-be97-1b9b22e4ae43";
    struct Ring;
    impl BrowserMcp for Ring {
        fn call(&self, _: &str, _: Value) -> Result<Value, ParentSinkError> {
            Ok(json!({"events": [{"name": "chats", "data": {"chats": [{"id": CHAT, "title": "Чат"}]}}], "next": 1}))
        }
    }
    let home = tempfile::tempdir().unwrap();
    let mut cfg = config(Provider::ChatGpt);
    cfg.browser_id = Some("fixture".into());
    cfg.bezbrowser = Some(std::sync::Arc::new(Ring));
    cfg.home = home.path().into();
    let ask = || super::serve::busy_read(&cfg, "listSessions", &json!({"options": {"inventory": true}})).unwrap().unwrap();
    assert_eq!(ask(), json!([]), "the answer does not wait for the browser");
    // The look is a task of this runtime: give it turns until it is done; the limit only turns a hang into a failure.
    let rows = tokio::time::timeout(std::time::Duration::from_secs(60), async {
        loop {
            match ask() {
                rows if rows == json!([]) => tokio::task::yield_now().await,
                rows => break rows,
            }
        }
    }).await.expect("the look behind the answer never ended");
    assert_eq!(rows[0]["title"], "Чат", "{rows}");
}

/// The wire between the owner and the runner: a send that arrives behind waiting reads runs next, and a shutdown still
/// comes after everything that was asked before it.
#[tokio::test]
async fn a_send_overtakes_the_reads_that_wait_and_a_shutdown_does_not() {
    use super::serve::{Dispatcher, serve_with};
    use std::{sync::Arc, time::Duration};
    use tokio::{io::{AsyncReadExt, AsyncWriteExt, BufReader}, sync::Notify, time::timeout};
    struct Fake { started: Arc<Notify>, gate: Arc<Notify>, order: Vec<String> }
    impl Dispatcher for Fake {
        type Busy = ();
        fn busy(&self) {}
        async fn answer_while_busy(_: &(), _: &str, _: &Value) -> Option<Result<Value, RpcError>> { None }
        async fn dispatch(&mut self, method: &str, params: &Value) -> Result<Value, RpcError> {
            self.order.push(format!("{method} {}", params["id"].as_str().unwrap_or_default()));
            if self.order.len() == 1 {
                self.started.notify_one();
                self.gate.notified().await;
            }
            Ok(Value::Null)
        }
        async fn tab_ask(&self, _: &Value) -> Value { Value::Null }
        async fn finish(&mut self) -> std::io::Result<()> { Ok(()) }
    }

    tokio::task::LocalSet::new().run_until(async {
        let (started, gate) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let (client, server) = tokio::io::duplex(16 * 1024);
        let (mut read, mut write) = tokio::io::split(client);
        let (server_read, server_write) = tokio::io::split(server);
        let mut fake = Fake { started: started.clone(), gate: gate.clone(), order: Vec::new() };
        let serving = tokio::task::spawn_local(async move {
            serve_with(&mut fake, BufReader::new(server_read), server_write, Duration::from_secs(60)).await.unwrap();
            fake.order
        });
        let calls = [("getSessionMessages", "a"), ("getSessionMessages", "b"), ("getSessionMessages", "c"), ("sendMessage", "d"), ("shutdown", "")];
        let frame = |id: usize| format!("{}\n", json!({"jsonrpc":"2.0","id":id,"method":calls[id].0,"params":{"id":calls[id].1}}));
        write.write_all(frame(0).as_bytes()).await.unwrap();
        timeout(Duration::from_secs(5), started.notified()).await.expect("the first read started");
        for id in 1..calls.len() { write.write_all(frame(id).as_bytes()).await.unwrap(); }
        write.shutdown().await.unwrap();
        for _ in 0..50 { tokio::task::yield_now().await; } // the frames reach the queue while the first read runs
        gate.notify_one();
        let order = timeout(Duration::from_secs(5), serving).await.expect("the runner ended").unwrap();
        assert_eq!(order, ["getSessionMessages a", "sendMessage d", "getSessionMessages b", "getSessionMessages c", "shutdown "]);
        let mut output = String::new();
        read.read_to_string(&mut output).await.unwrap();
        assert_eq!(output.lines().count(), calls.len(), "every call is answered: {output}");
    }).await;
}


#[tokio::test]
async fn exact_session_attachment_metadata_read_does_not_open_a_browser() {
    let mut runner = Runner { config:config(Provider::ChatGpt), initialized:true, ready:true, sessions:None, reopen:None, closing:Default::default() };
    let id = "chatgpt::c0010000-0000-4000-8000-000000000001";
    let metadata = runner.dispatch_once("getSession", &json!({"id":id,"options":{"attachmentDeliveryOnly":true}})).await.unwrap();
    assert_eq!(metadata["id"], id);
    assert_eq!(metadata["meta"]["attachmentDelivery"]["imageInput"], true);
    assert!(jsonschema::is_valid(&crate::adapters::ahap_contract::by_name("getSession").unwrap().result_schema(), &metadata));
    let typed = serde_json::from_value::<crate::adapters::ahap_contract::GetSessionResult>(metadata.clone()).unwrap();
    assert_eq!(serde_json::to_value(typed).unwrap(), metadata);
    assert!(runner.sessions.is_none());
}

#[tokio::test]
async fn old_empty_and_missing_chatgpt_draft_history_needs_no_browser() {
    use crate::application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError};
    use std::{sync::{Arc, atomic::{AtomicUsize, Ordering}}, time::{Duration, SystemTime}};
    struct Offline(AtomicUsize);
    impl BrowserMcp for Offline {
        fn call(&self, _: &str, _: Value) -> Result<Value, ParentSinkError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(ParentSinkError::unknown("fixture_offline"))
        }
    }
    let home = tempfile::tempdir().unwrap();
    let browser = Arc::new(Offline(AtomicUsize::new(0)));
    let mut cfg = config(Provider::ChatGpt);
    cfg.endpoint = "https://chatgpt.com".into();
    cfg.home = home.path().into();
    cfg.browser_id = Some("unknown-drafts".into());
    cfg.bezbrowser_namespace = Some("unknown-drafts".into());
    cfg.bezbrowser = Some(browser.clone());
    let store = Sessions::store(&cfg);
    let old = store.create("old empty draft").unwrap();
    let file = store.root.join("chatgpt").join(&cfg.scope)
        .join(format!("{}.json", old.id.strip_prefix("draft:").unwrap()));
    std::fs::File::open(file).unwrap().set_times(std::fs::FileTimes::new()
        .set_modified(SystemTime::now() - Duration::from_secs(25 * 3600))).unwrap();
    let mut runner = Runner {config:cfg, initialized:true, ready:true, sessions:None, reopen:None, closing:Default::default()};
    let missing = "draft:00000000-0000-4000-8000-000000000001";
    let mut answers = Vec::new();
    for id in [old.id.as_str(), missing] {
        answers.push(serve::Dispatcher::dispatch(&mut runner, "getSessionMessages",
            &json!({"id":id,"includeIndexObservation":true})).await);
    }
    for answer in answers {
        let answer = answer.expect("an unconfirmed local draft has an honest empty history");
        assert_eq!(answer["messages"], json!([]));
        assert_eq!(answer["draft_history_unknown"], true);
    }
    assert_eq!(browser.0.load(Ordering::SeqCst), 0, "no browser read or retry for either local case");
}

/// The bridge itself can refuse create after the runner's tab snapshot said
/// there was room. The wire must distinguish the proven refusal from lost
/// transport; a subsequent listing must not create a tab or show a draft.
#[tokio::test]
async fn bridge_tab_cap_refuses_create_without_an_unknown_outcome() {
    use crate::application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError};
    use std::sync::{Arc, Mutex};
    struct Full {
        code: &'static str,
        message: &'static str,
        calls: Mutex<Vec<(String, Value)>>,
    }
    impl BrowserMcp for Full {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            crate::adapters::browser::schema_check::assert_valid(tool, &args);
            self.calls.lock().unwrap().push((tool.into(), args.clone()));
            match (tool, args["action"].as_str()) {
                ("browser_tabs", Some("list")) => Ok(json!({"tabs": [], "leases": []})),
                ("browser_tabs", Some("create")) => Err(ParentSinkError {
                    code: self.code, message: self.message.into(), retry_at: None, retry_after_ms: None,
                }),
                ("browser_script_events", _) => Ok(json!({"next": 0, "events": []})),
                _ => panic!("a refused create must not touch the site: {tool}"),
            }
        }
    }

    for (code, message, hints, refused) in [
        ("browser_chat_tool_error", "TAB_LIMIT_REACHED", false, true),
        ("browser_chat_tool_error", "TAB_LIMIT_REACHED", true, true),
        ("browser_chat_transport_unknown", "TAB_LIMIT_REACHED", true, false),
        ("browser_chat_tool_error", "TAB_LIMIT_REACHED_EXTRA", true, false),
    ] {
        let home = tempfile::tempdir().unwrap();
        let browser = Arc::new(Full { code, message, calls: Mutex::default() });
        let mut cfg = config(Provider::ChatGpt);
        cfg.browser_id = Some("fixture".into());
        cfg.bezbrowser_namespace = Some("fixture".into());
        cfg.bezbrowser = Some(browser.clone());
        cfg.home = home.path().into();
        cfg.cwd = home.path().into();
        let frames = [
            ("initialize", json!({"harness":"chatgpt","ahapVersion":"0.1"})),
            ("init", json!({})),
            ("createSession", json!({"options":{"name":"fixture","cwd":home.path()},"tabLimitHints":hints})),
            ("listSessions", json!({})),
            ("shutdown", json!({})),
        ];
        let input: String = frames.iter().enumerate()
            .map(|(id, (method, params))| format!("{}\n", json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))).collect();
        let mut output = Vec::new();
        serve(cfg, input.as_bytes(), &mut output).await.unwrap();
        let replies: Vec<Value> = String::from_utf8(output).unwrap().lines()
            .map(|line| serde_json::from_str(line).unwrap()).collect();
        let create = replies.iter().find(|frame| frame["id"] == 2).unwrap();
        if refused {
            assert_eq!(create["error"], json!({"code":-32000,"message":"ChatGPT tab limit reached",
                "data":{"outcome":"not_submitted","reason":"chatgpt_tab_limit"}}));
        } else {
            assert_ne!(create["error"]["data"]["outcome"], "not_submitted", "{create}");
            assert!(create["error"].is_object(), "{create}");
        }
        let read_back = replies.iter().find(|frame| frame["id"] == 3).unwrap();
        assert_eq!(read_back["result"], json!([]));
        assert_eq!(browser.calls.lock().unwrap().iter().filter(|(tool, args)|
            tool == "browser_tabs" && args["action"] == "create").count(), 1);
    }
}
