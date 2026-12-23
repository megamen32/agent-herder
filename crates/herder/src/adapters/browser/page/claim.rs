use super::*;

/// A plain `/` is sent by ChatGPT to the account's remembered home, which is `/dots/home` on some
/// accounts and has no classic composer. `/chat` opens the classic home and settles at `/`.
pub(in crate::adapters::browser) fn entry_url(origin: &str) -> String {
    if origin == "https://chatgpt.com" { format!("{origin}/chat") } else { format!("{origin}/") }
}

/// The page has not left the entry route yet: still `/chat` (or nothing loaded).
pub(in crate::adapters::browser) fn still_entering(path: Option<&str>) -> bool {
    matches!(path, Some("/chat" | "" | "/chat/"))
}

#[test]
fn only_the_entry_route_keeps_a_new_tab_waiting() {
    for (path, expected) in [
        (Some("/chat"), true),
        (Some(""), true),
        (Some("/"), false),
        (Some("/dots/home"), false),
        (Some("/c/abc"), false),
        (None, false),
    ] {
        assert_eq!(still_entering(path), expected, "{path:?}");
    }
}

#[test]
fn chatgpt_tabs_enter_through_chat_and_other_providers_through_the_root() {
    for (origin, expected) in [
        ("https://chatgpt.com", "https://chatgpt.com/chat"),
        ("https://chat.z.ai", "https://chat.z.ai/"),
        ("https://chat.deepseek.com", "https://chat.deepseek.com/"),
    ] {
        assert_eq!(entry_url(origin), expected);
    }
}

impl PageConnection {
    /// Wait while the page is still on the entry route (up to 12 s). Wherever it settles, `/` or
    /// not, the checks that follow decide whether it is a classic home.
    async fn wait_for_root(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(12);
        while Instant::now() < deadline {
            match self.evaluate("location.pathname").await {
                Ok(path) if !still_entering(path.as_str()) => return,
                Ok(_) | Err(_) => tokio::time::sleep(Duration::from_millis(250)).await,
            }
        }
    }

    /// Arm the network script of a tab we created, then load the page again so that the script
    /// runs before page code (the page keeps its own reference to `fetch`). Fail open.
    async fn arm_network_script(&mut self, origin: &str) {
        self.sweep_network_scripts().await;
        if origin != "https://chatgpt.com" || !self.install_network_script().await {
            return;
        }
        let armed_at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |at| at.as_millis() as u64);
        let _ = self.evaluate("window.__herderBoot = true").await;
        let _ = self.evaluate("location.reload()").await;
        let deadline = Instant::now() + Duration::from_secs(12);
        while Instant::now() < deadline {
            // `false` only while the old document is still there.
            match self.evaluate("typeof window.__herderBoot === 'undefined'").await {
                Ok(done) if done.as_bool() != Some(false) => break,
                _ => tokio::time::sleep(Duration::from_millis(250)).await,
            }
        }
        let _ = self.wait_for_origin(origin).await;
        self.wait_for_root().await;
        // Fail open: the send goes on either way, but a tab without interception is named in the log.
        let ready = self.network_script_ready(armed_at).await;
        crate::adapters::chatgpt::diag_emit(&format!("chatgpt network script ready={ready}"));
    }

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
                    json!({"action": "create", "browserId": browser_id, "url": entry_url(origin),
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
            let ready = connection.wait_for_origin(origin).await;
            if matches!(ready, Ok(true)) && entry_url(origin) != format!("{origin}/") {
                connection.wait_for_root().await;
            }
            ready
        } else {
            Ok(true)
        };
        if created && matches!(ready, Ok(true)) {
            connection.arm_network_script(origin).await;
        }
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
