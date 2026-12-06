#![allow(dead_code)]

use super::stdio::Rpc;
use herder::{
    application::scoped_stop::mcp_read::ScopedMessageReader,
    domain::address::{InstanceRef, SessionAddress},
};
use serde_json::{Value, json};
use std::{path::PathBuf, process::Command, time::Duration};
pub struct AcpReader {
    instance: InstanceRef,
    profile: String,
    cwd: PathBuf,
    rpc: Rpc,
    caps: Value,
}
impl AcpReader {
    pub fn open(
        instance: InstanceRef,
        profile: String,
        cwd: PathBuf,
        command: Command,
        timeout: Duration,
    ) -> Result<Self, ()> {
        let mut rpc = Rpc::open(command, timeout)?;
        let init=rpc.request("initialize",json!({"protocolVersion":1,"clientCapabilities":{},"clientInfo":{"name":"agent-herder","version":"0.1.0"}}),|_|{})?;
        if init["protocolVersion"] != 1 {
            return Err(());
        }
        Ok(Self {
            instance,
            profile,
            cwd,
            rpc,
            caps: init["agentCapabilities"].clone(),
        })
    }
    pub fn list(&mut self) -> Result<Value, ()> {
        if !self.caps["sessionCapabilities"]["list"].is_object() {
            return Ok(json!({"code":"unsupported_capability","effect":"none"}));
        }
        self.rpc.request("session/list", json!({}), |_| {})
    }
}
impl ScopedMessageReader for AcpReader {
    fn read_messages(&mut self, address: &SessionAddress) -> Result<Value, ()> {
        if self.instance != address.instance {
            return Err(());
        }
        let id = &address.native_session_id;
        let prefix = format!("acp:{}:", self.profile);
        let native = if id.starts_with("acp:") {
            id.strip_prefix(&prefix).ok_or(())?
        } else {
            id
        };
        if native.is_empty() {
            return Err(());
        }
        if self.caps["loadSession"] != true {
            return Ok(json!({"code":"unsupported_capability","effect":"none"}));
        }
        let mut messages = Vec::new();
        self.rpc.request(
            "session/load",
            json!({"sessionId":native,"cwd":self.cwd,"mcpServers":[]}),
            |frame| {
                let p = &frame["params"];
                if frame["method"] != "session/update" || p["sessionId"] != native {
                    return;
                }
                let u = &p["update"];
                let role = match u["sessionUpdate"].as_str() {
                    Some("user_message_chunk") => "user",
                    Some("agent_message_chunk") => "assistant",
                    _ => return,
                };
                if let Some(text) = u["content"]["text"].as_str() {
                    messages.push(
                        json!({"role":role,"text":text,"id":format!("{native}:{}",messages.len())}),
                    );
                }
            },
        )?;
        Ok(json!({"messages":messages,"next_cursor":null,"backwards_cursor":null}))
    }
}
