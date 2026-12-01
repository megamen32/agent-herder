use super::stdio::Rpc;
use herder::{
    application::scoped_stop::mcp_read::ScopedMessageReader,
    domain::address::{InstanceRef, SessionAddress},
};
use serde_json::{Value, json};
use std::{process::Command, time::Duration};
pub struct HermesReader {
    instance: InstanceRef,
    rpc: Rpc,
}
impl HermesReader {
    pub fn open(instance: InstanceRef, command: Command, timeout: Duration) -> Result<Self, ()> {
        let mut rpc = Rpc::open(command, timeout)?;
        rpc.request("initialize",json!({"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"agent-herder","version":"0.1.0"}}),|_|{})?;
        rpc.notify("notifications/initialized", json!({}))?;
        let mut reader = Self { instance, rpc };
        reader.list()?;
        Ok(reader)
    }
    fn tool(&mut self, name: &str, args: Value) -> Result<Value, ()> {
        let data = self
            .rpc
            .request("tools/call", json!({"name":name,"arguments":args}), |_| {})?;
        if data["isError"] == true {
            return Err(());
        }
        let rendered = data["content"]
            .as_array()
            .and_then(|parts| parts.iter().find(|part| part["type"] == "text"))
            .and_then(|part| part["text"].as_str());
        let result: Value = match rendered {
            Some(text) => serde_json::from_str(text).map_err(|_| ())?,
            None => data.get("structuredContent").cloned().ok_or(())?,
        };
        if result.get("error").is_some_and(|e| !e.is_null()) {
            return Err(());
        }
        Ok(result)
    }
    pub fn list(&mut self) -> Result<Value, ()> {
        self.tool("conversations_list", json!({"limit":200}))
    }
}
impl ScopedMessageReader for HermesReader {
    fn read_messages(&mut self, address: &SessionAddress) -> Result<Value, ()> {
        if address.instance != self.instance || address.native_session_id.is_empty() {
            return Err(());
        }
        let data = self.tool(
            "messages_read",
            json!({"session_key":address.native_session_id,"limit":200}),
        )?;
        if data["session_key"] != address.native_session_id {
            return Err(());
        }
        let messages:Vec<_>=data["messages"].as_array().ok_or(())?.iter().enumerate().map(|(i,m)|{
            let id=match &m["id"]{Value::Number(n)=>n.to_string(),Value::String(s)=>s.clone(),_=>format!("{}:{i}",address.native_session_id)};
            json!({"id":id,"role":m["role"].as_str().unwrap_or("system"),"timestamp":m["timestamp"],"text":m["content"].as_str().unwrap_or("")})
        }).collect();
        Ok(
            json!({"messages":messages,"next_cursor":null,"backwards_cursor":null,"source":"observed-gateway-messages","complete":false}),
        )
    }
}
