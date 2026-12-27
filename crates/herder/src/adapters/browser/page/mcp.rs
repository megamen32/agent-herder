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

fn release_gone(error: &ParentSinkError) -> bool {
    super::super::refusal::is_lease_lost(error)
        || (error.code == "browser_chat_tool_error" && error.message == "TAB_NOT_FOUND")
}

fn release_failure_line(tab: u64, error: &ParentSinkError) -> String {
    let code = if error.code == "browser_chat_tool_error"
        && !error.message.is_empty() && error.message.len() <= 64
        && error.message.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    { error.message.as_str() } else { error.code };
    format!("chatgpt tab release failed tab={tab} error={code}")
}

/// A close is best effort. Retry the exact lease once only while it remains
/// unused; never reclaim it (the completed answer belongs to the caller).
pub(super) async fn release_tab(
    mcp: Arc<dyn BrowserMcp + Send + Sync>,
    browser: &str,
    tab: u64,
    lease_id: &str,
    may_release: impl Fn() -> bool,
) {
    let args = json!({"browserId":browser,"tabId":tab,"leaseId":lease_id});
    for attempt in 0..2 {
        if !may_release() { return; }
        match call_mcp_raw(mcp.clone(), "browser_tab_release", args.clone()).await {
            Ok(_) => return,
            Err(error) if release_gone(&error) => return,
            Err(error) if attempt == 1 => crate::adapters::chatgpt::diag_emit(&release_failure_line(tab, &error)),
            Err(_) => {}
        }
    }
}

#[test]
fn tab_release_failure_diagnostic_only_contains_a_machine_code() {
    let error = |message: &str| ParentSinkError { code: "browser_chat_tool_error", retry_at: None, retry_after_ms: None, message: message.into() };
    assert_eq!(release_failure_line(41,&error("FIXTURE_TEMPORARY")), "chatgpt tab release failed tab=41 error=FIXTURE_TEMPORARY");
    assert_eq!(release_failure_line(41,&error("private text")), "chatgpt tab release failed tab=41 error=browser_chat_tool_error");
    for code in ["LEASE_REQUIRED","LEASE_EXPIRED","LEASE_INVALID","LEASE_LOST","TAB_NOT_FOUND"] { assert!(release_gone(&error(code))); }
    assert!(!release_gone(&error("FIXTURE_TEMPORARY")));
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
