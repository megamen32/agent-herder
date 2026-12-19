//! The bezbrowser MAIN-world page script (`assets/chatgpt-network.js`) saved for one tab of ours.
//! It reads a clone of the page's own answer stream and reports the chat id and the end of the
//! turn; it makes no request. Scoped to our lease, so it never touches the owner's other tabs and
//! dies with the lease. Every call fails open: `false` / `None` when anything refuses.
use super::*;

const SCRIPT: &str = include_str!("../../../../assets/chatgpt-network.js");
const EVENT_LIMIT: u64 = 100;

pub(in crate::adapters::browser) fn script_name(tab: u64) -> String {
    format!("herder-chatgpt-network-{tab}")
}

/// `browser_script_save` answers `armed: true` once the page took the script.
fn armed(reply: &Value) -> bool {
    reply["armed"] == true || reply["script"]["armed"] == true
}

#[test]
fn only_an_armed_reply_counts() {
    use serde_json::json;
    assert!(armed(&json!({"armed": true, "script": {"name": "x"}})));
    assert!(armed(&json!({"script": {"armed": true}})));
    assert!(!armed(&json!({"armed": false, "armError": "timeout"})));
    assert!(!armed(&json!({"script": {"name": "x"}})));
    assert_eq!(script_name(41), "herder-chatgpt-network-41");
}

impl PageConnection {
    /// Save the script into this tab. A page that is already loaded keeps its own reference to
    /// `fetch`, so the caller reloads once when this is not done before the first navigation.
    pub(in crate::adapters::browser) async fn install_network_script(&mut self) -> bool {
        let Self::Bezbrowser { mcp, browser_id, tab, lease, .. } = self else { return false };
        let args = json!({"name": script_name(*tab), "code": SCRIPT, "matches": ["https://chatgpt.com/*"],
            "runAt": "document_start", "world": "MAIN", "scope": {"leaseId": lease.id}, "browserId": browser_id});
        call_mcp(mcp.clone(), "browser_script_save", args).await.is_ok_and(|reply| armed(&reply))
    }

    /// Events after `since` and the next cursor. `None` when the read failed.
    pub(in crate::adapters::browser) async fn network_events(&mut self, since: u64) -> Option<(Vec<Value>, u64)> {
        let Self::Bezbrowser { mcp, browser_id, tab, .. } = self else { return None };
        let args = json!({"script": script_name(*tab), "browserId": browser_id, "tabId": tab,
            "since": since, "waitMs": 0, "limit": EVENT_LIMIT});
        let reply = call_mcp(mcp.clone(), "browser_script_events", args).await.ok()?;
        Some((reply["events"].as_array()?.clone(), reply["next"].as_u64().unwrap_or(since)))
    }

    /// Drop the saved script of this tab (best effort; it also ends with the lease).
    pub(in crate::adapters::browser) async fn remove_network_script(&mut self) {
        let Self::Bezbrowser { mcp, tab, .. } = self else { return };
        let _ = call_mcp(mcp.clone(), "browser_script_delete", json!({"name": script_name(*tab)})).await;
    }
}
