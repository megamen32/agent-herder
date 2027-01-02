//! Sessionless MCP calls to a Rust owner endpoint selected by protected configuration.
use reqwest::{
    Client, Url,
    header::{ACCEPT, HeaderMap},
    redirect::Policy,
};
use serde_json::{Value, json};
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

pub struct OwnerHttp {
    endpoint: Url,
    client: Client,
    sequence: AtomicU64,
}

impl OwnerHttp {
    pub fn new(endpoint: Url, headers: HeaderMap) -> Result<Self, &'static str> {
        let client = Client::builder()
            .redirect(Policy::none())
            .default_headers(headers)
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| "fleet_transport_invalid")?;
        Ok(Self {
            endpoint,
            client,
            sequence: AtomicU64::new(1),
        })
    }

    pub async fn call(&self, name: &'static str, args: Value) -> Result<Value, &'static str> {
        let id = self.sequence.fetch_add(1, Ordering::Relaxed);
        let version = "2026-07-28";
        let response=self.client.post(self.endpoint.clone())
            .header(ACCEPT,"application/json, text/event-stream")
            .header("MCP-Protocol-Version",version).header("Mcp-Method","tools/call").header("Mcp-Name",name)
            .json(&json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":args,"_meta":{
                (crate::wire_versions::PEER_META):crate::wire_versions::peer_hello(), "io.modelcontextprotocol/protocolVersion":version,"io.modelcontextprotocol/clientCapabilities":{},
                "io.modelcontextprotocol/clientInfo":{"name":"agent-herder-fleet","version":crate::VERSION}}}}))
            .send().await.map_err(|_|"fleet_owner_unavailable")?;
        if !response.status().is_success() {
            return Err(match response.status().as_u16() {
                401 | 403 => "fleet_permission_denied",
                _ => "fleet_owner_unavailable",
            });
        }
        let value: Value = response
            .json()
            .await
            .map_err(|_| "fleet_invalid_response")?;
        if value["id"] != id || value["jsonrpc"] != "2.0" {
            return Err("fleet_rpc_identity_mismatch");
        }
        if super::is_unknown_tool_response(&value) {
            return Err(super::LEGACY_TOOL_REQUIRED);
        }
        let result = &value["result"];
        if super::is_unknown_tool_response(result) {
            return Err(super::LEGACY_TOOL_REQUIRED);
        }
        if result["isError"] == true {
            return Err(match result["structuredContent"]["code"].as_str() {
                Some("unauthorized" | "permission_denied") => "fleet_permission_denied",
                Some("fleet_update_caller") => "fleet_update_caller",
                Some("fleet_update_peer") => "fleet_update_peer",
                Some("human_stop_active") => "human_stop_active",
                Some("key_conflict" | "idempotency_conflict" | "request_key_conflict") => {
                    "request_key_conflict"
                }
                _ => "fleet_owner_refused",
            });
        }
        result
            .get("structuredContent")
            .cloned()
            .ok_or("fleet_invalid_response")
    }
}
