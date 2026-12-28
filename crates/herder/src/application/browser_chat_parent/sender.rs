use super::*;


pub struct BrowserChatSender<M> {
    pub mcp: M,
    pub routes: BTreeMap<String, ChatRoute>,
    /// The tab memory; without it every delivery opens a new tab.
    pub tab_file: Option<PathBuf>,
}


impl<M: BrowserMcp> BrowserChatSender<M> {
    pub fn serves(&self, session: &str) -> bool {
        self.callback_route(session).is_some()
    }

    pub(super) fn callback_route(&self, session: &str) -> Option<(&str, &ChatRoute)> {
        configured_route(&self.routes, session, None).or_else(|| {
            let binding = remembered_route(self.tab_file.as_deref()?, session);
            configured_route(&self.routes, session, binding.as_ref())
        })
    }

    /// Discover and persist a project binding without opening a tab or sending a message.
    pub fn bootstrap_project_binding(&self, session: &str) -> Result<&str, ParentSinkError> {
        self.discover_binding(session)?
            .map(|(key, _)| key)
            .ok_or_else(|| before_send(ParentSinkError::unknown("browser_chat_no_route")))
    }

    pub(super) fn discover_binding(
        &self,
        session: &str,
    ) -> Result<Option<(&str, &ChatRoute)>, ParentSinkError> {
        if !has_discoverable_project_route(&self.routes) {
            return Ok(None);
        }
        let path = self
            .tab_file
            .as_deref()
            .ok_or_else(|| ParentSinkError::unknown("browser_chat_tab_state_required"))?;
        let discovered = self.discover_route(session)?;
        if let Some((key, route)) = discovered {
            remember_route(path, session, key, route)?;
        }
        Ok(discovered)
    }

    pub(super) fn resolve_route(&self, session: &str) -> Result<(&str, &ChatRoute), ParentSinkError> {
        if let Some(route) = self.callback_route(session) {
            return Ok(route);
        }
        let (key, route) = self
            .discover_route(session)
            .and_then(|route| {
                route.ok_or_else(|| ParentSinkError::unknown("browser_chat_no_route"))
            })
            .map_err(before_send)?;
        if let Some(path) = &self.tab_file
            && let Err(error) = remember_route(path, session, key, route)
        {
            crate::qlog!("herder: {}", error.message);
        }
        Ok((key, route))
    }

    pub(super) fn discover_route(&self, session: &str) -> Result<Option<(&str, &ChatRoute)>, ParentSinkError> {
        let mut tabs = BTreeMap::new();
        for route in self
            .routes
            .iter()
            .filter(|(key, route)| key.as_str() != WILDCARD && route.project)
            .map(|(_, route)| route)
        {
            if !tabs.contains_key(&route.browser_id) {
                tabs.insert(
                    route.browser_id.clone(),
                    self.mcp.call(
                        "browser_tabs",
                        json!({"action": "list", "browserId": route.browser_id}),
                    )?,
                );
            }
        }
        discover_project_route(&self.routes, session, &tabs).map_err(ParentSinkError::unknown)
    }

    pub(super) fn send_via_route(
        &self,
        route: &ChatRoute,
        session: &str,
        message: &str,
    ) -> Result<Value, ParentSinkError> {
        let key = tab_key(route);
        let remembered = self
            .tab_file
            .as_deref()
            .and_then(|path| remembered_tab(path, &key, route));
        let (tab, outcome) = deliver(
            &self.mcp,
            route,
            session,
            message,
            remembered,
            &std::thread::sleep,
        );
        if let (Some(path), Some(tab)) = (&self.tab_file, tab) {
            remember_tab(path, key, route, Some(tab));
        }
        outcome
    }
}

impl<M: BrowserMcp> CloudSessionSender for BrowserChatSender<M> {
    fn send_message(
        &self,
        session: &str,
        message: &str,
        _input_id: &str,
    ) -> Result<Value, ParentSinkError> {
        let (_, route) = self.resolve_route(session)?;
        self.send_via_route(route, session, message)
    }
}

pub(super) fn cli_allows_browser_fallback(result: &Result<Value, ParentSinkError>) -> bool {
    matches!(
        result,
        Err(error) if matches!(error.code, "cloud_session_not_found" | "cloud_sender_unreachable")
    )
}

pub(super) fn callback_fallback<'a>(
    result: &Result<Value, ParentSinkError>,
    route: Option<&'a ChatRoute>,
) -> Option<&'a ChatRoute> {
    route.filter(|_| cli_allows_browser_fallback(result))
}
