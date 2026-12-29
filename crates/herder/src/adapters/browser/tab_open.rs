use super::{Config, page::call_mcp, port::Page, protocol::RpcError, tab_choice::{Intent, Scope, TabChoice, TabFact, resolve_tab, post_claim_matches}, tab_memory::TabMemory};
use serde_json::{Value, json};
use tokio::time::Duration;

pub(super) async fn open(config: &Config, intent: Intent<'_>) -> Result<Page, RpcError> {
    let create = matches!(intent, Intent::Anchor | Intent::Fresh | Intent::Read);
    resolve(config, intent, create, super::tab_capacity::WAIT, &[]).await
}

/// `held` lists tabs the caller keeps a page on: they are never evicted.
pub(super) async fn open_holding(config: &Config, intent: Intent<'_>, held: &[u64]) -> Result<Page, RpcError> {
    let create = matches!(intent, Intent::Anchor | Intent::Fresh | Intent::Read);
    resolve(config, intent, create, super::tab_capacity::WAIT, held).await
}

/// The same without polling a full profile, for retries inside one request.
pub(super) async fn open_now(config: &Config, intent: Intent<'_>, held: &[u64]) -> Result<Page, RpcError> {
    let create = matches!(intent, Intent::Anchor | Intent::Fresh | Intent::Read);
    resolve(config, intent, create, Duration::ZERO, held).await
}

pub(super) async fn existing_anchor(config: &Config) -> Result<Page, RpcError> {
    resolve(config, Intent::Anchor, false, super::tab_capacity::WAIT, &[]).await
}

pub(super) async fn list_tabs(config: &Config) -> Result<Value, RpcError> {
    let unbound = || { super::cause::note("no_bezbrowser_binding"); RpcError::Unavailable };
    let mcp = config.bezbrowser.clone().ok_or_else(unbound)?;
    let browser = config.browser_id.as_deref().ok_or_else(unbound)?;
    let listing = call_mcp(mcp, "browser_tabs", json!({"action":"list", "browserId":browser})).await.map_err(|_| { super::cause::note("browser_tabs_unreadable"); RpcError::Unavailable })?;
    if listing["browserId"].as_str().is_some_and(|id| id != browser) { return Err(RpcError::Identity); }
    Ok(listing)
}

pub(super) fn memory(config: &Config) -> Result<TabMemory, RpcError> {
    let browser = config.browser_id.as_deref().ok_or(RpcError::Unavailable)?;
    let namespace = config.bezbrowser_namespace.as_deref().ok_or(RpcError::Unavailable)?;
    let binding = super::drafts::DraftStore::target_binding("chatgpt", &config.scope, namespace, &config.identity.node_id, &config.identity.instance_id, browser);
    Ok(TabMemory::new(&config.home, &config.scope, binding))
}

