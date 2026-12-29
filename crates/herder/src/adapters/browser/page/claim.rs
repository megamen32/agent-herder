use super::*;

tokio::task_local! {
    /// Where a tab that is created inside this scope enters: the chat itself instead of the entry route, so that opening a
    /// chat is one load of the site, not two (the entry route, then the chat).
    pub(in crate::adapters::browser) static LANDING: String;
    /// Set around a claim of a tab that herder's own record names: the script stays with that tab, not with the lease.
    pub(in crate::adapters::browser) static OURS: bool;
    /// Set around the claim of a tab for a send: only then may a tab whose page runs an OLD version of the script be loaded again.
    pub(in crate::adapters::browser) static SENDING: bool;
}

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
    pub(super) async fn wait_for_root(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(12);
        while Instant::now() < deadline {
            match self.evaluate("location.pathname").await {
                Ok(path) if !still_entering(path.as_str()) => return,
                Ok(_) | Err(_) => tokio::time::sleep(Duration::from_millis(250)).await,
            }
        }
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
        // A tab we opened, or one that carries our route label: ours. Others (a mounted chat found for a read) are not.
        let labelled = expected.is_some() || OURS.try_with(|ours| *ours).unwrap_or(false);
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
                    // ChatGPT: a blank tab first, so that the network script is saved BEFORE the chat loads (one load,
                    // the script runs in it); the entry route is entered below.
                    json!({"action": "create", "browserId": browser_id, "url": if origin == "https://chatgpt.com" { "about:blank".to_owned() } else { entry_url(origin) },
                           "active": false, "owner": owner, "ttlMs": LEASE_TTL.as_millis()}),
                )
                .await?;
                let tab = tab_id(&result).ok_or(CdpError::Protocol)?;
                let session_id = session_id(&result);
                (tab, result, session_id, true)
            }
        };
        let lease_id = lease_id(&lease_value).ok_or(CdpError::Protocol)?;
        #[cfg(unix)]
        crate::adapters::browser::idle_tabs::touch(&browser_id, tab);
        identity.browser_context_id = browser_id.clone();
        identity.target_id = format!("{BEZBROWSER_TAB_PREFIX}{tab}");
        let user = lease_users::LeaseUser::join(&browser_id, tab);
        let mut connection = Self::Bezbrowser {
            mcp,
            browser_id,
            session_id,
            tab,
            lease: BezbrowserLease {
                id: lease_id,
                owner,
                expires_at: Instant::now() + LEASE_TTL,
                user,
            },
            created,
            reusable: false,
            identity,
        };
        let ready = if created {
            let ready = if origin == "https://chatgpt.com" {
                let landing = LANDING.try_with(|url| url.clone()).ok().filter(|url| url.starts_with(origin));
                let url = landing.unwrap_or_else(|| entry_url(origin));
                connection.enter_with_script(&url).await;
                connection.wait_for_entry(origin, &url).await
            } else {
                connection.wait_for_origin(origin).await
            };
            if matches!(ready, Ok(true)) && entry_url(origin) != format!("{origin}/") {
                connection.wait_for_root().await;
            }
            ready
        } else {
            Ok(true)
        };
        if matches!(ready, Ok(true)) && origin == "https://chatgpt.com" {
            if created {
                connection.report_network_script().await;
            } else {
                connection.ensure_network_script(origin, labelled).await;
            }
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
