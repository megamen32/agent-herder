use super::{
    BrowserAttachment, BrowserSubmitError, Config, Provider, RecoveryInput, sessions::Sessions,
    validate_attachments,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{io, path::Path};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const MAX_FRAME: usize = 4 * 1024 * 1024;
mod methods;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RpcError {
    Invalid,
    Protocol,
    Unsupported,
    Identity,
    Missing,
    Unavailable,
    TooLarge,
    Parse,
}

impl RpcError {
    fn frame(self, id: &Value) -> Value {
        let (code, message) = match self {
            Self::Parse => (-32700, "invalid JSON"),
            Self::Protocol => (-32600, "invalid request or adapter initialization sequence"),
            Self::Unsupported => (-32601, "method is not supported by this browser adapter"),
            Self::Invalid => (-32602, "invalid browser adapter parameters"),
            Self::Identity => (-32000, "provider, account or target identity mismatch"),
            Self::Missing => (-32000, "browser session not found"),
            Self::Unavailable => (-32000, "scoped browser operation unavailable"),
            Self::TooLarge => (-32001, "AHAP frame exceeds 4 MiB"),
        };
        json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
    }
}

fn capabilities(config: &Config) -> Value {
    let provider = config.provider;
    let transport = if config.extension.is_some() {
        "herder-extension"
    } else if config.bezbrowser.is_some() {
        "bezbrowser"
    } else {
        "direct-cdp"
    };
    let methods = methods::available(provider, transport == "bezbrowser");
    json!({"harness":provider.name(),"name":match provider { Provider::ChatGpt => "ChatGPT", Provider::DeepSeek => "DeepSeek", Provider::Zai => "Z.ai" },
        "capabilities":{"nativeProtocol":transport,"methods":methods,"deliveryModes":["queue"],
        "controlCapabilities":{"cancelTurn":true,"permissionReply":false,"steer":false},
        "browserFeatures":{"projects":false,"modelSwitch":false,"attachments":true,
            "accountArchiveViaCdp":methods.contains(&"archiveSession"),
            "guardedRecovery":provider.supports_guarded_recovery(),
            "attachmentCaptionRequired":provider.requires_attachment_caption(),
            "maxAttachments":crate::domain::attachment::MAX_ATTACHMENTS,"maxAttachmentBytes":super::MAX_ATTACHMENT_BYTES}}})
}

use methods::{limit, message_response};
pub(super) use methods::stored_error;

fn session_id(params: &Value) -> Result<&str, RpcError> {
    params["id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 512)
        .ok_or(RpcError::Invalid)
}

fn watchdog_id(id: &str) -> Option<&str> {
    let id = id.strip_prefix("chatgpt::").unwrap_or(id);
    (!id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')).then_some(id)
}

#[test]
fn watchdog_accepts_only_exact_chatgpt_conversation_ids() {
    assert_eq!(watchdog_id("chatgpt::abc-123"), Some("abc-123"));
    assert_eq!(watchdog_id("abc-123"), Some("abc-123"));
    for bad in ["zai::abc", "draft%3Aabc", "abc/def", "", "abc?x"] {
        assert_eq!(watchdog_id(bad), None);
    }
}

fn native_id<'a>(params: &'a Value, key: &str) -> Result<&'a str, RpcError> {
    params[key]
        .as_str()
        .filter(|s| super::valid_label(s) && s.trim() == *s)
        .ok_or(RpcError::Invalid)
}

fn send_options(
    provider: Provider,
    options: &Value,
) -> Result<(&str, &str, Vec<BrowserAttachment>), RpcError> {
    let options = options.as_object().ok_or(RpcError::Invalid)?;
    if options.keys().any(|key| {
        !matches!(
            key.as_str(),
            "message" | "attachments" | "inputId" | "queue" | "activeTurnOnly" | "steer" | "start"
        )
    }) || ["activeTurnOnly", "start", "steer"].iter().any(|key| {
        options
            .get(*key)
            .is_some_and(|v| v.as_bool() != Some(false))
    }) || options
        .get("queue")
        .is_some_and(|v| v.as_bool() != Some(true))
    {
        return Err(RpcError::Invalid);
    }
    let files = options
        .get("attachments")
        .map(Vec::<BrowserAttachment>::deserialize)
        .transpose()
        .map_err(|_| RpcError::Invalid)?
        .unwrap_or_default();
    validate_attachments(&files).map_err(|_| RpcError::Invalid)?;
    let text = options
        .get("message")
        .and_then(Value::as_str)
        .filter(|s| {
            s.len() <= 16_000
                && match provider {
                    Provider::Zai => crate::domain::attachment::has_browser_caption(s),
                    Provider::ChatGpt | Provider::DeepSeek => {
                        !files.is_empty() || !s.trim().is_empty()
                    }
                }
        })
        .ok_or(RpcError::Invalid)?;
    let input = options
        .get("inputId")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control))
        .ok_or(RpcError::Invalid)?;
    Ok((text, input, files))
}

