use super::*;


/// Herder types only in its own tab. claude.ai keeps one draft per chat, so
/// an owner's draft can show up there too: it is lifted out and put back.
pub fn plan(found: Composer) -> Plan {
    match found {
        Composer::Empty => Plan::Send,
        Composer::Busy(draft) => Plan::PreserveDraft(draft),
        Composer::Missing => Plan::Fail("browser_chat_composer_missing"),
    }
}

// ---------------------------------------------------------------- pure core

pub fn parse_config(raw: &str) -> Result<BrowserChatConfig, String> {
    let config: BrowserChatConfig = serde_json::from_str(raw)
        .map_err(|error| format!("invalid browser chat config: {error}"))?;
    let http = config.endpoint.is_some() && config.token_file.is_some();
    let stdio = config
        .stdio_command
        .as_ref()
        .is_some_and(|command| !command.is_empty());
    if http == stdio || (stdio && (config.endpoint.is_some() || config.token_file.is_some())) {
        return Err("browser chat config needs endpoint with token_file, or stdio_command".into());
    }
    if config.routes.is_empty() {
        return Err("browser chat config has no routes".into());
    }
    if let Some((key, _)) = config.routes.iter().find(|(key, route)| {
        key.is_empty()
            || route.browser_id.is_empty()
            || route.composer_label.as_ref().is_some_and(String::is_empty)
            || !route.url_prefix.starts_with("https://")
    }) {
        return Err(format!("browser chat route {key:?} is incomplete"));
    }
    Ok(config)
}

pub fn route_for<'a>(
    routes: &'a BTreeMap<String, ChatRoute>,
    session: &str,
) -> Option<&'a ChatRoute> {
    routes.get(session)
}

/// Resolve an exact session, a remembered project, or the one project whose
/// open tab URL contains the session. Wildcard routes are never candidates.
pub fn project_route_for<'a>(
    routes: &'a BTreeMap<String, ChatRoute>,
    session: &str,
    remembered: Option<&str>,
    tabs: &BTreeMap<String, Value>,
) -> Result<Option<(&'a str, &'a ChatRoute)>, &'static str> {
    if let Some((key, route)) = routes.get_key_value(session) {
        return Ok(Some((key, route)));
    }
    if let Some((key, route)) = remembered.and_then(|key| routes.get_key_value(key)) {
        return Ok(Some((key, route)));
    }
    discover_project_route(routes, session, tabs)
}

pub(super) fn discover_project_route<'a>(
    routes: &'a BTreeMap<String, ChatRoute>,
    session: &str,
    tabs: &BTreeMap<String, Value>,
) -> Result<Option<(&'a str, &'a ChatRoute)>, &'static str> {
    let matches = routes
        .iter()
        .filter(|(key, route)| key.as_str() != WILDCARD && route.project)
        .filter(|(_, route)| {
            tabs.get(&route.browser_id)
                .and_then(|value| value["tabs"].as_array())
                .into_iter()
                .flatten()
                .filter_map(|tab| tab["url"].as_str())
                .any(|url| url.starts_with(&route.url_prefix) && url_has_session(url, session))
        })
        .collect::<Vec<_>>();
    match matches.as_slice() {
        [] => Ok(None),
        [(key, route)] => Ok(Some((key.as_str(), *route))),
        _ => Err("browser_chat_ambiguous_route"),
    }
}

pub(super) fn url_has_session(url: &str, session: &str) -> bool {
    if !session
        .strip_prefix("session_")
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_alphanumeric()))
    {
        return false;
    }
    let (path, query) = url
        .split_once('?')
        .map_or((url, ""), |(path, query)| (path, query));
    path.split('/').any(|component| component == session)
        || query.split('&').any(|pair| {
            pair.split_once('=').is_some_and(|(key, value)| {
                matches!(key, "session" | "sessionId" | "thread" | "threadId") && value == session
            })
        })
}

/// CSS selector of the composer the route names. An explicit label keeps old
/// configs working; otherwise known claude.ai labels cover supported locales.
pub fn composer_selector(route: &ChatRoute) -> String {
    let labels: &[&str] = match route.composer_label.as_deref() {
        Some(label) => return composer_label_selector(label),
        None if route.composer == ComposerTarget::Thread => {
            &["Reply to Claude", "Напишите ответ Claude"]
        }
        None => &["Write your prompt to Claude", "Напишите запрос для Claude"],
    };
    labels
        .iter()
        .map(|label| composer_label_selector(label))
        .collect::<Vec<_>>()
        .join(",")
}

pub(super) fn composer_label_selector(label: &str) -> String {
    let label = label.replace('\\', "\\\\").replace('"', "\\\"");
    format!(r#"[data-testid="code-prompt-input"][aria-label="{label}"]"#)
}
