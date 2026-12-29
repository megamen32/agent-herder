//! Parent callbacks sent to their exact claude.ai cloud session through the
//! noninteractive Claude CLI. A configured browser route is only a fallback
//! for that exact session.
//!
//! The module is split the functional way: everything that decides *what* to
//! do (route lookup, tab choice, composer state, the key sequence, response
//! parsing) is a pure function over immutable values and is tested directly.
//! The only effect is [`BrowserMcp::call`], one MCP `tools/call`; the HTTP
//! implementation sits at the edge and reads its bearer token from a file at
//! call time, so the token never enters configuration values or logs.
//!
//! Configuration is a JSON file named by `HERDER_BROWSER_CHAT_CONFIG`:
//!
//! ```json
//! {
//!   "endpoint": "https://bezbrowser.example/mcp",
//!   "token_file": "/home/herder/.config/herder/bezbrowser.token",
//!   "stdio_command": null,
//!   "routes": {
//!     "telegram": {
//!       "project": true,
//!       "browser_id": "8aff552f-…",
//!       "url_prefix": "https://claude.ai/code/project/chan_01…",
//!       "composer": "project"
//!     }
//!   }
//! }
//! ```
//!
//! On the browser's own host `stdio_command` can replace `endpoint` and
//! `token_file`: it runs bezbrowser's stdio client (for example
//! `["node", ".../cli.mjs", "stdio", "--config", ".../server.json"]`), which
//! authenticates itself, so Herder holds no browser credential at all.
//!
//! A route key may be an exact claude.ai cloud session or a stable project
//! name. For a project route, Herder discovers an open project tab whose URL
//! contains the exact calling session ID and caches that session-to-project
//! binding beside its dedicated tab state. Browser fallback only accepts an
//! exact route or that validated binding. A legacy `"*"` route is ignored.
use super::claude_web_parent::{ClaudeCliCloudSessionSender, ClaudeWebParent, CloudSessionSender};
use super::completion::ParentSinkError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::Duration,
};

#[path = "browser_chat_parent/types.rs"]
mod types;
#[path = "browser_chat_parent/route_decide.rs"]
mod route_decide;
#[path = "browser_chat_parent/tabs_decide.rs"]
mod tabs_decide;
#[path = "browser_chat_parent/wire.rs"]
mod wire;
#[path = "browser_chat_parent/open_flow_decide.rs"]
mod open_flow_decide;
#[path = "browser_chat_parent/open_flow.rs"]
mod open_flow;
#[path = "browser_chat_parent/transports.rs"]
mod transports;
#[path = "browser_chat_parent/sender.rs"]
mod sender;
#[path = "browser_chat_parent/tab_memory.rs"]
mod tab_memory;
#[path = "browser_chat_parent/route_memory.rs"]
mod route_memory;
#[path = "browser_chat_parent/cloud_callback.rs"]
mod cloud_callback;
pub use types::*;
pub use route_decide::*;
pub use open_flow_decide::*;
pub use tabs_decide::*;
pub use wire::*;
pub use open_flow::*;
pub use transports::*;
pub use sender::*;
pub use tab_memory::*;
use route_memory::*;
pub use cloud_callback::*;

#[cfg(test)]
#[path = "browser_chat_parent/tests.rs"]
mod tests;