fn choose(intent: &Intent<'_>, scope: &Scope<'_>, remembered: Option<u64>, facts: &[TabFact<'_>], labels: bool, allow_create: bool) -> TabChoice {
    let choice = resolve_tab(intent, scope, remembered, facts);
    if choice != TabChoice::Create { return choice; }
    if !labels {
        let candidate = match intent {
            Intent::Anchor => existing_home(facts, scope, remembered, labels),
            Intent::Conversation(remote) => facts.iter().find(|t| Some(t.id) == remembered && !t.leased
                && t.browser == scope.browser && t.origin == scope.origin && t.path == crate::adapters::chatgpt::dots::path(remote)).map(|t| t.id),
            _ => None,
        };
        if let Some(id) = candidate { return TabChoice::Exact(id); }
    }
    if allow_create && matches!(intent, Intent::Anchor | Intent::Fresh | Intent::Read) { TabChoice::Create } else { TabChoice::Reject }
}

async fn resolve(config: &Config, intent: Intent<'_>, allow_create: bool, wait: Duration, held: &[u64]) -> Result<Page, RpcError> {
    let mcp = config.bezbrowser.clone().ok_or(RpcError::Unavailable)?;
    let browser = config.browser_id.as_deref().ok_or(RpcError::Unavailable)?;
    let namespace = config.bezbrowser_namespace.as_deref().ok_or(RpcError::Unavailable)?;
    let route = match intent { Intent::Anchor => "anchor".to_owned(), Intent::Conversation(id) => format!("conversation/{id}"), Intent::Fresh => "fresh".to_owned(), Intent::Read => "read".to_owned() };
    let instance = if intent == Intent::Read { config.identity.instance_id.strip_suffix("-quick").unwrap_or(&config.identity.instance_id) } else { &config.identity.instance_id };
    let owner = "herder-chatgpt"; let route_key = format!("chatgpt:{}", super::drafts::DraftStore::target_binding("chatgpt", &config.scope, namespace, &config.identity.node_id, instance, &route));
    let memory = memory(config)?;
    let remembered = memory.remembered_tab(&route).map_err(|_| RpcError::Unavailable)?;
    // Each snapshot and create is serialized across native processes sharing a
    // profile. The guard is dropped while the profile is at capacity: failing
    // open may evict or wait, and neither may hold the lock.
    let scope = Scope { browser, origin: config.provider.origin(), owner: &route_key };
    let mut rounds = 0u8;
    // Set once the tabs of others filled the profile and nothing of ours could close: the create goes on anyway.
    let mut crowded_open = false;
    let (_guard, labels, tabs, choice) = loop {
        let guard = if allow_create { Some(create_guard(config, browser).await?) } else { None };
        let listing = list_tabs(config).await?;
        let labels = listing["routeLabelsVersion"].as_u64().is_some_and(|v| v >= 1);
        let tabs = listing["tabs"].as_array().cloned().ok_or(RpcError::Unavailable)?;
        let leases = listing["leases"].as_array().ok_or(RpcError::Unavailable)?;
        let parsed: Vec<_> = tabs.iter().filter_map(|tab| {
            let id = tab["tabId"].as_u64().or_else(|| tab["id"].as_u64())?;
            let raw = tab["url"].as_str()?;
            let url = reqwest::Url::parse(raw).ok()?;
            if !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() { return None; }
            Some((tab, id, url))
        }).collect();
        let origins: Vec<_> = parsed.iter().map(|(_, _, url)| url.origin().ascii_serialization()).collect();
        let facts: Vec<_> = parsed.iter().zip(&origins).map(|((tab, id, url), origin)| TabFact {
            id: *id, browser: tab["browserId"].as_str().unwrap_or(browser), origin, path: url.path(), owner: if labels { tab["routeKey"].as_str() } else { None },
            leased: tab["leased"].as_bool().unwrap_or(false) || leases.iter().any(|lease| lease["tabId"].as_u64() == Some(*id)),
        }).collect();
        let choice = choose(&intent, &scope, remembered, &facts, labels, allow_create);
        if choice == TabChoice::Reject && !allow_create { return Err(RpcError::Unavailable); }
        let recorded = super::tab_room::recorded(config, &memory);
        let room = room(&tabs, &recorded);
        let (chat, own) = counts(&tabs, &recorded);
        if choice == TabChoice::Create && room == Room::Reserve {
            crate::adapters::chatgpt::diag_emit(&format!("chatgpt tabs over the limit: {own} of ours, the reserve is used"));
        }
        if choice == TabChoice::Create && (room == Room::Full || (room == Room::Crowded && !crowded_open)) {
            rounds += 1;
            let crowded = room == Room::Crowded;
            drop(guard);
            // At the ceiling with few tabs of ours, only a tab of ours may close, and none is waited for.
            let made = if rounds > super::tab_capacity::LIMIT as u8 { Err(RpcError::TabAsk) }
                else { super::tab_room::make_room(config, &memory, if crowded { Duration::ZERO } else { wait }, held, crowded).await };
            match made {
                Err(RpcError::TabAsk) if crowded => {
                    crate::adapters::chatgpt::diag_emit(&format!("chatgpt tabs at the ceiling: {chat} open, {own} of ours (below the limit of {}): the tabs of others stay and ours opens anyway", super::tab_capacity::LIMIT));
                    crowded_open = true;
                }
                other => other?,
            }
            continue;
        }
        break (guard, labels, tabs, choice);
    };
    if !labels && let TabChoice::Exact(id) = choice {
        let mut page = Page::verified_bezbrowser(config, Some(&format!("bezbrowser-tab-{id}"))).await?;
        let valid = match intent {
            Intent::Conversation(remote) => page.on_route(config.provider, remote).await.unwrap_or(false),
            _ => page.connection().location().await.is_ok_and(|v| v["href"] == "https://chatgpt.com/"),
        };
        if !valid {
            page.release().await;
            return Err(RpcError::Identity);
        }
        page.connection().mark_reusable();
        return Ok(page);
    }
    let target = match choice { TabChoice::Exact(id) | TabChoice::Claim(id) => Some(format!("bezbrowser-tab-{id}")), TabChoice::Create => None, TabChoice::Reject => return Err(RpcError::Identity) };
    let expected = match &choice { TabChoice::Exact(id) | TabChoice::Claim(id) => { let tab = tabs.iter().find(|tab| tab["tabId"].as_u64().or_else(|| tab["id"].as_u64()) == Some(*id)).ok_or(RpcError::Unavailable)?; Some(json!({"windowId":tab["windowId"].as_u64().ok_or(RpcError::Unavailable)?,"routeKey":route_key})) }, _ => None };
    let expected_window = expected.as_ref().and_then(|v| v["windowId"].as_u64());
    let mut page = Page::verified_bezbrowser_owner(config, target.as_deref(), Some(owner), expected).await?;
    let created = target.is_none();
    let verified = async {
        page.verify_scope(config).await?;
        match intent {
            Intent::Conversation(id) if !page.on_route(config.provider, id).await? => Err(RpcError::Identity),
            Intent::Anchor if !created => {
                let location = page.connection().location().await.map_err(|_| RpcError::Unavailable)?;
                if location["origin"] == Value::String(config.provider.origin().into()) && location["path"] == "/" { Ok(()) } else { Err(RpcError::Identity) }
            }
            _ => Ok(()),
        }
    }.await;
    if let Err(error) = verified {
        if created { page.close_created().await; } else { page.release().await; }
        return Err(error);
    }
    let label_result = async {
    if labels && intent != Intent::Fresh {
        let current = call_mcp(mcp.clone(), "browser_tabs", json!({"action":"list","browserId":browser})).await.map_err(|_| RpcError::Unavailable)?;
        let id = page.target().strip_prefix("bezbrowser-tab-").and_then(|v| v.parse::<u64>().ok()).ok_or(RpcError::Unavailable)?;
        let tab = current["tabs"].as_array().and_then(|tabs| tabs.iter().find(|tab| tab["tabId"].as_u64().or_else(|| tab["id"].as_u64()) == Some(id))).ok_or(RpcError::Identity)?;
        if created {
            let lease = page.connection().owned_hint_lease(std::time::Instant::now()).ok_or(RpcError::Unavailable)?;
            let window = tab["windowId"].as_u64().ok_or(RpcError::Unavailable)?;
            let set = |lease_id: String| call_mcp(mcp.clone(), "browser_tab_label_set", json!({"browserId":browser,"tabId":id,"windowId":window,"leaseId":lease_id,"routeKey":route_key}));
            let mut result = set(lease.lease_id).await;
            if !result.as_ref().is_ok_and(|v| v["bound"] == true) {
                // The lease of a tab created blank has no origin yet: take the tab again under the loaded page and repeat once.
                crate::adapters::chatgpt::diag_emit(&format!("chatgpt route label refused ({:?}): the tab is claimed again and the label repeated once", result.as_ref().err()));
                if page.connection().reclaim_after_load(config.provider.origin()).await.is_ok() && let Some(lease) = page.owned_hint_lease(std::time::Instant::now()) {
                    result = set(lease.lease_id).await;
                }
            }
            // Fail open: the label is a convenience (the tab is remembered by its id as well); a tab that cannot be labelled is
            // still our own fresh tab, so the work goes on with a warning instead of refusing every read and send.
            if !result.is_ok_and(|v| v["bound"] == true) {
                crate::adapters::chatgpt::diag_emit("chatgpt route label not bound after a second try: the fresh tab is used without it");
            }
        } else {
            let url = reqwest::Url::parse(tab["url"].as_str().ok_or(RpcError::Identity)?).map_err(|_| RpcError::Identity)?;
            if !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() { return Err(RpcError::Identity); }
            let origin = url.origin().ascii_serialization();
            let fact = TabFact { id, browser: tab["browserId"].as_str().unwrap_or(browser), origin: &origin, path: url.path(), owner: tab["routeKey"].as_str(), leased: true };
            if !post_claim_matches(&intent, &scope, &fact, expected_window.ok_or(RpcError::Identity)?, tab["windowId"].as_u64()) { return Err(RpcError::Identity); }
        }
    }
    Ok(())
    }.await;
    if let Err(error) = label_result {
        if created && intent == Intent::Read {
            // A verified fresh read tab must still work if the optional label lookup races the listing.
            crate::adapters::chatgpt::diag_emit("chatgpt read tab label unavailable; using the verified tab without it");
        } else {
            if created { page.close_created().await; } else { page.release().await; }
            return Err(error);
        }
    }
    page.connection().mark_reusable();
    if !matches!(intent, Intent::Fresh | Intent::Read) {
        let id = page.target().strip_prefix("bezbrowser-tab-").and_then(|v| v.parse().ok()).ok_or(RpcError::Unavailable)?;
        if memory.remember_tab(&route, id).is_err() { page.release().await; return Err(RpcError::Unavailable); }
    }
    Ok(page)
}

/// A profile never holds more ChatGPT tabs than this, whoever owns them.
pub(super) const HARD_CEILING: usize = 20;
/// Tabs beyond `tab_capacity::LIMIT` that a create may use: the anchor and the working tab.
pub(super) const RESERVE: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Room {
    Free,
    /// Over our own limit but inside the reserve: a create goes on, with a warning.
    Reserve,
    /// At the ceiling, but the tabs of others fill it and ours are below the limit (live 29.12: 11 stale home tabs of
    /// others refused every send). A tab of ours that may close goes first; else the create goes on, with a warning.
    Crowded,
    Full,
}

/// Pure. Every ChatGPT tab, and those that are ours: a route label or one of herder's own records (`recorded`).
pub(super) fn counts(tabs: &[Value], recorded: &std::collections::HashSet<u64>) -> (usize, usize) {
    let chat = tabs.iter().filter(|tab| tab["url"].as_str().and_then(|s| reqwest::Url::parse(s).ok()).is_none_or(|url| url.host_str() == Some("chatgpt.com"))).count();
    let own = tabs.iter().filter(|tab| tab["routeKey"].as_str().is_some_and(|key| !key.is_empty())
        || tab["tabId"].as_u64().or_else(|| tab["id"].as_u64()).is_some_and(|id| recorded.contains(&id))).count();
    (chat, own)
}

/// Pure. Only tabs of ours count against the limit: a tab of the owner's or one nobody can prove ours must not stop a
/// chat from being created or sent to. The ceiling counts every ChatGPT tab, but stops a create only when ours fill the limit.
pub(super) fn room(tabs: &[Value], recorded: &std::collections::HashSet<u64>) -> Room {
    let (chat, own) = counts(tabs, recorded);
    // The limit and its reserve count route labels only, as before; herder's records decide only whether a full
    // profile is ours to clear (`Full`) or filled by others (`Crowded`).
    let labelled = counts(tabs, &std::collections::HashSet::new()).1;
    let limit = super::tab_capacity::LIMIT;
    if labelled >= limit + RESERVE || (chat >= HARD_CEILING && own >= limit) { Room::Full }
    else if chat >= HARD_CEILING { Room::Crowded }
    else if labelled >= limit { Room::Reserve } else { Room::Free }
}

pub(super) fn below_limit(tabs: &[Value], recorded: &std::collections::HashSet<u64>) -> bool {
    room(tabs, recorded) != Room::Full
}

async fn create_guard(config: &Config, browser: &str) -> Result<std::fs::File, RpcError> {
    use std::os::unix::fs::OpenOptionsExt;
    let uid = unsafe { libc::geteuid() };
    let root = if cfg!(test) { config.home.clone() } else { std::path::PathBuf::from(format!("/run/user/{uid}")) };
    let digest = <sha2::Sha256 as sha2::Digest>::digest(browser);
    let path = root.join(format!("herder-{:x?}.lock", &digest[..16]));
    let file = std::fs::OpenOptions::new().write(true).create(true).truncate(false).mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path).map_err(|_| { super::cause::note("tab_create_queue_timeout"); RpcError::Unavailable })?;
    // A parallel create queues behind the one holding the guard (a snapshot plus one tab create).
    let until = tokio::time::Instant::now() + super::sessions::lease_wait::QUEUE_WAIT;
    super::sessions::lease_wait::acquire(until, || file.try_lock().map_err(std::io::Error::from)).await.map_err(|_| { super::cause::note("tab_create_queue_timeout"); RpcError::Unavailable })?;
    Ok(file)
}

