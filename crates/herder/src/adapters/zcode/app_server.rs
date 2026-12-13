use std::{path::Path, process::Stdio, time::Duration};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout},
    time::timeout,
};

const HEADER_SIZE: usize = 13;
const REGULAR_MESSAGE_TYPE: u8 = 1;
const RESPONSE_MESSAGE_TYPE: u64 = 201;
const ERROR_MESSAGE_TYPE: u64 = 202;
const CANCELED_MESSAGE_TYPE: u64 = 203;
const IO_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelloAck {
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitializeResult {
    pub available: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DecodedFrame {
    pub header: Vec<Value>,
    pub payload: Value,
}

#[derive(Debug)]
pub struct ZcodeAppServer {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
    initialized_workspace: Option<String>,
}

impl ZcodeAppServer {
    pub async fn spawn(command: impl AsRef<Path>, args: &[String]) -> Result<Self, String> {
        let mut child = tokio::process::Command::new(command.as_ref())
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("spawn ZCode app-server: {error}"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "ZCode app-server stdin unavailable".to_owned())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "ZCode app-server stdout unavailable".to_owned())?;
        let mut client = Self {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
            initialized_workspace: None,
        };
        let mut hello = Vec::new();
        timeout(IO_TIMEOUT, client.stdout.read_until(b'\n', &mut hello))
            .await
            .map_err(|_| "ZCode app-server hello timed out".to_owned())?
            .map_err(|error| error.to_string())?;
        let hello: Value = serde_json::from_slice(hello.trim_ascii())
            .map_err(|_| "invalid ZCode app-server hello".to_owned())?;
        if hello.get("type").and_then(Value::as_str) != Some("zcode-hello") {
            return Err("unexpected ZCode app-server hello".into());
        }
        let ack = json!({
            "type": "zcode-hello-ack",
            "version": "agent-herder",
            "clientId": format!("agent-herder-{}", std::process::id()),
        });
        client
            .stdin
            .write_all(format!("{ack}\n").as_bytes())
            .await
            .map_err(|error| error.to_string())?;
        client
            .stdin
            .flush()
            .await
            .map_err(|error| error.to_string())?;
        Ok(client)
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let request = encode_request(id, "zcode-agent", method, params)?;
        self.stdin
            .write_all(&request)
            .await
            .map_err(|e| e.to_string())?;
        self.stdin.flush().await.map_err(|e| e.to_string())?;
        loop {
            let response = self.read_frame().await?;
            let response_type = response.header.first().and_then(Value::as_u64);
            if response.header.get(1).and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if response_type == Some(ERROR_MESSAGE_TYPE)
                || response_type == Some(CANCELED_MESSAGE_TYPE)
            {
                return Err(format!("ZCode RPC rejected: {}", response.payload));
            }
            if response_type == Some(RESPONSE_MESSAGE_TYPE) {
                return Ok(response.payload);
            }
        }
    }

    async fn read_frame(&mut self) -> Result<DecodedFrame, String> {
        let mut header = vec![0; HEADER_SIZE];
        timeout(IO_TIMEOUT, self.stdout.read_exact(&mut header))
            .await
            .map_err(|_| "ZCode binary response timed out".to_owned())?
            .map_err(|error| error.to_string())?;
        let length = u32::from_be_bytes(
            header[9..13]
                .try_into()
                .map_err(|_| "invalid frame length")?,
        ) as usize;
        let mut frame = header;
        frame.resize(HEADER_SIZE + length, 0);
        timeout(
            IO_TIMEOUT,
            self.stdout.read_exact(&mut frame[HEADER_SIZE..]),
        )
        .await
        .map_err(|_| "ZCode binary response timed out".to_owned())?
        .map_err(|error| error.to_string())?;
        decode_frame(&frame)
    }

    pub async fn initialize(&mut self, workspace: &str) -> Result<InitializeResult, String> {
        let workspace_ref = json!({
            "workspacePath": workspace,
            "workspaceIdentity": workspace,
            "workspaceKey": workspace,
        });
        let value = self.call("initialize", json!([workspace_ref])).await?;
        self.initialized_workspace = Some(workspace.to_owned());
        Ok(InitializeResult {
            available: value
                .get("available")
                .and_then(Value::as_bool)
                .ok_or_else(|| "ZCode initialize returned no availability".to_owned())?,
            reason: value
                .get("reason")
                .and_then(Value::as_str)
                .map(str::to_owned),
        })
    }

    pub async fn list_sessions(&mut self) -> Result<Vec<Value>, String> {
        let workspace = self
            .initialized_workspace
            .as_deref()
            .ok_or_else(|| "ZCode listSessions called before initialize".to_owned())?;
        let workspace_ref = json!({
            "workspacePath": workspace,
            "workspaceIdentity": workspace,
            "workspaceKey": workspace,
        });
        let value = self
            .call(
                "listSessions",
                json!([{
                    "workspacePath": workspace_ref["workspacePath"],
                    "workspaceIdentity": workspace_ref["workspaceIdentity"],
                    "workspaceKey": workspace_ref["workspaceKey"],
                    "includeArchived": false,
                    "limit": 200,
                }]),
            )
            .await?;
        value
            .as_array()
            .cloned()
            .or_else(|| value.get("sessions").and_then(Value::as_array).cloned())
            .ok_or_else(|| "ZCode listSessions returned a non-list".into())
    }
}

impl Drop for ZcodeAppServer {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

pub fn decode_hello_ack(bytes: &[u8]) -> Result<HelloAck, String> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| "invalid hello ack".to_owned())?;
    if value.get("type").and_then(Value::as_str) != Some("zcode-hello-ack") {
        return Err("unexpected hello ack".into());
    }
    Ok(HelloAck {
        version: value
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
    })
}

