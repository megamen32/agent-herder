use super::*;

impl PageConnection {
    pub(crate) async fn close(self) {
        let _ = self.close_checked().await;
    }

    /// Only explicit cleanup needs a release receipt; ordinary reads keep their result.
    pub(crate) async fn close_checked(self) -> Result<(), CdpError> {
        match self {
            Self::Direct(connection) => connection.close().await,
            Self::Bezbrowser {
                mcp,
                browser_id,
                session_id,
                tab,
                mut lease,
                ..
            } => {
                // A turn is running in this tab: its lease is kept (events of the page script need it), the hold ends it.
                if hold::is_held(&browser_id, tab) {
                    return Ok(());
                }
                // Another operation of the runner uses the same lease (a claim by the same holder extends it): the last
                // user releases it.
                if lease.user.shared() {
                    return Ok(());
                }
                // The last use of the tab: it stays out of the way of the eviction for a while.
                crate::adapters::browser::idle_tabs::touch(&browser_id, tab);
                if renew_lease_for_release(&mcp, &browser_id, &session_id, tab, &mut lease).await? {
                    return release_tab(mcp, &browser_id, tab, &lease.id, ||
                        !hold::is_held(&browser_id, tab) && !lease.user.shared()).await;
                }
            }
            Self::Extension { .. } => {}
        }
        Ok(())
    }

    pub(crate) async fn close_created_target(self) {
        match self {
            Self::Direct(connection) => connection.close_created_target().await,
            Self::Extension {
                link,
                tab: Some(tab),
                created: true,
                ..
            } => {
                let _ = link.call("close", json!({"tab":tab})).await;
            }
            Self::Extension { .. } => {}
            Self::Bezbrowser {
                mcp,
                browser_id,
                session_id,
                tab,
                mut lease,
                created: true,
                ..
            } => {
                // Armed at creation; it also ends with the lease, so this is only tidiness.
                let _ = call_mcp_blocking(mcp.clone(), "browser_script_delete", json!({"name": super::network::script_name(tab)})).await;
                if renew_lease(&mcp, &browser_id, &session_id, tab, &mut lease)
                    .await
                    .is_ok()
                {
                    let _ = call_mcp_blocking(mcp, "browser_tabs", json!({
                        "action": "close", "browserId": browser_id, "tabId": tab, "leaseId": lease.id,
                    })).await;
                }
            }
            Self::Bezbrowser { .. } => {}
        }
    }

    pub(in crate::adapters::browser) async fn close_idle(
        &mut self,
        expected: u64,
    ) -> Result<(), CdpError> {
        let Self::Bezbrowser {
            mcp,
            browser_id,
            tab,
            lease,
            ..
        } = self
        else {
            return Err(CdpError::Protocol);
        };
        if *tab != expected || hold::is_held(browser_id, *tab) || lease.user.shared() {
            return Err(CdpError::Protocol);
        }
        let closed = call_mcp_blocking(
            mcp.clone(),
            "browser_tabs",
            json!({"action":"close", "browserId":browser_id,"tabId":tab,"leaseId":lease.id}),
        )
        .await
        .map(|_| ());
        // The tab is gone: so is its network script (it would outlive the tab otherwise).
        if closed.is_ok() {
            let _ = call_mcp_blocking(mcp.clone(), "browser_script_delete", json!({"name": super::network::script_name(*tab)})).await;
        }
        closed
    }
}