fn existing_home(tabs: &[TabFact<'_>], scope: &Scope<'_>, remembered: Option<u64>, labels: bool) -> Option<u64> {
    if labels { return None; }
    let mut homes = tabs.iter().filter(|t| t.browser == scope.browser && t.origin == scope.origin && t.path == "/" && !t.leased && remembered.is_none_or(|id| id == t.id));
    let first = homes.next()?;
    homes.next().is_none().then_some(first.id)
}

#[cfg(test)]
mod tests {
    #[test]
    fn table_a_create_is_refused_only_at_the_ceiling_or_beyond_our_own_reserve() {
        let tab = |i: usize, own: bool| -> Value {
            if own { json!({"tabId": i, "url": format!("https://chatgpt.com/c/{i}"), "routeKey": format!("chatgpt:{i}")}) } else { json!({"tabId": i, "url": format!("https://chatgpt.com/c/{i}")}) }
        };
        let limit = super::super::tab_capacity::LIMIT;
        let mix = |foreign: usize, own: usize| -> Vec<Value> {
            let mut tabs: Vec<Value> = (0..foreign).map(|i| tab(i, false)).chain((0..own).map(|i| tab(100 + i, true))).collect();
            tabs.push(json!({"tabId": 999, "url": "chrome://newtab/"}));
            tabs
        };
        for (foreign, own, expected) in [
            (0, 0, Room::Free), (11, 0, Room::Free), (12, 0, Room::Free), (19, 0, Room::Free), (20, 0, Room::Crowded),
            (0, limit - 1, Room::Free), (0, limit, Room::Reserve), (0, limit + 1, Room::Reserve), (0, limit + RESERVE, Room::Full),
            (6, limit, Room::Reserve), (6, limit + RESERVE, Room::Full), (limit, 0, Room::Free),
            // Live 29.12: 11 home tabs of others and 9 of ours fill the ceiling; ours below the limit, a send goes on.
            (11, 9, Room::Crowded), (HARD_CEILING - limit + 1, limit - 1, Room::Crowded), (HARD_CEILING - limit, limit, Room::Full),
        ] {
            assert_eq!(room(&mix(foreign, own), &std::collections::HashSet::new()), expected, "{foreign} foreign, {own} own");
        }
    }

    #[test]
    fn table_a_tab_herder_s_records_name_counts_as_ours_without_a_label() {
        let tabs: Vec<Value> = (0..HARD_CEILING as u64).map(|i| json!({"tabId": i, "url": format!("https://chatgpt.com/c/{i}")})).collect();
        let limit = super::super::tab_capacity::LIMIT as u64;
        for (recorded, expected) in [(0, Room::Crowded), (limit - 1, Room::Crowded), (limit, Room::Full)] {
            let recorded: std::collections::HashSet<u64> = (0..recorded).collect();
            assert_eq!(room(&tabs, &recorded), expected, "{} recorded", recorded.len());
        }
    }

    #[test]
    fn legacy_conversation_requires_exact_memory_and_cannot_create() {
        let scope = Scope { browser: "b", origin: "https://chatgpt.com", owner: "key" };
        for (remembered, leased, labels, expected) in [
            (Some(9), false, false, TabChoice::Exact(9)), (Some(8), false, false, TabChoice::Reject),
            (Some(9), true, false, TabChoice::Reject), (Some(9), false, true, TabChoice::Reject),
        ] {
            let tab = TabFact { browser: "b", origin: scope.origin, path: "/c/a", id: 9, owner: None, leased };
            assert_eq!(choose(&Intent::Conversation("a"), &scope, remembered, &[tab], labels, false), expected);
        }
        assert_eq!(choose(&Intent::Anchor, &scope, None, &[], false, false), TabChoice::Reject);
    }
    #[test]
    fn the_ceiling_counts_all_chatgpt_tabs_even_with_queries() {
        let none = std::collections::HashSet::new();
        let mut tabs = vec![json!({"url":"https://chatgpt.com/?model=x"}); HARD_CEILING - 1];
        tabs.push(json!({"url":"https://example.org/"}));
        assert!(below_limit(&tabs, &none));
        tabs.push(json!({"url":"https://chatgpt.com/c/abc"}));
        // At the ceiling, but none of these tabs is ours: they do not stop a create (live 29.12).
        assert_eq!(room(&tabs, &none), Room::Crowded);
        let ours = json!({"url":"https://chatgpt.com/c/ours","routeKey":"chatgpt:ours"});
        tabs.iter_mut().take(super::super::tab_capacity::LIMIT).for_each(|tab| *tab = ours.clone());
        assert!(!below_limit(&tabs, &none));
    }
    #[test]
    fn legacy_reader_requires_a_unique_unleased_home() {
        let scope = Scope { browser: "b", origin: "https://chatgpt.com", owner: "key" };
        for (leased, labels, remembered, expected) in [(false,false,None,Some(9)),(true,false,None,None),(false,true,None,None),(false,false,Some(4),None)] {
            let tab = TabFact { browser: "b", origin: scope.origin, path: "/", id: 9, owner: None, leased };
            assert_eq!(existing_home(&[tab], &scope, remembered, labels), expected);
        }
    }
    use super::*;
    use crate::{adapters::{browser::{sessions::Sessions, Provider}, cdp::CdpTargetIdentity}, application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError}};
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct Fake { calls: Mutex<Vec<(String, Value)>>, legacy: bool, invalidated: bool, fail_after_claim: Option<&'static str>, fail_label: bool, label_needs_claim: bool, busy: bool, lost: std::sync::atomic::AtomicBool }
    impl BrowserMcp for Fake {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            crate::adapters::browser::schema_check::assert_valid(tool, &args);
            let mut calls = self.calls.lock().unwrap();
            calls.push((tool.into(), args.clone()));
            if tool == "browser_cdp" && self.lost.swap(false, std::sync::atomic::Ordering::Relaxed) {
                return Err(ParentSinkError { code: "browser_chat_tool_error", message: "TAB_NOT_FOUND".into(), retry_at: None, retry_after_ms: None });
            }
            let claimed = calls.iter().any(|(t, _)| t == "browser_tab_claim");
            if claimed && self.fail_after_claim == Some("list") && tool == "browser_tabs" && args["action"] == "list" { return Err(ParentSinkError::unknown("fixture")); }
            Ok(match tool {
                "browser_tabs" if args["action"] == "list" => {
                    if self.fail_after_claim == Some("capacity") {
                        // Labelled by another automation: they count against the ceiling, yet herder may not close them.
                        let tabs: Vec<_> = (1..=HARD_CEILING as u64).map(|id| json!({"tabId":id,"windowId":7,"url":"https://chatgpt.com/c/other","routeKey":"codex:other"})).collect();
                        return Ok(json!({"browserId":args["browserId"],"tabs":tabs,"leases":[]}));
                    }
                    let created = calls.iter().any(|(t, a)| t == "browser_tabs" && a["action"] == "create");
                    let key = calls.iter().find(|(t, _)| t == "browser_tab_label_set").map(|(_, a)| a["routeKey"].clone());
                    let mut result = json!({"browserId":args["browserId"],"tabs":if created { vec![json!({"tabId":9,"windowId":if claimed && self.fail_after_claim == Some("window") { 8 } else { 7 },"url":if claimed && self.fail_after_claim == Some("path") { "https://chatgpt.com/c/other" } else { "https://chatgpt.com/" },"routeKey":if self.invalidated || (claimed && self.fail_after_claim == Some("label")) { None } else { key }})] } else { vec![] },"leases":if self.busy && created { vec![json!({"tabId":9})] } else { vec![] }});
                    if !self.legacy { result["routeLabelsVersion"] = json!(1); } result
                }
                "browser_tabs" if args["action"] == "create" => json!({"tab":{"tabId":9},"lease":{"leaseId":"lease"},"sessionId":"session"}),
                "browser_tab_claim" => json!({"lease":{"leaseId":"lease"},"sessionId":"session"}),
                "browser_tab_label_set" if self.label_needs_claim && !claimed => return Err(ParentSinkError { code: "browser_chat_tool_error", message: "LEASE_REQUIRED".into(), retry_at: None, retry_after_ms: None }),
                "browser_tab_label_set" => json!({"bound":!self.fail_label}),
                "browser_tab_release" => Value::Null,
                // The network script is not armed in these fixtures: the flow stays as it was.
                "browser_script_save" | "browser_script_delete" => json!({"armed": false}),
                "browser_script_list" => json!({"value": []}),
                "browser_script_events" => json!({"events": [], "next": 0}),
                "browser_tabs" if args["action"] == "close" => json!({"closed":true}),
                "browser_cdp" if args["method"] == "Runtime.evaluate" => {
                    let expression = args["params"]["expression"].as_str().unwrap();
                    let value = if expression.contains("herder.reserved") { json!(true) } else if expression.contains("location.pathname") { json!({"origin":"https://chatgpt.com","path":"/","href":"https://chatgpt.com/"}) } else { json!({"origin":"https://chatgpt.com","scope":"a".repeat(64)}) };
                    json!({"result":{"value":value}})
                }
                "browser_cdp" => json!({}),
                _ => panic!("unexpected call {tool}: {args}"),
            })
        }
    }

    /// Leases are counted per browser for the whole process, so tests running at once must not share one.
    fn profile(home: &std::path::Path) -> String {
        home.file_name().unwrap().to_str().unwrap().trim_start_matches('.').into()
    }

    #[tokio::test]
    async fn full_profile_fails_open_by_probing_every_tab_then_asking() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake { fail_after_claim: Some("capacity"), ..Fake::default() });
        let config = Config {
            provider: Provider::ChatGpt,
            identity: CdpTargetIdentity {
                node_id: "node".into(), instance_id: "instance".into(),
                browser_context_id: profile(home.path()), target_id: "bezbrowser-anchor".into(),
            },
            endpoint: "https://chatgpt.com".into(), scope: "a".repeat(64), origin_port: None,
            extension: None, browser_id: Some(profile(home.path())), bezbrowser_namespace: Some("binding".into()),
            bezbrowser_legacy_namespace: None, bezbrowser: Some(fake.clone()),
            home: home.path().into(), cwd: home.path().into(),
        };
        let err = open_now(&config, Intent::Fresh, &[]).await.err().unwrap();
        assert_eq!(err, RpcError::TabAsk);
        let calls = fake.calls.lock().unwrap();
        assert_eq!(calls.iter().filter(|(tool, _)| *tool == "browser_tab_claim").count(), HARD_CEILING, "every tab was probed under a lease");
        assert!(calls.iter().filter(|(tool, _)| *tool == "browser_tab_release").count() >= HARD_CEILING, "every probe released its lease");
        assert!(calls.iter().all(|(tool, args)| tool != "browser_tabs" || args["action"] == "list"), "nothing was created or closed");
    }

    #[tokio::test]
    async fn create_replaces_a_missing_anchor_before_recording_a_draft() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake { legacy: true, ..Fake::default() });
        let config = Config {
            provider: Provider::ChatGpt,
            identity: CdpTargetIdentity {
                node_id: "node".into(), instance_id: "instance".into(),
                browser_context_id: profile(home.path()), target_id: "bezbrowser-anchor".into(),
            },
            endpoint: "https://chatgpt.com".into(), scope: "a".repeat(64), origin_port: None,
            extension: None, browser_id: Some(profile(home.path())), bezbrowser_namespace: Some("binding".into()),
            bezbrowser_legacy_namespace: None, bezbrowser: Some(fake.clone()),
            home: home.path().into(), cwd: home.path().into(),
        };
        let mut sessions = Sessions::open(&config).await.unwrap();
        fake.lost.store(true, std::sync::atomic::Ordering::Relaxed);
        sessions.create(&config, "fixture").await.unwrap();
        let calls = fake.calls.lock().unwrap();
        assert_eq!(calls.iter().filter(|(t, a)| t == "browser_tabs" && a["action"] == "create").count(), 2);
        assert!(!calls.iter().any(|(t, a)| t == "browser_tabs" && a["action"] == "close"));
    }

    #[tokio::test]
    async fn create_replaces_a_missing_anchor_when_routes_are_labelled() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake { ..Fake::default() });
        let config = Config {
            provider: Provider::ChatGpt,
            identity: CdpTargetIdentity {
                node_id: "node".into(), instance_id: "instance".into(),
                browser_context_id: profile(home.path()), target_id: "bezbrowser-anchor".into(),
            },
            endpoint: "https://chatgpt.com".into(), scope: "a".repeat(64), origin_port: None,
            extension: None, browser_id: Some(profile(home.path())), bezbrowser_namespace: Some("binding".into()),
            bezbrowser_legacy_namespace: None, bezbrowser: Some(fake.clone()),
            home: home.path().into(), cwd: home.path().into(),
        };
        let mut sessions = Sessions::open(&config).await.unwrap();
        fake.lost.store(true, std::sync::atomic::Ordering::Relaxed);
        sessions.create(&config, "fixture").await.unwrap();
        let calls = fake.calls.lock().unwrap();
        assert_eq!(calls.iter().filter(|(t, a)| t == "browser_tabs" && a["action"] == "create").count(), 2);
        assert!(!calls.iter().any(|(t, a)| t == "browser_tabs" && a["action"] == "close"));
    }

    #[tokio::test]
    async fn restart_reuses_anchor_without_closing_it() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake::default());
        let config = Config { provider: Provider::ChatGpt, identity: CdpTargetIdentity { node_id:"node".into(), instance_id:"instance".into(), browser_context_id:profile(home.path()), target_id:"bezbrowser-anchor".into() }, endpoint:"https://chatgpt.com".into(), scope:"a".repeat(64), origin_port:None, extension:None, browser_id:Some(profile(home.path())), bezbrowser_namespace:Some("binding".into()), bezbrowser_legacy_namespace:None, bezbrowser:Some(fake.clone()), home:home.path().into(), cwd:home.path().into() };
        Sessions::open(&config).await.unwrap().close().await;
        Sessions::open(&config).await.unwrap().close().await;
        let calls = fake.calls.lock().unwrap();
        assert_eq!(calls.iter().filter(|(tool, args)| tool == "browser_tabs" && args["action"] == "create").count(), 1);
        assert_eq!(calls.iter().filter(|(tool, args)| tool == "browser_tab_claim" && args["tabId"] == 9).count(), 1);
        assert_eq!(calls.iter().filter(|(tool, _)| tool == "browser_tab_release").count(), 2);
        assert!(!calls.iter().any(|(tool, args)| tool == "browser_tabs" && args["action"] == "close"));
    }

    #[tokio::test]
    async fn legacy_reuses_verified_memory_but_invalidated_labels_do_not() {
        for (legacy, invalidated) in [(true, false), (false, true)] {
            let home = tempfile::tempdir().unwrap();
            let fake = Arc::new(Fake { legacy, invalidated, ..Default::default() });
            let config = Config { provider: Provider::ChatGpt, identity: CdpTargetIdentity { node_id:"node".into(), instance_id:"instance".into(), browser_context_id:profile(home.path()), target_id:"bezbrowser-anchor".into() }, endpoint:"https://chatgpt.com".into(), scope:"a".repeat(64), origin_port:None, extension:None, browser_id:Some(profile(home.path())), bezbrowser_namespace:Some("binding".into()), bezbrowser_legacy_namespace:None, bezbrowser:Some(fake.clone()), home:home.path().into(), cwd:home.path().into() };
            Sessions::open(&config).await.unwrap().close().await;
            Sessions::open(&config).await.unwrap().close().await;
            let calls = fake.calls.lock().unwrap();
            assert_eq!(calls.iter().filter(|(t, a)| t == "browser_tabs" && a["action"] == "create").count(), if legacy { 1 } else { 2 });
            assert_eq!(calls.iter().any(|(t, _)| t == "browser_tab_claim"), legacy);
            assert!(!calls.iter().any(|(t, a)| t == "browser_tabs" && a["action"] == "close"));
        }
    }

    #[tokio::test]
    async fn conditional_claim_failures_release_without_closing() {
        for failure in ["list", "window", "path", "label"] {
            let home = tempfile::tempdir().unwrap();
            let fake = Arc::new(Fake { fail_after_claim: Some(failure), ..Default::default() });
            let config = Config { provider: Provider::ChatGpt, identity: CdpTargetIdentity { node_id:"node".into(), instance_id:"instance".into(), browser_context_id:profile(home.path()), target_id:"bezbrowser-anchor".into() }, endpoint:"https://chatgpt.com".into(), scope:"a".repeat(64), origin_port:None, extension:None, browser_id:Some(profile(home.path())), bezbrowser_namespace:Some("binding".into()), bezbrowser_legacy_namespace:None, bezbrowser:Some(fake.clone()), home:home.path().into(), cwd:home.path().into() };
            Sessions::open(&config).await.unwrap().close().await;
            assert!(Sessions::open(&config).await.is_err(), "{failure}");
            let calls = fake.calls.lock().unwrap();
            assert_eq!(calls.iter().filter(|(tool, _)| tool == "browser_tab_release").count(), 2, "{failure}");
            assert!(!calls.iter().any(|(tool, args)| tool == "browser_tabs" && args["action"] == "close"), "{failure}");
            let claim = calls.iter().find(|(tool, _)| tool == "browser_tab_claim").unwrap();
            assert_eq!(claim.1["expectedRoute"]["windowId"], 7);
            assert!(claim.1["expectedRoute"]["routeKey"].is_string());
            assert!(claim.1.get("leaseId").is_none() && claim.1.get("force").is_none());
        }
    }

    fn config_with(fake: Arc<Fake>, home: &std::path::Path) -> Config {
        Config { provider: Provider::ChatGpt, identity: CdpTargetIdentity { node_id:"node".into(), instance_id:"instance".into(), browser_context_id:profile(home), target_id:"bezbrowser-anchor".into() }, endpoint:"https://chatgpt.com".into(), scope:"a".repeat(64), origin_port:None, extension:None, browser_id:Some(profile(home)), bezbrowser_namespace:Some("binding".into()), bezbrowser_legacy_namespace:None, bezbrowser:Some(fake), home:home.into(), cwd:home.into() }
    }

    fn count(fake: &Fake, tool: &str, action: Option<&str>) -> usize {
        fake.calls.lock().unwrap().iter().filter(|(t, a)| t == tool && action.is_none_or(|x| a["action"] == x)).count()
    }

    #[tokio::test]
    async fn a_label_that_cannot_be_bound_does_not_stop_the_work() {
        // Fail open (24.12): the fresh tab is used without the label, tried twice, and never closed for it.
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake { fail_label: true, ..Default::default() });
        let sessions = Sessions::open(&config_with(fake.clone(), home.path())).await;
        assert!(sessions.is_ok());
        assert_eq!(count(&fake, "browser_tab_label_set", None), 2);
        assert_eq!(count(&fake, "browser_tabs", Some("close")), 0);
    }

    #[tokio::test]
    async fn a_tab_created_blank_is_claimed_again_when_the_bridge_wants_a_lease_at_the_loaded_origin() {
        // Live 24.12: `browser_tab_label_set` answered LEASE_REQUIRED to the lease of a tab created at about:blank.
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake { label_needs_claim: true, ..Default::default() });
        assert!(Sessions::open(&config_with(fake.clone(), home.path())).await.is_ok());
        let calls = fake.calls.lock().unwrap();
        let labels: Vec<_> = calls.iter().enumerate().filter(|(_, (t, _))| t == "browser_tab_label_set").map(|(i, _)| i).collect();
        assert_eq!(labels.len(), 2);
        assert!(calls[labels[0]..labels[1]].iter().any(|(t, _)| t == "browser_tab_claim"), "claimed again between the two tries");
        assert!(calls.iter().all(|(t, a)| !(t == "browser_tabs" && a["action"] == "close")));
    }

    #[tokio::test]
    async fn busy_labelled_tab_is_never_claimed_or_duplicated() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake { busy:true, ..Default::default() });
        let config = Config { provider: Provider::ChatGpt, identity: CdpTargetIdentity { node_id:"node".into(), instance_id:"instance".into(), browser_context_id:profile(home.path()), target_id:"bezbrowser-anchor".into() }, endpoint:"https://chatgpt.com".into(), scope:"a".repeat(64), origin_port:None, extension:None, browser_id:Some(profile(home.path())), bezbrowser_namespace:Some("binding".into()), bezbrowser_legacy_namespace:None, bezbrowser:Some(fake.clone()), home:home.path().into(), cwd:home.path().into() };
        Sessions::open(&config).await.unwrap().close().await;
        assert!(Sessions::open(&config).await.is_err());
        let calls = fake.calls.lock().unwrap();
        assert_eq!(calls.iter().filter(|(t, a)| t == "browser_tabs" && a["action"] == "create").count(), 1);
        assert!(!calls.iter().any(|(t, _)| t == "browser_tab_claim"));
    }
}
