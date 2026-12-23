use super::*;

pub(in crate::adapters::browser) async fn call_mcp(
    mcp: Arc<dyn BrowserMcp + Send + Sync>,
    tool: &'static str,
    args: Value,
) -> Result<Value, CdpError> {
    tokio::task::spawn_blocking(move || mcp.call(tool, args))
        .await
        .map_err(|_| CdpError::Closed)?
        .map_err(|error| {
            if super::super::refusal::is_leased(&error) {
                crate::adapters::chatgpt::diag_emit(&format!("chatgpt bridge refused: tab leased by another holder (no force) tool={tool}"));
            }
            map_mcp_error(error)
        })
}

pub(in crate::adapters::browser) async fn call_mcp_blocking(
    mcp: Arc<dyn BrowserMcp + Send + Sync>,
    tool: &'static str,
    args: Value,
) -> Result<Value, CdpError> {
    call_mcp(mcp, tool, args).await
}

use super::super::refusal::map_mcp_error;

pub(super) async fn renew_lease(
    mcp: &Arc<dyn BrowserMcp + Send + Sync>,
    browser_id: &str,
    session_id: &str,
    tab: u64,
    lease: &mut BezbrowserLease,
) -> Result<(), CdpError> {
    if lease.expires_at.saturating_duration_since(Instant::now()) > LEASE_RENEWAL_WINDOW {
        return Ok(());
    }
    let mut args = json!({
        "browserId": browser_id,
        "tabId": tab,
        "leaseId": lease.id,
        "owner": lease.owner,
        "ttlMs": LEASE_TTL.as_millis(),
    });
    if !session_id.is_empty() {
        args["sessionId"] = json!(session_id);
    }
    let result = call_mcp(mcp.clone(), "browser_tab_claim", args).await?;
    if let Some(id) = lease_id(&result) {
        lease.id = id;
    }
    lease.expires_at = Instant::now() + LEASE_TTL;
    Ok(())
}
