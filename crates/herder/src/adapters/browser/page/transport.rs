use super::*;

impl PageConnection {
    pub(super) async fn command(&mut self, method: &str, params: Value) -> Result<Value, CdpError> {
        let Self::Bezbrowser {
            mcp,
            browser_id,
            session_id: lease_session_id,
            tab,
            lease,
            ..
        } = self
        else {
            return Err(CdpError::Protocol);
        };
        renew_lease(mcp, browser_id, lease_session_id, *tab, lease).await?;
        let args = json!({
            "browserId": browser_id,
            "tabId": tab,
            "leaseId": lease.id,
            "method": method,
            "params": params,
        });
        let result = match call_mcp_raw(mcp.clone(), "browser_cdp", args.clone()).await {
            Err(error) if super::super::refusal::is_lease_lost(&error) => {
                // The command was rejected before it ran: take the tab again (a new lease) and repeat it once.
                crate::adapters::chatgpt::diag_emit("chatgpt command rejected for a lost lease: claimed again, repeated once");
                reclaim_lease(mcp, browser_id, *tab, lease).await?;
                let mut again = args;
                again["leaseId"] = json!(lease.id);
                call_mcp(mcp.clone(), "browser_cdp", again).await?
            }
            other => other.map_err(super::super::refusal::map_mcp_error)?,
        };
        cdp_value(result)
    }
}
