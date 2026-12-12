use super::{
    BrowserAttachment, BrowserSubmitError, Config, Provider, RecoveryInput, sessions::Sessions,
    validate_attachments,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{io, path::Path};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const MAX_FRAME: usize = 4 * 1024 * 1024;
const METHODS: [&str; 9] = [
    "init",
    "listSessions",
    "getSession",
    "getSessionMessages",
    "getRecoveryBoundary",
    "createSession",
    "sendMessage",
    "cancelTurn",
    "getMessageAttachment",
];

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
    json!({"harness":provider.name(),"name":match provider { Provider::ChatGpt => "ChatGPT", Provider::DeepSeek => "DeepSeek", Provider::Zai => "Z.ai" },
        "capabilities":{"nativeProtocol":transport,"methods":METHODS,"deliveryModes":["queue"],
        "controlCapabilities":{"cancelTurn":true,"permissionReply":false,"steer":false},
        "browserFeatures":{"projects":false,"modelSwitch":false,"attachments":true,
            "guardedRecovery":provider.supports_guarded_recovery(),
            "attachmentCaptionRequired":provider.requires_attachment_caption(),
            "maxAttachments":crate::domain::attachment::MAX_ATTACHMENTS,"maxAttachmentBytes":super::MAX_ATTACHMENT_BYTES}}})
}

fn limit(value: Option<&Value>, default: usize, cap: usize) -> Result<usize, RpcError> {
    match value {
        None => Ok(default),
        Some(v) => v
            .as_u64()
            .filter(|n| *n > 0)
            .map(|n| n.min(cap as u64) as usize)
            .ok_or(RpcError::Invalid),
    }
}

fn session_id(params: &Value) -> Result<&str, RpcError> {
    params["id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 512)
        .ok_or(RpcError::Invalid)
}

/// Legacy AHAP callers receive the same message array. The owner explicitly
/// opts into a separate evidence envelope used only for indexing.
fn message_response(mut messages: Value, include_observation: bool) -> Result<Value, RpcError> {
    let rows = messages.as_array_mut().ok_or(RpcError::Unavailable)?;
    let mut evidence = Vec::new();
    for row in rows {
        if let Some(row) = row.as_object_mut() {
            let metadata = row.remove("_herder_index");
            if include_observation
                && let (Some(id), Some(metadata)) =
                    (row.get("id").and_then(Value::as_str), metadata)
            {
                evidence.push(json!({"id":id,"metadata":metadata}));
            }
        }
    }
    if include_observation {
        Ok(json!({"messages":messages,"index_observations":evidence}))
    } else {
        Ok(messages)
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
            s.len() <= 8_000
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
            return Ok(Value::Null);
        }
        if !METHODS.contains(&method) {
            return Err(RpcError::Unsupported);
        }
        if method == "init" {
            if self.sessions.is_some() {
                return Err(RpcError::Protocol);
            }
            self.sessions = Some(Sessions::open(config).await?);
            return Ok(Value::Null);
        }
        let sessions = self.sessions.as_mut().ok_or(RpcError::Protocol)?;
        match method {
            "listSessions" => {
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
                sessions.list(config, limit).await
            }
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
            "createSession" => {
                let options = &params["options"];
                let title = options["name"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or(RpcError::Invalid)?;
                if !options["cwd"]
                    .as_str()
                    .is_some_and(|s| Path::new(s).is_absolute())
                {
                    return Err(RpcError::Invalid);
                }
                sessions.create(config, title).await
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
                    Err(BrowserSubmitError::BeforeSend) => {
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
        sessions: None,
    };
    let mut line = Vec::new();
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
    if let Some(sessions) = runner.sessions.take() {
        sessions.close().await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::cdp::CdpTargetIdentity;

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
