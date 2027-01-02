//! The JSON-RPC error of the native browser adapter and how it frames itself.

use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::adapters::browser) enum RpcError {
    Invalid,
    Protocol,
    Compatibility(i32, &'static str),
    Unsupported,
    Identity,
    Missing,
    RateLimited(Option<u64>),
    /// Our own pause of a read (not a provider answer): the code that names it and the wait in ms.
    Paused(&'static str, u64),
    /// The send did not reach the page: the stable code of our own pause and the wait in ms before a retry is useful.
    NotSubmitted(&'static str, u64),
    Unavailable,
    /// The runner is busy with a write and answers a read that needs the tab with this at once.
    Busy,
    TabLimit([u32; 8]),
    /// Fail open at the tab cap: the owner decides instead of a refusal.
    TabAsk,
    TooLarge,
    Parse,
    /// A change of the account that was refused before anything was changed, and why.
    NothingChanged(&'static str),
}
impl RpcError {
    pub(super) fn frame(self, id: &Value) -> Value {
        self.frame_with_cause(id, None)
    }

    /// The frame, with the cause an `Unavailable` call named (`browser::cause`) as `data.error`.
    pub(super) fn frame_with_cause(self, id: &Value, cause: Option<&'static str>) -> Value {
        if let (Self::Unavailable, Some(cause)) = (self, cause) {
            return json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"scoped browser operation unavailable","data":{"error":cause}}});
        }
        if self == Self::Busy {
            return json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"scoped browser operation unavailable","data":{"error":"runner_busy_with_a_write"}}});
        }
        let (code, message) = match self {
            Self::Parse => (-32700, "invalid JSON"),
            Self::Protocol => (-32600, "invalid request or adapter initialization sequence"),
            Self::Compatibility(code, message) => (code, message),
            Self::Unsupported => (-32601, "method is not supported by this browser adapter"),
            Self::Invalid => (-32602, "invalid browser adapter parameters"),
            Self::Identity | Self::Missing | Self::RateLimited(_) | Self::Paused(..) => return super::methods::read_error(self, id),
            Self::Unavailable | Self::Busy => (-32000, "scoped browser operation unavailable"),
            Self::NotSubmitted(code, ms) => return json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,
                "message":format!("message not sent; retry after {ms} ms"),
                "data":{"outcome":"not_submitted","notSubmitted":true,"admitted":false,"reason":code,"retryAfterMs":ms}}}),
            Self::TabLimit(ids) => return json!({"jsonrpc":"2.0","id":id,"error":crate::adapters::ahap::tab_limit::error(&ids[..ids.partition_point(|id| *id != 0)])}),
            Self::TabAsk => return json!({"jsonrpc":"2.0","id":id,"error":crate::adapters::ahap::tab_limit::ask(&Value::Null)}),
            Self::NothingChanged(reason) => return json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"nothing was changed",
                "data":{"outcome":"not_submitted","notSubmitted":true,"admitted":false,"reason":reason}}}),
            Self::TooLarge => (-32001, "AHAP frame exceeds 4 MiB"),
        };
        json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
    }
}

/// The frame of a read refused because a call is in flight: which method it is and for how long, so that the log of the
/// owner can tell a long write from a loop of failing calls (24.12: a flood of 2 s calls looked like a write in flight).
pub(super) fn busy_frame(id: &Value, method: &str, age_ms: u64) -> Value {
    let method: String = method.chars().filter(|c| c.is_ascii_alphanumeric()).take(40).collect();
    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"scoped browser operation unavailable",
        "data":{"error":"runner_busy_with_a_write","busyMethod":method,"busyForMs":age_ms}}})
}

impl super::Runner {
    /// Everything the owner needs to decide at the tab cap.
    pub(super) async fn tab_ask(&self, id: &Value) -> Value {
        json!({"jsonrpc":"2.0","id":id,"error":crate::adapters::ahap::tab_limit::ask(&crate::adapters::browser::tab_room::ask_details(&self.config).await)})
    }
}

#[cfg(test)]
mod cause_tests {
    use super::*;

    #[test]
    fn an_unavailable_call_that_named_its_cause_carries_it_and_a_busy_read_says_so() {
        let id = json!(7);
        let named = RpcError::Unavailable.frame_with_cause(&id, Some("draft_limit"));
        assert_eq!((named["error"]["code"].as_i64(), named["error"]["data"]["error"].as_str()), (Some(-32000), Some("draft_limit")));
        let bare = RpcError::Unavailable.frame_with_cause(&id, None);
        assert!(bare["error"]["data"].is_null(), "no cause named: the frame is what it was");
        assert_eq!(RpcError::Busy.frame(&id)["error"]["data"]["error"], "runner_busy_with_a_write");
        let busy = busy_frame(&id, "getSessionMessages\n; drop", 8_246);
        assert_eq!((busy["error"]["data"]["error"].as_str(), busy["error"]["data"]["busyMethod"].as_str(), busy["error"]["data"]["busyForMs"].as_u64()), (Some("runner_busy_with_a_write"), Some("getSessionMessagesdrop"), Some(8_246)));
        let refused = RpcError::NothingChanged("name_taken").frame(&id);
        assert_eq!(refused["error"]["data"], json!({"outcome":"not_submitted","notSubmitted":true,"admitted":false,"reason":"name_taken"}));
        let paused_send = RpcError::NotSubmitted("deepseek_pace", 12_345).frame(&id);
        assert_eq!(paused_send["error"]["data"], json!({"outcome":"not_submitted","notSubmitted":true,"admitted":false,
            "reason":"deepseek_pace","retryAfterMs":12_345}));
        assert_eq!(paused_send["error"]["message"], "message not sent; retry after 12345 ms");
        // A cause belongs to `Unavailable` only: another error keeps its own frame.
        assert_eq!(RpcError::Missing.frame_with_cause(&id, Some("draft_limit")), RpcError::Missing.frame(&id));
    }
}
