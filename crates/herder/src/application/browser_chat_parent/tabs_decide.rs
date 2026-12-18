use super::*;


/// Herder's own tab for the route: the remembered tab, while it still shows
/// the route's chat. The owner's tabs are never chosen, even when they show
/// the same chat, and a tab cannot be told apart by its URL: claude.ai
/// rewrites every project URL to the last opened thread.
#[derive(Debug, PartialEq, Eq)]
pub enum TabDecision {
    UseTab(u64),
    ReclaimTab(u64),
    CreateTab,
    Ambiguous(Vec<u64>),
}

pub fn dedicated_tab(tabs: &Value, route: &ChatRoute, remembered: Option<u64>) -> TabDecision {
    let owner = tab_owner(route);
    let matching = tabs["tabs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|tab| {
            tab["url"]
                .as_str()
                .is_some_and(|url| url.starts_with(&route.url_prefix))
        })
        .collect::<Vec<_>>();
    let id = |tab: &Value| tab["tabId"].as_u64().or_else(|| tab["id"].as_u64());
    if let Some(tab) = matching
        .iter()
        .find(|tab| id(tab) == remembered && remembered.is_some())
    {
        let label = tab["owner"].as_str().filter(|owner| !owner.is_empty());
        if label == Some(owner.as_str())
            || (label.is_none() && !tab["leased"].as_bool().unwrap_or(false))
        {
            return TabDecision::UseTab(remembered.unwrap());
        }
    }
    let mut candidates = matching
        .iter()
        .filter(|tab| tab["owner"].as_str() == Some(owner.as_str()))
        .filter_map(|tab| id(tab))
        .collect::<Vec<_>>();
    candidates.sort_unstable();
    candidates.dedup();
    match candidates.as_slice() {
        [] => TabDecision::CreateTab,
        [id] => TabDecision::ReclaimTab(*id),
        _ => TabDecision::Ambiguous(candidates),
    }
}

/// Key of a route's dedicated tab in the tab memory.
pub fn tab_key(route: &ChatRoute) -> String {
    format!("{} {}", route.browser_id, route.url_prefix)
}

pub fn tab_owner(route: &ChatRoute) -> String {
    format!("herder:browser-chat:{}", tab_key(route))
}

pub(super) fn pick_ambiguous(candidates: &[u64]) -> Option<u64> {
    candidates.iter().copied().min()
}

pub(crate) fn existing_lease_id<'a>(tabs: &'a Value, tab_id: u64, owner: &str) -> Option<&'a str> {
    tabs["leases"].as_array()?.iter().find(|lease| {
        lease["tabId"].as_u64() == Some(tab_id) && lease["owner"].as_str() == Some(owner)
    })?["leaseId"]
        .as_str()
        .filter(|id| !id.is_empty())
}
