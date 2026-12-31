//! Binding of the AHAP interface to ordinary MCP tools. No transport I/O.
use super::{by_name, error_code, MethodSpec};
use serde_json::{json, Value};

pub const VERSION: &str = "2026-07-28";
pub const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
pub const CAPABILITIES_KEY: &str = "io.modelcontextprotocol/clientCapabilities";
pub const WIRE_ENV: &str = "AHAP_WIRE";
pub const DESCRIBE: &str = "ahap_describe";
const ERROR_KEY: &str = "com.github.megamen32.agent-herder/ahapError";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wire {
    Legacy,
    Mcp,
}

impl Wire {
    pub fn from_setting(setting: Option<&str>) -> Option<Self> {
        match setting {
            None | Some("legacy") => Some(Self::Legacy),
            Some("mcp") => Some(Self::Mcp),
            _ => None,
        }
    }

    pub fn request(self, id: u64, method: &str, params: &Value) -> Option<Value> {
        let (method, params) = match self {
            Self::Legacy => (method, params.clone()),
            Self::Mcp => (
                "tools/call",
                json!({"name":if method == "initialize" { DESCRIBE } else { by_name(method)?.tool },
                    "arguments":params, "_meta":{(VERSION_KEY):VERSION,(CAPABILITIES_KEY):{}}}),
            ),
        };
        Some(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
    }

    /// Recover AHAP receipts before the existing retry and admission decisions.
    /// An uninterpretable MCP tool result is not proof of non-admission.
    pub fn reply(self, mut frame: Value) -> Option<Value> {
        let id = frame.get("id")?.clone();
        if self == Self::Legacy {
            return Some(frame);
        }
        if frame.get("error").is_some() {
            if frame.get("result").is_some() {
                return None;
            }
            // MCP protocol error data belongs to MCP, not AHAP admission.
            frame.get_mut("error")?.as_object_mut()?.remove("data");
            return Some(frame);
        }
        let result = frame.get_mut("result")?;
        if result["resultType"] != "complete" || !result["content"].is_array() {
            return None;
        }
        match result.get("isError") {
            Some(Value::Bool(true)) => {
                let error = result.get_mut("_meta")?.get_mut(ERROR_KEY)?.take();
                // Only an AHAP tool execution error may supply admission evidence.
                if error["code"] != error_code::ADAPTER
                    && error["code"] != error_code::FRAME_TOO_LARGE
                    && error["code"] != error_code::INVALID_PARAMS
                    && error["code"] != error_code::INTERNAL
                    && error["code"] != error_code::INVALID_REQUEST
                {
                    return None;
                }
                Some(json!({"jsonrpc":"2.0","id":id,"error":error}))
            }
            None | Some(Value::Bool(false)) => {
                let value = result.get_mut("structuredContent")?.take();
                Some(json!({"jsonrpc":"2.0","id":id,"result":value}))
            }
            _ => None,
        }
    }
}

pub fn tool(spec: &MethodSpec) -> Value {
    json!({"name":spec.tool,"description":format!("AHAP {}",spec.name),
        "inputSchema":spec.params_schema(),"outputSchema":spec.result_schema()})
}

pub fn describe_tool() -> Value {
    json!({"name":DESCRIBE,"description":"Identify the harness and AHAP capabilities of this server",
        "inputSchema":super::schema::<super::InitializeParams>(),"outputSchema":super::schema::<super::InitializeResult>()})
}

pub fn complete(value: Value) -> Value {
    // Don't duplicate potentially multi-MiB history in a text block. MCP structured
    // content supports every JSON type, including null, in the current revision.
    json!({"resultType":"complete","content":[],"structuredContent":value})
}

pub fn execution_error(error: Value) -> Value {
    json!({"resultType":"complete","isError":true,
        "content":[{"type":"text","text":error["message"]}],
        "_meta":{(ERROR_KEY):error}})
}

#[cfg(test)]
mod tests;