pub fn encode_request(
    id: u64,
    channel: &str,
    method: &str,
    args: Value,
) -> Result<Vec<u8>, String> {
    encode_frame(&json!([100, id, channel, method]), &args)
}

fn encode_frame(header: &Value, payload: &Value) -> Result<Vec<u8>, String> {
    let body = [encode_value(header)?, encode_value(payload)?].concat();
    let length = u32::try_from(body.len()).map_err(|_| "ZCode frame too large".to_owned())?;
    let mut frame = vec![0; HEADER_SIZE];
    frame[0] = 1;
    frame[9..13].copy_from_slice(&length.to_be_bytes());
    frame.extend(body);
    Ok(frame)
}

fn encode_value(value: &Value) -> Result<Vec<u8>, String> {
    match value {
        Value::Null => Ok(vec![0]),
        Value::String(value) => {
            let mut out = vec![1];
            encode_varint(value.len() as u64, &mut out);
            out.extend(value.as_bytes());
            Ok(out)
        }
        Value::Array(values) => {
            let mut out = vec![4];
            encode_varint(values.len() as u64, &mut out);
            for value in values {
                out.extend(encode_value(value)?);
            }
            Ok(out)
        }
        Value::Number(number) if number.as_u64().is_some() => {
            let mut out = vec![6];
            encode_varint(number.as_u64().unwrap_or_default(), &mut out);
            Ok(out)
        }
        _ => {
            let bytes = serde_json::to_vec(value).map_err(|e| e.to_string())?;
            let mut out = vec![5];
            encode_varint(bytes.len() as u64, &mut out);
            out.extend(bytes);
            Ok(out)
        }
    }
}

fn encode_varint(mut value: u64, out: &mut Vec<u8>) {
    while value >= 0x80 {
        out.push((value as u8 & 0x7f) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

pub fn decode_frame(frame: &[u8]) -> Result<DecodedFrame, String> {
    if frame.len() < HEADER_SIZE || frame[0] != REGULAR_MESSAGE_TYPE {
        return Err("invalid ZCode frame".into());
    }
    let length = u32::from_be_bytes(
        frame[9..13]
            .try_into()
            .map_err(|_| "invalid frame length")?,
    ) as usize;
    if frame.len() != HEADER_SIZE + length {
        return Err("truncated ZCode frame".into());
    }
    let mut offset = HEADER_SIZE;
    let header = decode_value(frame, &mut offset)?
        .as_array()
        .cloned()
        .ok_or_else(|| "invalid ZCode frame header".to_owned())?;
    let payload = decode_value(frame, &mut offset)?;
    if offset != frame.len() {
        return Err("trailing ZCode frame data".into());
    }
    Ok(DecodedFrame { header, payload })
}

fn decode_value(data: &[u8], offset: &mut usize) -> Result<Value, String> {
    let kind = *data
        .get(*offset)
        .ok_or_else(|| "truncated ZCode value".to_owned())?;
    *offset += 1;
    match kind {
        0 => Ok(Value::Null),
        1 => {
            let n = decode_varint(data, offset)? as usize;
            let end = offset.checked_add(n).ok_or("value overflow")?;
            let bytes = data.get(*offset..end).ok_or("truncated string")?;
            *offset = end;
            String::from_utf8(bytes.to_vec())
                .map(Value::String)
                .map_err(|_| "invalid UTF-8".into())
        }
        4 => {
            let n = decode_varint(data, offset)?;
            if n > 4096 {
                return Err("array too large".into());
            };
            let mut values = Vec::with_capacity(n as usize);
            for _ in 0..n {
                values.push(decode_value(data, offset)?);
            }
            Ok(Value::Array(values))
        }
        5 => {
            let n = decode_varint(data, offset)? as usize;
            let end = offset.checked_add(n).ok_or("value overflow")?;
            let bytes = data.get(*offset..end).ok_or("truncated JSON")?;
            *offset = end;
            serde_json::from_slice(bytes).map_err(|_| "invalid JSON value".into())
        }
        6 => Ok(Value::from(decode_varint(data, offset)?)),
        _ => Err("unknown ZCode value type".into()),
    }
}

fn decode_varint(data: &[u8], offset: &mut usize) -> Result<u64, String> {
    let mut value = 0;
    let mut shift = 0;
    loop {
        let byte = *data.get(*offset).ok_or("truncated varint")?;
        *offset += 1;
        if shift == 63 && byte > 1 {
            return Err("varint overflow".into());
        }
        value |= u64::from(byte & 0x7f)
            .checked_shl(shift)
            .ok_or("varint overflow")?;
        if byte & 0x80 == 0 {
            return Ok(value);
        };
        shift += 7;
        if shift >= 64 {
            return Err("varint overflow".into());
        }
    }
}

#[cfg(test)]
mod frame_varint_tests {
    use super::decode_varint;

    #[test]
    fn rejects_values_larger_than_u64() {
        let mut offset = 0;
        assert!(
            decode_varint(
                &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x02],
                &mut offset
            )
            .is_err()
        );
        let mut offset = 0;
        assert_eq!(
            decode_varint(
                &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01],
                &mut offset
            ),
            Ok(u64::MAX)
        );
    }
}
