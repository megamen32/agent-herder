//! Effect edge of `getMessageAdmission`: one bounded `readSessionEvents` RPC on a fresh
//! connection. No resume and no replay: a failed read is reported to the pure verdict as text.
use super::connection::{ZcodeConnection, ZcodeInstance};
use serde_json::{Value, json};
use std::time::Duration;

const AGENT: &str = "zcode-agent";
const LIMIT: Duration = Duration::from_secs(5);
const EVENT_LIMIT: u32 = 200;

/// Native event payload of one session, read through the existing instance.
pub async fn read_events(
    instance: ZcodeInstance,
    cwd: &str,
    session: &str,
) -> Result<Value, String> {
    let mut conn = ZcodeConnection::open(instance)
        .await
        .map_err(|e| format!("{e:?}"))?;
    let args = json!([{"workspacePath": cwd, "workspaceKey": cwd, "workspaceIdentity": cwd,
        "sessionId": session, "limit": EVENT_LIMIT}]);
    let result = conn
        .request(AGENT, "readSessionEvents", args, LIMIT)
        .await
        .map(|r| r.payload);
    let _ = conn.close().await;
    result.map_err(|e| format!("{e:?}"))
}
