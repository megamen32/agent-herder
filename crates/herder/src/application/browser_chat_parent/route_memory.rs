use super::*;


#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct RouteBinding {
    pub(super) route: String,
    pub(super) browser_id: String,
    pub(super) url_prefix: String,
}

pub(super) fn configured_route<'a>(
    routes: &'a BTreeMap<String, ChatRoute>,
    session: &str,
    binding: Option<&RouteBinding>,
) -> Option<(&'a str, &'a ChatRoute)> {
    let exact = routes
        .get_key_value(session)
        .filter(|(key, _)| key.as_str() != WILDCARD);
    exact
        .or_else(|| {
            let binding = binding.filter(|binding| binding.route != WILDCARD)?;
            routes.get_key_value(&binding.route).filter(|(_, route)| {
                route.project
                    && route.browser_id == binding.browser_id
                    && route.url_prefix == binding.url_prefix
            })
        })
        .map(|(key, route)| (key.as_str(), route))
}

pub(super) fn has_discoverable_project_route(routes: &BTreeMap<String, ChatRoute>) -> bool {
    routes
        .iter()
        .any(|(key, route)| key.as_str() != WILDCARD && route.project)
}

#[cfg(unix)]
pub(super) fn remembered_route(path: &Path, session: &str) -> Option<RouteBinding> {
    read_route_memory_from(&route_memory_path(path)).remove(session)
}

#[cfg(unix)]
pub(super) fn remember_route(
    path: &Path,
    session: &str,
    key: &str,
    route: &ChatRoute,
) -> Result<(), ParentSinkError> {
    let path = route_memory_path(path);
    let Ok(Some(_guard)) = crate::process::storage::lock(&tab_memory_lock_path(&path), true) else {
        return Err(ParentSinkError::unknown(
            "browser_chat_route_memory_lock_failed",
        ));
    };
    let mut memory = read_route_memory_from(&path);
    memory.insert(
        session.to_owned(),
        RouteBinding {
            route: key.to_owned(),
            browser_id: route.browser_id.clone(),
            url_prefix: route.url_prefix.clone(),
        },
    );
    let staged = path.with_extension(format!(
        "routes.{}.{}.tmp",
        std::process::id(),
        TAB_WRITE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let save_error = || ParentSinkError::unknown("browser_chat_route_memory_write_failed");
    let bytes = serde_json::to_vec(&memory).map_err(|_| save_error())?;
    if let Err(error) =
        std::fs::write(&staged, bytes).and_then(|()| std::fs::rename(&staged, &path))
    {
        let _ = std::fs::remove_file(staged);
        return Err(ParentSinkError {
            message: format!(
                "cannot save browser chat route memory {}: {error}",
                path.display()
            ),
            ..save_error()
        });
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn read_route_memory_from(path: &Path) -> BTreeMap<String, RouteBinding> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub(super) fn route_memory_path(path: &Path) -> PathBuf {
    let mut routes = path.as_os_str().to_owned();
    routes.push(".routes.json");
    routes.into()
}

// A remembered project binding identifies a specific remote session and
// cannot be trusted from an unverified local cache. Exact configured routes
// and live browser discovery still work; only persistent binding is absent.
#[cfg(not(unix))]
pub(super) fn remembered_route(_path: &Path, _session: &str) -> Option<RouteBinding> {
    None
}

#[cfg(not(unix))]
pub(super) fn remember_route(
    _path: &Path, _session: &str, _key: &str, _route: &ChatRoute,
) -> Result<(), ParentSinkError> {
    Err(ParentSinkError::unknown("browser_chat_route_memory_lock_failed"))
}
