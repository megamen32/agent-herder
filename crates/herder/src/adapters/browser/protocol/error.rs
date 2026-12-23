//! The JSON-RPC error of the native browser adapter and how it frames itself.

use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::adapters::browser) enum RpcError {
    Invalid,
    Protocol,
    Unsupported,
    Identity,
    Missing,
    RateLimited(Option<u64>),
    /// Our own pause of a read (not a provider answer): the code that names it and the wait in ms.
    Paused(&'static str, u64),
    Unavailable,
    TabLimit([u32; 8]),
    /// Fail open at the tab cap: the owner decides instead of a refusal.
    TabAsk,
    TooLarge,
    Parse,
}
impl RpcError {
    pub(super) fn frame(self, id: &Value) -> Value {
        let (code, message) = match self {
            Self::Parse => (-32700, "invalid JSON"),
            Self::Protocol => (-32600, "invalid request or adapter initialization sequence"),
            Self::Unsupported => (-32601, "method is not supported by this browser adapter"),
            Self::Invalid => (-32602, "invalid browser adapter parameters"),
            Self::Identity | Self::Missing | Self::RateLimited(_) | Self::Paused(..) => return super::methods::read_error(self, id),
            Self::Unavailable => (-32000, "scoped browser operation unavailable"),
            Self::TabLimit(ids) => return json!({"jsonrpc":"2.0","id":id,"error":crate::adapters::ahap::tab_limit::error(&ids[..ids.partition_point(|id| *id != 0)])}),
            Self::TabAsk => return json!({"jsonrpc":"2.0","id":id,"error":crate::adapters::ahap::tab_limit::ask(&Value::Null)}),
            Self::TooLarge => (-32001, "AHAP frame exceeds 4 MiB"),
        };
        json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
    }
}

impl super::Runner {
    /// Everything the owner needs to decide at the tab cap.
    pub(super) async fn tab_ask(&self, id: &Value) -> Value {
        json!({"jsonrpc":"2.0","id":id,"error":crate::adapters::ahap::tab_limit::ask(&crate::adapters::browser::tab_room::ask_details(&self.config).await)})
    }
}
