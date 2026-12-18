use super::*;

impl PageConnection {
    pub(crate) async fn location(&mut self) -> Result<Value, CdpError> {
        match self {
            Self::Direct(connection) => {
                connection
                    .evaluate(
                        "({origin:location.origin,path:location.pathname,href:location.href})",
                    )
                    .await
            }
            Self::Extension { link, tab, .. } => link.call("location", json!({"tab":tab})).await,
            Self::Bezbrowser { .. } => self.command("Runtime.evaluate", json!({
                "expression": "({origin:location.origin,path:location.pathname,href:location.href})",
                "awaitPromise": true,
                "returnByValue": true,
                "userGesture": false,
            })).await,
        }
    }

    pub(crate) async fn href(&mut self) -> Result<Value, CdpError> {
        match self {
            Self::Direct(connection) => connection.evaluate("location.href").await,
            _ => Ok(self.location().await?["href"].clone()),
        }
    }

    pub(crate) async fn wait_for_origin(&mut self, origin: &str) -> Result<bool, CdpError> {
        match self {
            Self::Direct(connection) => connection.wait_for_origin(origin).await,
            Self::Extension { .. } => Ok(self.location().await?["origin"] == origin),
            Self::Bezbrowser { .. } => {
                let deadline = Instant::now() + Duration::from_secs(12);
                while Instant::now() < deadline {
                    match self.location().await {
                        Ok(value) if value["origin"].as_str() == Some(origin) => return Ok(true),
                        Ok(_) | Err(CdpError::Protocol) => {
                            tokio::time::sleep(Duration::from_millis(200)).await
                        }
                        Err(error) => return Err(error),
                    }
                }
                Ok(false)
            }
        }
    }

    pub(in crate::adapters::browser) async fn list_targets(
        &mut self,
    ) -> Result<Vec<CdpTargetInfo>, CdpError> {
        match self {
            Self::Direct(connection) => connection.list_targets().await,
            Self::Extension { link, identity, .. } => {
                let tabs = link.call("list", Value::Null).await?;
                tabs.as_array()
                    .ok_or(CdpError::Protocol)?
                    .iter()
                    .map(|tab| {
                        let id = tab["id"].as_u64().ok_or(CdpError::Protocol)?;
                        let url = tab["url"].as_str().ok_or(CdpError::Protocol)?;
                        Ok(CdpTargetInfo {
                            target_id: format!("{TAB_PREFIX}{id}"),
                            browser_context_id: Some(identity.browser_context_id.clone()),
                            target_type: "page".into(),
                            url: url.into(),
                        })
                    })
                    .collect()
            }
            Self::Bezbrowser {
                mcp,
                browser_id,
                session_id,
                tab,
                lease,
                ..
            } => {
                // A tab listing is a browser command too, so renew the lease
                // before asking bezbrowser for its current targets.
                let session_id = session_id.clone();
                let tab = *tab;
                renew_lease(mcp, browser_id, &session_id, tab, lease).await?;
                let tabs = call_mcp(
                    mcp.clone(),
                    "browser_tabs",
                    json!({"action": "list", "browserId": browser_id}),
                )
                .await?;
                let tabs = tabs
                    .as_array()
                    .or_else(|| tabs["tabs"].as_array())
                    .or_else(|| tabs["items"].as_array())
                    .ok_or(CdpError::Protocol)?;
                tabs.iter()
                    .map(|tab| {
                        let id = tab_id(tab).ok_or(CdpError::Protocol)?;
                        Ok(CdpTargetInfo {
                            target_id: format!("{BEZBROWSER_TAB_PREFIX}{id}"),
                            browser_context_id: Some(browser_id.clone()),
                            target_type: "page".into(),
                            url: tab["url"].as_str().unwrap_or_default().into(),
                        })
                    })
                    .collect()
            }
        }
    }
}
