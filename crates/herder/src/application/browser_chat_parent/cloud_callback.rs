use super::*;


/// The cloud callback sender every call site uses: the Claude CLI first, with
/// browser chat only as a fallback for the same exact session.
pub struct CloudCallbackSender<M: BrowserMcp = AnyBrowserMcp> {
    pub browser: Option<BrowserChatSender<M>>,
    pub cli: ClaudeCliCloudSessionSender,
}

impl Default for CloudCallbackSender<AnyBrowserMcp> {
    fn default() -> Self {
        let browser = std::env::var_os(CONFIG_ENV)
            .map(PathBuf::from)
            .and_then(|path| std::fs::read_to_string(&path).ok().map(|raw| (path, raw)))
            .and_then(|(path, raw)| match parse_config(&raw) {
                Ok(config) => Some(BrowserChatConfig {
                    tab_state_file: config.tab_state_file.clone().or_else(|| {
                        let mut file = path.into_os_string();
                        file.push(".tabs.json");
                        Some(file.into())
                    }),
                    ..config
                }),
                Err(error) => {
                    crate::qlog!("herder: {error}; browser chat callbacks are off");
                    None
                }
            })
            .map(transport);
        Self {
            browser,
            cli: ClaudeCliCloudSessionSender::default(),
        }
    }
}

impl<M: BrowserMcp> CloudSessionSender for CloudCallbackSender<M> {
    fn send_message(
        &self,
        session: &str,
        message: &str,
        input_id: &str,
    ) -> Result<Value, ParentSinkError> {
        self.send_cli_first(session, message, input_id)
    }
}

impl<M: BrowserMcp> CloudCallbackSender<M> {
    pub(super) fn send_cli_first(
        &self,
        session: &str,
        message: &str,
        input_id: &str,
    ) -> Result<Value, ParentSinkError> {
        let result = self.cli.send_message(session, message, input_id);
        if let Some(browser) = &self.browser
            && cli_allows_browser_fallback(&result)
        {
            let configured = browser.callback_route(session);
            let observed_route = match configured {
                None if browser.tab_file.is_some() => {
                    browser.discover_binding(session).map_err(before_send)?
                }
                route => route,
            }
            .map(|(_, route)| route);
            if let Some(route) = callback_fallback(&result, observed_route) {
                return browser.send_via_route(route, session, message);
            }
        }
        result
    }

    /// Explicit delivery uses the same CLI-first policy as callbacks.
    pub fn send_explicit(
        &self,
        session: &str,
        message: &str,
        input_id: &str,
    ) -> Result<Value, ParentSinkError> {
        (ClaudeWebParent {
            session_id: session,
            sender: self,
        })
        .send_message(message, input_id)
    }
}