struct Runner {
    config: Config,
    initialized: bool,
    ready: bool,
    sessions: Option<Sessions>,
}

impl Runner {
    async fn dispatch(&mut self, method: &str, params: &Value) -> Result<Value, RpcError> {
        let config = &self.config;
        if method == "initialize" {
            if self.initialized
                || params["ahapVersion"] != "0.1"
                || params["harness"] != config.provider.name()
            {
                return Err(RpcError::Protocol);
            }
            self.initialized = true;
            return Ok(capabilities(config));
        }
        if !self.initialized {
            return Err(RpcError::Protocol);
        }
        if method == "shutdown" {
            if let Some(sessions) = &mut self.sessions {
                sessions.prepare_close().await?;
            }
            return Ok(Value::Null);
        }
        if !methods::available(config.provider, config.bezbrowser.is_some()).contains(&method) {
            return Err(RpcError::Unsupported);
        }
        if method == "init" {
            if self.ready {
                return Err(RpcError::Protocol);
            }
            if config.provider != Provider::ChatGpt || config.bezbrowser.is_none() {
                self.sessions = Some(Sessions::open(config).await?);
            }
            self.ready = true;
            return Ok(Value::Null);
        }
        if !self.ready { return Err(RpcError::Protocol); }
        if method == "watchdogObserve" {
            let id = watchdog_id(session_id(params)?).ok_or(RpcError::Invalid)?;
            let mcp = config.bezbrowser.clone().ok_or(RpcError::Unsupported)?;
            let browser = config.browser_id.as_deref().ok_or(RpcError::Unavailable)?;
            let mut reader = crate::adapters::chatgpt::passive::observe_cached(
                mcp, config.identity.clone(), browser, id, &config.scope,
            ).await.map_err(|_| RpcError::Unavailable)?.ok_or(RpcError::Missing)?;
            let snapshot = reader.read_cached_conversation().await;
            let activity = reader.read_cached_activity().await;
            reader.close().await;
            let snapshot = snapshot.map_err(|_| RpcError::Unavailable)?;
            let activity = activity.map_err(|_| RpcError::Unavailable)?;
            let status = match activity {
                super::BrowserActivity::Busy => "running",
                super::BrowserActivity::Idle => "idle",
                super::BrowserActivity::Unknown => "unknown",
            };
            let last = snapshot.messages.iter().rev().find(|message| message.role == crate::adapters::chatgpt::Role::Assistant);
            return Ok(json!({"id":session_id(params)?,"status":status,"assistant":last.map(|message| &message.text),"messages":snapshot.messages,"omitted":snapshot.omitted}));
        }
        if method == "listSessions" {
                let options = params.get("options");
                if options.is_some_and(|v| !v.is_object()) {
                    return Err(RpcError::Invalid);
                }
                if let Some(cwd) = options.and_then(|o| o.get("cwd")) {
                    let path = Path::new(cwd.as_str().ok_or(RpcError::Invalid)?);
                    if !path.is_absolute() {
                        return Err(RpcError::Invalid);
                    }
                    if path != config.cwd {
                        return Ok(json!([]));
                    }
                }
                let limit = limit(options.and_then(|v| v.get("limit")), 100, 100)?;
                if self.sessions.is_none() {
                    match Sessions::open_read_only(config).await {
                        Ok(sessions) => self.sessions = Some(sessions),
                        Err(RpcError::Unavailable | RpcError::Missing) => return Sessions::listing(config, limit, Vec::new()),
                        Err(error) => return Err(error),
                    }
                }
                return self.sessions.as_mut().ok_or(RpcError::Protocol)?.list(config, limit).await;
        }
        if self.sessions.is_none() && method != "createSession" {
            self.sessions = Some(match Sessions::for_request(config, session_id(params)?, method == "sendMessage").await {
                Err(RpcError::Missing) if method == "getSession" => return Ok(Value::Null),
                Err(RpcError::Missing | RpcError::Unavailable | RpcError::Identity) if method == "sendMessage" => return methods::cold_refusal(config.provider, params),
                result => result?,
            });
        }
        if method == "createSession" {
            let options = &params["options"];
            let title = options["name"].as_str().filter(|s| !s.trim().is_empty()).ok_or(RpcError::Invalid)?;
            if !options["cwd"].as_str().is_some_and(|s| Path::new(s).is_absolute()) {
                return Err(RpcError::Invalid);
            }
            if self.sessions.is_none() { self.sessions = Some(Sessions::open(config).await?); }
            return self.sessions.as_mut().ok_or(RpcError::Protocol)?.create(config, title).await;
        }
        let sessions = self.sessions.as_mut().ok_or(RpcError::Protocol)?;
        match method {
            "archiveSession" => sessions.archive(config, session_id(params)?).await,
            "getSession" => match sessions.get(config, session_id(params)?).await {
                Err(RpcError::Missing) => Ok(Value::Null),
                result => result,
            },
            "getSessionMessages" => {
                let include_observation = match params.get("includeIndexObservation") {
                    None => false,
                    Some(value) => value.as_bool().ok_or(RpcError::Invalid)?,
                };
                if params
                    .get("limit")
                    .and_then(Value::as_u64)
                    .is_some_and(|n| n > 200)
                {
                    return Err(RpcError::Invalid);
                }
                let size = limit(params.get("limit"), 100, 200)?;
                if let Some(key) = params.get("recoverInputId") {
                    let key = key
                        .as_str()
                        .filter(|s| !s.is_empty() && s.len() <= 4096)
                        .ok_or(RpcError::Invalid)?;
                    let id = session_id(params)?;
                    let messages = match config.provider {
                        Provider::Zai => sessions.zai_receipt_messages(config, id, key, size).await,
                        Provider::DeepSeek => Ok(json!([])),
                        Provider::ChatGpt => {
                            sessions.chatgpt_receipt_messages(config, id, key).await
                        }
                    }?;
                    return message_response(messages, include_observation);
                }
                let messages = sessions.messages(config, session_id(params)?, size).await?;
                message_response(messages, include_observation)
            }
            "getRecoveryBoundary" => {
                sessions
                    .recovery_boundary(config, session_id(params)?)
                    .await
            }
            "cancelTurn" => {
                let id = session_id(params)?;
                let input = native_id(params, "inputMessageId")?;
                let cancelled = sessions.cancel(config, id, input).await?;
                Ok(json!({"sessionId":id,"inputMessageId":input,"cancelled":cancelled}))
            }
            "getMessageAttachment" => {
                let id = session_id(params)?;
                let message = native_id(params, "messageId")?;
                let file = native_id(params, "attachmentId")?;
                let data = sessions.attachment(config, id, message, file).await?;
                data.validate().map_err(|_| RpcError::Unavailable)?;
                Ok(
                    json!({"sessionId":id,"messageId":message,"attachmentId":file,
                    "name":data.name,"mime_type":data.mime_type,"data_base64":data.data_base64}),
                )
            }
            "sendMessage" => {
                let id = session_id(params)?;
                let (text, key, files) = send_options(config.provider, &params["options"])?;
                let recovery = params
                    .get("expectedRecovery")
                    .map(|value| RecoveryInput::deserialize(value).map_err(|_| RpcError::Invalid))
                    .transpose()?;
                if recovery
                    .as_ref()
                    .is_some_and(|input| !input.valid() || !files.is_empty())
                {
                    return Err(RpcError::Invalid);
                }
                let mut result =
                    json!({"inputId":key,"sessionId":id,"harness":config.provider.name()});
                let admission = match sessions
                    .send(config, id, key, text, &files, recovery.as_ref())
                    .await
                {
                    Ok(native) => {
                        result["nativeInputMessageId"] = Value::String(native);
                        result["ok"] = Value::Bool(true);
                        result["admitted"] = Value::Bool(true);
                        "accepted"
                    }
                    Err(error @ (BrowserSubmitError::BeforeSend | BrowserSubmitError::Refused(_))) => {
                        result["reason"] = json!(error.refusal_reason());
                        result["ok"] = Value::Bool(false);
                        result["notSubmitted"] = Value::Bool(true);
                        "not_submitted"
                    }
                    Err(BrowserSubmitError::Unknown) => {
                        result["ok"] = Value::Bool(false);
                        result["admissionUnknown"] = Value::Bool(true);
                        result["retryable"] = Value::Bool(false);
                        "unknown"
                    }
                };
                result["admission"] = json!(admission);
                Ok(result)
            }
            _ => Err(RpcError::Unsupported),
        }
    }
}

