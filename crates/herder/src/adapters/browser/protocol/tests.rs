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
                // A script saved into one of our own leases is the network script; anything else is global.
                self.calls.lock().unwrap().push(if tool == "browser_script_save" && !args["scope"]["leaseId"].is_null() { "browser_script_save_scoped".to_owned() } else { tool.to_owned() });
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
            (6, "archiveSession", json!({"id":REMOTE})),
            (3, "getSession", json!({"id":REMOTE})),
        ] {
            let frame = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
            write.write_all(format!("{frame}\n").as_bytes()).await.unwrap();
        }
        let entered = timeout(Duration::from_secs(5), browser.entered.notified()).await;
        // Send cancel only after the optional operation has entered its barrier.
        // Both requests use this same sequential AHAP connection.
        let cancel = json!({"jsonrpc":"2.0","id":4,"method":"cancelTurn",
            "params":{"id":REMOTE,"inputMessageId":"input"}});
        write.write_all(format!("{cancel}\n").as_bytes()).await.unwrap();
        let mut lines = BufReader::new(read).lines();
        let mut archived = Value::Null;
        let response = timeout(Duration::from_secs(5), async {
            loop {
                let line = lines.next_line().await.unwrap().expect("AHAP reply");
                let value: Value = serde_json::from_str(&line).unwrap();
                if value["id"] == 6 { archived = value["result"].clone(); }
                if value["id"] == 4 { break value; }
            }
        }).await;
        // Always release the owned barrier before asserting, including the RED path.
        *browser.released.lock().unwrap() = true;
        browser.release.notify_all();
        write.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"shutdown\",\"params\":{}}\n").await.unwrap();
        let finished = timeout(Duration::from_secs(5), serving).await;
        assert!(entered.is_ok(), "fixture never reached the optional poll");
        assert_eq!(archived, json!({"ok":true,"sessionId":REMOTE}));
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
