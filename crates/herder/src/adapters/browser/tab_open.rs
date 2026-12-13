use super::{Config, page::call_mcp, port::Page, protocol::RpcError, tab_choice::{Intent, Scope, TabChoice, TabFact, resolve_tab, post_claim_matches}, tab_memory::TabMemory};
use serde_json::{Value, json};

pub(super) async fn open(config: &Config, intent: Intent<'_>) -> Result<Page, RpcError> {
    resolve(config, intent, true).await
}

pub(super) async fn existing_anchor(config: &Config) -> Result<Page, RpcError> {
    resolve(config, Intent::Anchor, false).await
}

async fn resolve(config: &Config, intent: Intent<'_>, allow_create: bool) -> Result<Page, RpcError> {
    let mcp = config.bezbrowser.clone().ok_or(RpcError::Unavailable)?;
    let browser = config.browser_id.as_deref().ok_or(RpcError::Unavailable)?;
    let namespace = config.bezbrowser_namespace.as_deref().ok_or(RpcError::Unavailable)?;
    let binding = super::drafts::DraftStore::target_binding("chatgpt", &config.scope, namespace, &config.identity.node_id, &config.identity.instance_id, browser);
    let route = match intent { Intent::Anchor => "anchor".to_owned(), Intent::Conversation(id) => format!("conversation/{id}"), Intent::Fresh => "fresh".to_owned(), Intent::Pinned(id) => format!("pinned/{id}") };
    let owner = "herder-chatgpt"; let route_key = format!("chatgpt:{}", super::drafts::DraftStore::target_binding("chatgpt", &config.scope, namespace, &config.identity.node_id, &config.identity.instance_id, &route));
    let memory = TabMemory::new(&config.home, &config.scope, binding);
    let remembered = memory.remembered_tab(&route).map_err(|_| RpcError::Unavailable)?;
    let listing = call_mcp(mcp.clone(), "browser_tabs", json!({"action":"list", "browserId":browser})).await.map_err(|_| RpcError::Unavailable)?;
    let labels = listing["routeLabelsVersion"].as_u64().is_some_and(|v| v >= 1);
    if listing["browserId"].as_str().is_some_and(|id| id != browser) { return Err(RpcError::Identity); }
    let tabs = listing["tabs"].as_array().ok_or(RpcError::Unavailable)?;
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
    let scope = Scope { browser, origin: config.provider.origin(), owner: &route_key };
    let choice = resolve_tab(&intent, &scope, remembered, &facts);
    if !allow_create && choice == TabChoice::Create {
        let id = existing_home(&facts, &scope, remembered, labels).ok_or(RpcError::Unavailable)?;
        let mut page = Page::verified_bezbrowser(config, Some(&format!("bezbrowser-tab-{id}"))).await?;
        let location = page.connection().location().await;
        if !location.is_ok_and(|v| v["href"] == "https://chatgpt.com/") {
            page.release().await;
            return Err(RpcError::Identity);
        }
        page.connection().mark_reusable();
        return Ok(page);
    }
    let target = match choice { TabChoice::Exact(id) | TabChoice::Claim(id) => Some(format!("bezbrowser-tab-{id}")), TabChoice::Create => None, TabChoice::Reject => return Err(RpcError::Identity) };
    let expected = match &choice { TabChoice::Exact(id) | TabChoice::Claim(id) => { let tab = tabs.iter().find(|tab| tab["tabId"].as_u64().or_else(|| tab["id"].as_u64()) == Some(*id)).ok_or(RpcError::Unavailable)?; Some(json!({"windowId":tab["windowId"].as_u64().ok_or(RpcError::Unavailable)?,"routeKey":route_key})) }, _ => None };
    let expected_window = expected.as_ref().and_then(|v| v["windowId"].as_u64());
    let (mut page, created) = match Page::verified_bezbrowser_owner(config, target.as_deref(), Some(owner), expected).await {
        Err(RpcError::Missing) if allow_create && target.is_some() => (Page::verified_bezbrowser_owner(config, None, Some(owner), None).await?, true),
        result => (result?, target.is_none()),
    };
    if let Intent::Conversation(id) = intent && created && let Err(error) = page.open_conversation(id).await {
        page.close_created().await;
        return Err(error);
    }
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
    if labels {
        let current = call_mcp(mcp.clone(), "browser_tabs", json!({"action":"list","browserId":browser})).await.map_err(|_| RpcError::Unavailable)?;
        let id = page.target().strip_prefix("bezbrowser-tab-").and_then(|v| v.parse::<u64>().ok()).ok_or(RpcError::Unavailable)?;
        let tab = current["tabs"].as_array().and_then(|tabs| tabs.iter().find(|tab| tab["tabId"].as_u64().or_else(|| tab["id"].as_u64()) == Some(id))).ok_or(RpcError::Identity)?;
        if created {
            let lease = page.connection().owned_hint_lease(std::time::Instant::now()).ok_or(RpcError::Unavailable)?;
            let window = tab["windowId"].as_u64().ok_or(RpcError::Unavailable)?;
            let result = call_mcp(mcp, "browser_tab_label_set", json!({"browserId":browser,"tabId":id,"windowId":window,"leaseId":lease.lease_id,"routeKey":route_key})).await;
            if !result.is_ok_and(|v| v["bound"] == true) { return Err(RpcError::Unavailable); }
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
    if let Err(error) = label_result { if created { page.close_created().await; } else { page.release().await; } return Err(error); }
    if labels { page.connection().mark_reusable(); }
    if !matches!(intent, Intent::Fresh | Intent::Pinned(_)) {
        let id = page.target().strip_prefix("bezbrowser-tab-").and_then(|v| v.parse().ok()).ok_or(RpcError::Unavailable)?;
        if memory.remember_tab(&route, id).is_err() { page.release().await; return Err(RpcError::Unavailable); }
    }
    Ok(page)
}

fn existing_home(tabs: &[TabFact<'_>], scope: &Scope<'_>, remembered: Option<u64>, labels: bool) -> Option<u64> {
    if labels { return None; }
    let mut homes = tabs.iter().filter(|t| t.browser == scope.browser && t.origin == scope.origin && t.path == "/" && !t.leased);
    let first = homes.next()?;
    (homes.next().is_none() && remembered.is_none_or(|id| id == first.id)).then_some(first.id)
}

#[cfg(test)]
mod tests {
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
    struct Fake { calls: Mutex<Vec<(String, Value)>>, legacy: bool, invalidated: bool, fail_after_claim: Option<&'static str>, fail_label: bool, busy: bool, lost: std::sync::atomic::AtomicBool }
    impl BrowserMcp for Fake {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            let mut calls = self.calls.lock().unwrap();
            calls.push((tool.into(), args.clone()));
            if tool == "browser_cdp" && self.lost.swap(false, std::sync::atomic::Ordering::Relaxed) {
                return Err(ParentSinkError { code: "browser_chat_tool_error", message: "TAB_NOT_FOUND".into(), retry_at: None });
            }
            let claimed = calls.iter().any(|(t, _)| t == "browser_tab_claim");
            if claimed && self.fail_after_claim == Some("list") && tool == "browser_tabs" && args["action"] == "list" { return Err(ParentSinkError::unknown("fixture")); }
            Ok(match tool {
                "browser_tabs" if args["action"] == "list" => {
                    let created = calls.iter().any(|(t, a)| t == "browser_tabs" && a["action"] == "create");
                    let key = calls.iter().find(|(t, _)| t == "browser_tab_label_set").map(|(_, a)| a["routeKey"].clone());
                    let mut result = json!({"browserId":"profile","tabs":if created { vec![json!({"tabId":9,"windowId":if claimed && self.fail_after_claim == Some("window") { 8 } else { 7 },"url":if claimed && self.fail_after_claim == Some("path") { "https://chatgpt.com/c/other" } else { "https://chatgpt.com/" },"routeKey":if self.invalidated || (claimed && self.fail_after_claim == Some("label")) { None } else { key }})] } else { vec![] },"leases":if self.busy && created { vec![json!({"tabId":9})] } else { vec![] }});
                    if !self.legacy { result["routeLabelsVersion"] = json!(1); } result
                }
                "browser_tabs" if args["action"] == "create" => json!({"tab":{"tabId":9},"lease":{"leaseId":"lease"},"sessionId":"session"}),
                "browser_tab_claim" => json!({"lease":{"leaseId":"lease"},"sessionId":"session"}),
                "browser_tab_label_set" => json!({"bound":!self.fail_label}),
                "browser_tab_release" => Value::Null,
                "browser_tabs" if args["action"] == "close" => json!({"closed":true}),
                "browser_cdp" if args["method"] == "Runtime.evaluate" => {
                    let expression = args["params"]["expression"].as_str().unwrap();
                    let value = if expression.contains("location.pathname") { json!({"origin":"https://chatgpt.com","path":"/","href":"https://chatgpt.com/"}) } else { json!({"origin":"https://chatgpt.com","scope":"a".repeat(64)}) };
                    json!({"result":{"value":value}})
                }
                "browser_cdp" => json!({}),
                _ => panic!("unexpected call {tool}: {args}"),
            })
        }
    }

    #[tokio::test]
    async fn create_replaces_a_missing_anchor_before_recording_a_draft() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake { legacy: true, ..Fake::default() });
        let config = Config {
            provider: Provider::ChatGpt,
            identity: CdpTargetIdentity {
                node_id: "node".into(), instance_id: "instance".into(),
                browser_context_id: "profile".into(), target_id: "bezbrowser-anchor".into(),
            },
            endpoint: "https://chatgpt.com".into(), scope: "a".repeat(64), origin_port: None,
            extension: None, browser_id: Some("profile".into()), bezbrowser_namespace: Some("binding".into()),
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
        let config = Config { provider: Provider::ChatGpt, identity: CdpTargetIdentity { node_id:"node".into(), instance_id:"instance".into(), browser_context_id:"profile".into(), target_id:"bezbrowser-anchor".into() }, endpoint:"https://chatgpt.com".into(), scope:"a".repeat(64), origin_port:None, extension:None, browser_id:Some("profile".into()), bezbrowser_namespace:Some("binding".into()), bezbrowser_legacy_namespace:None, bezbrowser:Some(fake.clone()), home:home.path().into(), cwd:home.path().into() };
        Sessions::open(&config).await.unwrap().close().await;
        Sessions::open(&config).await.unwrap().close().await;
        let calls = fake.calls.lock().unwrap();
        assert_eq!(calls.iter().filter(|(tool, args)| tool == "browser_tabs" && args["action"] == "create").count(), 1);
        assert_eq!(calls.iter().filter(|(tool, args)| tool == "browser_tab_claim" && args["tabId"] == 9).count(), 1);
        assert_eq!(calls.iter().filter(|(tool, _)| tool == "browser_tab_release").count(), 2);
        assert!(!calls.iter().any(|(tool, args)| tool == "browser_tabs" && args["action"] == "close"));
    }

    #[tokio::test]
    async fn old_server_and_invalidated_epoch_never_claim_a_remembered_tab() {
        for (legacy, invalidated) in [(true, false), (false, true)] {
            let home = tempfile::tempdir().unwrap();
            let fake = Arc::new(Fake { legacy, invalidated, ..Default::default() });
            let config = Config { provider: Provider::ChatGpt, identity: CdpTargetIdentity { node_id:"node".into(), instance_id:"instance".into(), browser_context_id:"profile".into(), target_id:"bezbrowser-anchor".into() }, endpoint:"https://chatgpt.com".into(), scope:"a".repeat(64), origin_port:None, extension:None, browser_id:Some("profile".into()), bezbrowser_namespace:Some("binding".into()), bezbrowser_legacy_namespace:None, bezbrowser:Some(fake.clone()), home:home.path().into(), cwd:home.path().into() };
            Sessions::open(&config).await.unwrap().close().await;
            Sessions::open(&config).await.unwrap().close().await;
            let calls = fake.calls.lock().unwrap();
            assert_eq!(calls.iter().filter(|(t, a)| t == "browser_tabs" && a["action"] == "create").count(), 2);
            assert!(!calls.iter().any(|(t, _)| t == "browser_tab_claim"));
            if legacy { assert!(!calls.iter().any(|(t, _)| t == "browser_tab_label_set")); assert_eq!(calls.iter().filter(|(t, a)| t == "browser_tabs" && a["action"] == "close").count(), 2); }
        }
    }

    #[tokio::test]
    async fn conditional_claim_failures_release_without_closing() {
        for failure in ["list", "window", "path", "label"] {
            let home = tempfile::tempdir().unwrap();
            let fake = Arc::new(Fake { fail_after_claim: Some(failure), ..Default::default() });
            let config = Config { provider: Provider::ChatGpt, identity: CdpTargetIdentity { node_id:"node".into(), instance_id:"instance".into(), browser_context_id:"profile".into(), target_id:"bezbrowser-anchor".into() }, endpoint:"https://chatgpt.com".into(), scope:"a".repeat(64), origin_port:None, extension:None, browser_id:Some("profile".into()), bezbrowser_namespace:Some("binding".into()), bezbrowser_legacy_namespace:None, bezbrowser:Some(fake.clone()), home:home.path().into(), cwd:home.path().into() };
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

    #[tokio::test]
    async fn failed_label_closes_created_anchor() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake { fail_label:true, ..Default::default() });
        let config = Config { provider: Provider::ChatGpt, identity: CdpTargetIdentity { node_id:"node".into(), instance_id:"instance".into(), browser_context_id:"profile".into(), target_id:"bezbrowser-anchor".into() }, endpoint:"https://chatgpt.com".into(), scope:"a".repeat(64), origin_port:None, extension:None, browser_id:Some("profile".into()), bezbrowser_namespace:Some("binding".into()), bezbrowser_legacy_namespace:None, bezbrowser:Some(fake.clone()), home:home.path().into(), cwd:home.path().into() };
        assert!(Sessions::open(&config).await.is_err());
        assert_eq!(fake.calls.lock().unwrap().iter().filter(|(tool, args)| tool == "browser_tabs" && args["action"] == "close").count(), 1);
    }

    #[tokio::test]
    async fn busy_labelled_tab_is_never_claimed_or_duplicated() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake { busy:true, ..Default::default() });
        let config = Config { provider: Provider::ChatGpt, identity: CdpTargetIdentity { node_id:"node".into(), instance_id:"instance".into(), browser_context_id:"profile".into(), target_id:"bezbrowser-anchor".into() }, endpoint:"https://chatgpt.com".into(), scope:"a".repeat(64), origin_port:None, extension:None, browser_id:Some("profile".into()), bezbrowser_namespace:Some("binding".into()), bezbrowser_legacy_namespace:None, bezbrowser:Some(fake.clone()), home:home.path().into(), cwd:home.path().into() };
        Sessions::open(&config).await.unwrap().close().await;
        assert!(Sessions::open(&config).await.is_err());
        let calls = fake.calls.lock().unwrap();
        assert_eq!(calls.iter().filter(|(t, a)| t == "browser_tabs" && a["action"] == "create").count(), 1);
        assert!(!calls.iter().any(|(t, _)| t == "browser_tab_claim"));
    }
}
