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
                // Take the tab again (a new lease) and repeat the command once; see `is_lease_lost` for one that ran.
                crate::adapters::chatgpt::diag_emit("chatgpt command refused for a lost lease: claimed again, repeated once");
                reclaim_lease(mcp, browser_id, *tab, lease).await?;
                let (mcp, mut again) = (mcp.clone(), args);
                again["leaseId"] = json!(lease.id);
                self.rebind_network_script().await;
                call_mcp(mcp, "browser_cdp", again).await?
            }
            other => other.map_err(super::super::refusal::map_mcp_error)?,
        };
        cdp_value(result)
    }
}

impl PageConnection {
    /// A tab created blank has a lease without an origin, and the bridge binds a route label only under a lease at the
    /// observed origin: take the tab again (a new lease, same owner) after the page loaded, and put the page script back
    /// under it (live 24.12: every anchor created for a label failed `LEASE_REQUIRED`, so no read or send could start).
    pub(in crate::adapters::browser) async fn reclaim_after_load(&mut self, origin: &str) -> Result<(), CdpError> {
        let Self::Bezbrowser { mcp, browser_id, tab, lease, .. } = self else { return Err(CdpError::Protocol) };
        reclaim_lease(mcp, browser_id, *tab, lease).await?;
        self.ensure_network_script(origin, true).await;
        Ok(())
    }
}
