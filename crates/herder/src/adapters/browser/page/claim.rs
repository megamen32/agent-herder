use super::*;

impl PageConnection {
    pub(in crate::adapters::browser) fn anchor(
        link: ExtensionLink,
        identity: CdpTargetIdentity,
    ) -> Self {
        Self::Extension {
            link,
            identity,
            tab: None,
            created: false,
        }
    }

    pub(in crate::adapters::browser) async fn claim(
        link: ExtensionLink,
        mut identity: CdpTargetIdentity,
        target: Option<&str>,
    ) -> Result<Self, CdpError> {
        let (tab, created) = match target {
            Some(target) => (
                target
                    .strip_prefix(TAB_PREFIX)
                    .and_then(|tab| tab.parse::<u64>().ok())
                    .ok_or(CdpError::InvalidIdentity)?,
                false,
            ),
            None => {
                let tab = link.call("create", Value::Null).await?;
                (tab.as_u64().ok_or(CdpError::Protocol)?, true)
            }
        };
        identity.target_id = format!("{TAB_PREFIX}{tab}");
        Ok(Self::Extension {
            link,
            identity,
            tab: Some(tab),
            created,
        })
    }

    pub(crate) async fn claim_bezbrowser(
        mcp: Arc<dyn BrowserMcp + Send + Sync>,
        browser_id: String,
        mut identity: CdpTargetIdentity,
        target: Option<&str>,
        origin: &str,
        owner: Option<&str>,
        expected: Option<Value>,
    ) -> Result<Self, CdpError> {
        let owner = owner.unwrap_or(BEZBROWSER_OWNER).to_owned();
        let (tab, lease_value, session_id, created) = match target {
            Some(target) => {
                let tab = parse_bezbrowser_tab(target).ok_or(CdpError::InvalidIdentity)?;
                let mut args = json!({"browserId": browser_id, "tabId": tab, "owner": owner, "ttlMs": LEASE_TTL.as_millis()});
                if let Some(expected) = expected {
                    args["expectedRoute"] = expected;
                }
                let result = call_mcp(mcp.clone(), "browser_tab_claim", args).await?;
                let session_id = session_id(&result);
                (tab, result, session_id, false)
            }
            None => {
                let result = call_mcp(
                    mcp.clone(),
                    "browser_tabs",
                    json!({"action": "create", "browserId": browser_id, "url": format!("{origin}/"),
                           "active": false, "owner": owner, "ttlMs": LEASE_TTL.as_millis()}),
                )
                .await?;
                let tab = tab_id(&result).ok_or(CdpError::Protocol)?;
                let session_id = session_id(&result);
                (tab, result, session_id, true)
            }
        };
        let lease_id = lease_id(&lease_value).ok_or(CdpError::Protocol)?;
        identity.browser_context_id = browser_id.clone();
        identity.target_id = format!("{BEZBROWSER_TAB_PREFIX}{tab}");
        let mut connection = Self::Bezbrowser {
            mcp,
            browser_id,
            session_id,
            tab,
            lease: BezbrowserLease {
                id: lease_id,
                owner,
                expires_at: Instant::now() + LEASE_TTL,
            },
            created,
            reusable: false,
            identity,
        };
        let ready = if created {
            connection.wait_for_origin(origin).await
        } else {
            Ok(true)
        };
        match ready {
            Ok(true) => match connection.prepare_background_tab().await {
                Ok(()) => Ok(connection),
                Err(error) => {
                    if created {
                        connection.close_created_target().await;
                    } else {
                        connection.close().await;
                    }
                    Err(error)
                }
            },
            Ok(false) => {
                if created {
                    connection.close_created_target().await;
                } else {
                    connection.close().await;
                }
                Err(CdpError::InvalidIdentity)
            }
            Err(error) => {
                if created {
                    connection.close_created_target().await;
                } else {
                    connection.close().await;
                }
                Err(error)
            }
        }
    }
}
