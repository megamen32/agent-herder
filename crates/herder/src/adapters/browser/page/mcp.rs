use super::*;
use crate::application::completion::ParentSinkError;
use super::super::refusal::slow_line;

/// One call of the bridge; one that took long leaves its name and time in native-diag, because a slow bridge holds the
/// runner and every other chat of the profile with it.
fn timed(mcp: &(dyn BrowserMcp + Send + Sync), tool: &str, args: Value) -> Result<Value, ParentSinkError> {
    let (started, tab) = (std::time::Instant::now(), args["tabId"].as_u64());
    let result = mcp.call(tool, args);
    if let Some(line) = slow_line(tool, tab, started.elapsed().as_millis() as u64, result.is_ok()) {
        crate::adapters::chatgpt::diag_emit(&line);
    }
    result
}

pub(in crate::adapters::browser) async fn call_mcp(
    mcp: Arc<dyn BrowserMcp + Send + Sync>,
    tool: &'static str,
    args: Value,
) -> Result<Value, CdpError> {
    tokio::task::spawn_blocking(move || timed(&*mcp, tool, args))
        .await
        .map_err(|_| CdpError::Closed)?
        .map_err(|error| {
            if super::super::refusal::is_leased(&error) {
                crate::adapters::chatgpt::diag_emit(&format!("chatgpt bridge refused: tab leased by another holder (no force) tool={tool}"));
            }
            crate::adapters::chatgpt::diag_emit(&super::super::refusal::refusal_line(tool, &error));
            map_mcp_error(error)
        })
}

/// The call with the bridge's refusal as it came (the caller tells a lost lease from other refusals).
pub(super) async fn call_mcp_raw(
    mcp: Arc<dyn BrowserMcp + Send + Sync>,
    tool: &'static str,
    args: Value,
) -> Result<Value, ParentSinkError> {
    tokio::task::spawn_blocking(move || timed(&*mcp, tool, args))
        .await
        .map_err(|_| ParentSinkError::unknown("browser_chat_transport_unknown"))?
}

/// Takes the tab again under the same owner after the lease was lost; the lease of this connection becomes the new one.
pub(super) async fn reclaim_lease(
    mcp: &Arc<dyn BrowserMcp + Send + Sync>,
    browser_id: &str,
    tab: u64,
    lease: &mut BezbrowserLease,
) -> Result<(), CdpError> {
    let args = json!({"browserId": browser_id, "tabId": tab, "owner": lease.owner, "ttlMs": LEASE_TTL.as_millis()});
    let result = call_mcp(mcp.clone(), "browser_tab_claim", args).await?;
    lease.id = lease_id(&result).ok_or(CdpError::Protocol)?;
    lease.expires_at = Instant::now() + LEASE_TTL;
    Ok(())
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
