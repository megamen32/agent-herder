use super::*;


#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TabMemory {
    pub(super) tab_id: u64,
    pub(super) owner: String,
    pub(super) browser_id: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum StoredTab {
    Legacy(u64),
    Record(TabMemory),
}

pub fn parse_tab_memory(raw: &str) -> Result<BTreeMap<String, TabMemory>, serde_json::Error> {
    let entries: BTreeMap<String, StoredTab> = serde_json::from_str(raw)?;
    Ok(entries
        .into_iter()
        .map(|(key, tab)| {
            let tab = match tab {
                StoredTab::Legacy(tab_id) => TabMemory {
                    tab_id,
                    owner: String::new(),
                    browser_id: String::new(),
                },
                StoredTab::Record(tab) => tab,
            };
            (key, tab)
        })
        .collect())
}

#[cfg(unix)]
pub(super) fn read_tab_memory(path: &Path) -> BTreeMap<String, TabMemory> {
    let result = std::fs::read_to_string(path)
        .map_err(|error| error.to_string())
        .and_then(|raw| parse_tab_memory(&raw).map_err(|error| error.to_string()));
    match result {
        Ok(memory) => memory,
        Err(_) if !path.exists() => BTreeMap::new(),
        Err(error) => {
            crate::qlog!(
                "herder: browser chat tab memory {} unreadable: {error}",
                path.display()
            );
            let mut bad = path.as_os_str().to_owned();
            bad.push(".bad");
            if let Err(error) = std::fs::copy(path, PathBuf::from(bad)) {
                crate::qlog!(
                    "herder: browser chat tab memory {} backup failed: {error}",
                    path.display()
                );
            }
            BTreeMap::new()
        }
    }
}

#[cfg(unix)]
pub(super) fn tab_memory_lock_path(path: &Path) -> PathBuf {
    let mut lock = path.as_os_str().to_owned();
    lock.push(".lock");
    lock.into()
}

#[cfg(unix)]
pub(super) fn with_tab_memory_lock<T>(
    path: &Path,
    update: impl FnOnce(&mut BTreeMap<String, TabMemory>) -> T,
) -> Option<T> {
    let lock_path = tab_memory_lock_path(path);
    let _guard = match crate::process::storage::lock(&lock_path, true) {
        Ok(Some(guard)) => guard,
        Ok(None) => return None,
        Err(error) => {
            crate::qlog!(
                "herder: browser chat tab memory lock {} unavailable: {error}",
                lock_path.display()
            );
            return None;
        }
    };
    let mut memory = read_tab_memory(path);
    Some(update(&mut memory))
}

#[cfg(unix)]
pub(super) static TAB_WRITE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[cfg(unix)]
pub(super) fn write_tab_memory(path: &Path, memory: &BTreeMap<String, TabMemory>) {
    if path.exists()
        && std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| parse_tab_memory(&raw).ok())
            .is_none()
    {
        let mut bad = path.as_os_str().to_owned();
        bad.push(".bad");
        if let Err(error) = std::fs::copy(path, PathBuf::from(bad)) {
            crate::qlog!(
                "herder: browser chat tab memory {} not saved: backup failed: {error}",
                path.display()
            );
            return;
        }
    }
    let staged = path.with_extension(format!(
        "{}.{}.{}.tmp",
        path.extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("tabs"),
        std::process::id(),
        TAB_WRITE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let written = serde_json::to_vec(memory)
        .ok()
        .and_then(|bytes| std::fs::write(&staged, bytes).ok())
        .and_then(|()| std::fs::rename(&staged, path).ok());
    if written.is_none() {
        crate::qlog!(
            "herder: browser chat tab memory {} not saved",
            path.display()
        );
    }
}

#[cfg(unix)]
pub(super) fn remembered_tab(path: &Path, key: &str, route: &ChatRoute) -> Option<u64> {
    with_tab_memory_lock(path, |memory| {
        memory
            .get(key)
            .filter(|tab| memory_matches_route(tab, route))
            .map(|tab| tab.tab_id)
    })
    .flatten()
}

pub(super) fn memory_matches_route(entry: &TabMemory, route: &ChatRoute) -> bool {
    (entry.browser_id.is_empty() || entry.browser_id == route.browser_id)
        && (entry.owner.is_empty() || entry.owner == tab_owner(route))
}

#[cfg(unix)]
pub(super) fn remember_tab(path: &Path, key: String, route: &ChatRoute, tab: Option<u64>) {
    let _ = with_tab_memory_lock(path, |memory| {
        match tab {
            Some(tab_id) => memory.insert(
                key,
                TabMemory {
                    tab_id,
                    owner: tab_owner(route),
                    browser_id: route.browser_id.clone(),
                },
            ),
            None => memory.remove(&key),
        };
        write_tab_memory(path, memory);
    });
}

// The cached tab is only a hint for choosing an owned remote tab. Until the
// native private-file lock/publish contract is connected, do not read or
// mutate a local Windows cache. Remote discovery/delivery remains available.
#[cfg(not(unix))]
pub(super) fn remembered_tab(_path: &Path, _key: &str, _route: &ChatRoute) -> Option<u64> {
    None
}

#[cfg(not(unix))]
pub(super) fn remember_tab(_path: &Path, _key: String, _route: &ChatRoute, _tab: Option<u64>) {
    static REPORTED: AtomicBool = AtomicBool::new(false);
    if !REPORTED.swap(true, Ordering::Relaxed) {
        crate::qlog!("herder: protected local browser tab memory unavailable");
    }
}
