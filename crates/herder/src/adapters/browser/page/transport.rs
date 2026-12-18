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
        let result = call_mcp(mcp.clone(), "browser_cdp", args).await?;
        cdp_value(result)
    }
}