fn request(value: &Value) -> Result<(&Value, &str, &Value), RpcError> {
    let id = &value["id"];
    if value["jsonrpc"] != "2.0"
        || !(id.is_number() || id.as_str().is_some_and(|s| s.len() <= 512))
        || value.get("params").is_some_and(|p| !p.is_object())
    {
        return Err(RpcError::Protocol);
    }
    Ok((
        id,
        value["method"].as_str().ok_or(RpcError::Protocol)?,
        &value["params"],
    ))
}

async fn write_response(
    output: &mut (impl AsyncWrite + Unpin),
    id: &Value,
    response: Value,
) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(&response)?;
    if bytes.len() >= MAX_FRAME {
        bytes = serde_json::to_vec(&RpcError::TooLarge.frame(id))?;
    }
    bytes.push(b'\n');
    output.write_all(&bytes).await?;
    output.flush().await
}

pub(super) async fn serve(
    config: Config,
    mut input: impl AsyncBufRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    let mut runner = Runner {
        config,
        initialized: false,
        ready: false,
        sessions: None,
    };
    let mut line = Vec::new();
    let transport = async {
        loop {
            line.clear();
            let size = (&mut input)
                .take(MAX_FRAME as u64 + 1)
                .read_until(b'\n', &mut line)
                .await?;
            if size == 0 {
                break;
            }
            if size > MAX_FRAME || !line.ends_with(b"\n") {
                if !line.ends_with(b"\n") {
                    loop {
                        let buffered = input.fill_buf().await?;
                        if buffered.is_empty() {
                            break;
                        }
                        if let Some(end) = buffered.iter().position(|byte| *byte == b'\n') {
                            input.consume(end + 1);
                            break;
                        }
                        let size = buffered.len();
                        input.consume(size);
                    }
                }
                write_response(
                    &mut output,
                    &Value::Null,
                    RpcError::TooLarge.frame(&Value::Null),
                )
                .await?;
                continue;
            }
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let parsed: Value = match serde_json::from_slice(&line) {
                Ok(req) => req,
                Err(_) => {
                    write_response(
                        &mut output,
                        &Value::Null,
                        RpcError::Parse.frame(&Value::Null),
                    )
                    .await?;
                    continue;
                }
            };
            let (id, method, params) = match request(&parsed) {
                Ok(request) => request,
                Err(e) => {
                    write_response(&mut output, &Value::Null, e.frame(&Value::Null)).await?;
                    continue;
                }
            };
            let result = runner.dispatch(method, params).await;
            let shutdown = method == "shutdown" && result.is_ok();
            let response = match result {
                Ok(value) => {
                    let mut frame = json!({"jsonrpc":"2.0","id":id});
                    frame["result"] = value;
                    frame
                }
                Err(error) => error.frame(id),
            };
            write_response(&mut output, id, response).await?;
            if shutdown {
                break;
            }
        }
        Ok::<(), io::Error>(())
    }
    .await;
    // Transport errors also reconcile the owned task before this scope ends.
    if let Some(sessions) = &mut runner.sessions {
        sessions.prepare_close().await.map_err(|_| {
            io::Error::other("answer-ready cleanup unconfirmed; owned target was not released")
        })?;
    }
    if let Some(sessions) = runner.sessions.take() {
        sessions.close().await;
    }
    transport
}

#[cfg(test)]
mod tests {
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
                    self.calls.lock().unwrap().push(tool.to_owned());
                    let value = match tool {
                        "browser_tabs" if args["action"] == "create" => json!({"tab":{"tabId":1},"lease":{"leaseId":"lease-1"}}),
                        "browser_tabs" | "browser_tab_release" => if args["action"] == "list" { json!({"tabs":[],"leases":[]}) } else { Value::Null },
                        "browser_tab_claim" => json!({"lease":{"leaseId":"lease-1"}}),
                        "browser_status" => json!({"browsers":[{"browserId":"fixture","userScripts":"available"}]}),
                        "browser_script_save" => json!({}),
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

    fn config(provider: Provider) -> Config {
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
}
