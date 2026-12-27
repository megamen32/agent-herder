use super::*;
use crate::application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use tokio_tungstenite::{
    accept_async, connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};

#[derive(Default)]
struct FakeMcp {
    calls: Mutex<Vec<(String, Value)>>,
    drop_cdp: AtomicBool,
    fail_claim: bool,
    false_click: bool,
    drop_upload: bool,
    guard_unknown: bool,
    no_literal: bool,
    lease_lost_once: AtomicBool,
    release_errors: Mutex<std::collections::VecDeque<&'static str>>,
    /// The scope of the saved page script; without one the script cannot be read.
    script_scope: Mutex<Option<Value>>,
}

impl BrowserMcp for FakeMcp {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        crate::adapters::browser::schema_check::assert_valid(tool, &args);
        self.calls.lock().unwrap().push((tool.into(), args.clone()));
        if tool == "browser_tab_release" {
            if let Some(message) = self.release_errors.lock().unwrap().pop_front() {
                return Err(ParentSinkError { code: "browser_chat_tool_error", retry_at: None, retry_after_ms: None, message: message.into() });
            }
        }
        if tool == "browser_tab_claim" && self.fail_claim {
            return Err(ParentSinkError::unknown("browser_chat_tool_error"));
        }
        if tool == "browser_cdp" && self.lease_lost_once.swap(false, Ordering::Relaxed) {
            return Err(ParentSinkError { code: "browser_chat_tool_error", retry_at: None, retry_after_ms: None, message: "LEASE_REQUIRED".into() });
        }
        if tool == "browser_cdp" && self.drop_cdp.load(Ordering::Relaxed) {
            return Err(ParentSinkError::unknown("browser_chat_transport_unknown"));
        }
        if tool == "browser_files_upload" && self.drop_upload {
            return Err(ParentSinkError::unknown("browser_chat_transport_unknown"));
        }
        match tool {
            "browser_tabs" if args["action"] == "create" => Ok(json!({
                "tab": {"tabId": 41}, "lease": {"leaseId": "lease-1"}, "sessionId": "session-1"
            })),
            "browser_tabs" if args["action"] == "list" => Ok(json!({
                "browserId": "browser",
                "tabs": [{"tabId": 41, "url": "https://chatgpt.com/"}],
                "leases": []
            })),
            "browser_tab_claim" => Ok(json!({
                "lease": {"leaseId": "lease-renewed"}, "sessionId": "session-1"
            })),
            "browser_cdp" if args.get("sessionId").is_some() => {
                Err(ParentSinkError::unknown("browser_chat_tool_error"))
            }
            "browser_cdp"
                if args["method"] == "Runtime.evaluate"
                    && args["params"]["expression"]
                        .as_str()
                        .is_some_and(|expression| {
                            expression.contains("__herderCdpInsertTextTicket")
                        }) =>
            {
                if self.no_literal && args["params"]["expression"].as_str().is_some_and(|e| e.contains("ClipboardEvent")) {
                    return Ok(json!({"result": {"value": false}}));
                }
                Ok(
                    json!({"result": {"value": if self.guard_unknown { json!("unknown") } else { json!(true) }}}),
                )
            }
            "browser_cdp"
                if args["method"] == "Runtime.evaluate"
                    && args["params"]["expression"] == "click" =>
            {
                Ok(json!({"result": {"value": !self.false_click}}))
            }
            "browser_cdp" => Ok(json!({"result": {"value": {
                "origin": "https://chatgpt.com", "path": "/", "href": "https://chatgpt.com/"
            }}})),
            "browser_files_upload" => Ok(json!({"uploaded": 1})),
            "browser_script_get" if self.script_scope.lock().unwrap().is_some() => Ok(json!({"scope": *self.script_scope.lock().unwrap()})),
            "browser_script_save" => Ok(json!({"armed": true, "script": {"name": args["name"]}})),
            "browser_script_events" => Ok(json!({"events": [{"name": "conversation", "data": {}}], "next": 7})),
            "browser_script_delete" => Ok(json!({"deleted": true})),
            // The bridge's list answer as the runner receives it: the structured content wraps the array.
            "browser_script_list" => {
                let row = |tab: u64| json!({"name": format!("herder-chatgpt-network-{tab}"), "updatedAt": 1, "scope": {"browserId": "sweep-browser", "tabId": tab}});
                Ok(json!({"value": [row(41), row(99)]}))
            }
            "browser_tab_release" | "browser_tabs" => Ok(Value::Null),
            _ => Err(ParentSinkError::unknown("browser_chat_tool_error")),
        }
    }
}

fn identity() -> CdpTargetIdentity {
    CdpTargetIdentity {
        node_id: "node".into(),
        instance_id: "instance".into(),
        browser_context_id: String::new(),
        target_id: String::new(),
    }
}

// Keep the existing test paths for exact filters.
include!("tests_bezbrowser.rs");
include!("tests_transport.rs");
include!("tests_tabs.rs");
