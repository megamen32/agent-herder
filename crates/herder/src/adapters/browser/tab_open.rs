use super::{Config, page::call_mcp, port::Page, protocol::RpcError, tab_choice::{Intent, Scope, TabChoice, TabFact, resolve_tab}, tab_memory::TabMemory};
use serde_json::{Value, json};

pub(super) async fn open(config: &Config, intent: Intent<'_>) -> Result<Page, RpcError> {
    let mcp = config.bezbrowser.clone().ok_or(RpcError::Unavailable)?;
    let browser = config.browser_id.as_deref().ok_or(RpcError::Unavailable)?;
    let namespace = config.bezbrowser_namespace.as_deref().ok_or(RpcError::Unavailable)?;
    let binding = super::drafts::DraftStore::target_binding("chatgpt", &config.scope, namespace, &config.identity.node_id, &config.identity.instance_id, browser);
    let route = match intent { Intent::Anchor => "anchor".to_owned(), Intent::Conversation(id) => format!("conversation/{id}"), Intent::Fresh => "fresh".to_owned(), Intent::Pinned(id) => format!("pinned/{id}") };
    let owner = format!("herder-chatgpt:{binding}:{route}");
    let memory = TabMemory::new(&config.home, &config.scope, binding);
    let remembered = memory.remembered_tab(&route).map_err(|_| RpcError::Unavailable)?;
    let listing = call_mcp(mcp.clone(), "browser_tabs", json!({"action":"list", "browserId":browser})).await.map_err(|_| RpcError::Unavailable)?;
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
        id: *id, browser: tab["browserId"].as_str().unwrap_or(browser), origin, path: url.path(), owner: tab["owner"].as_str().filter(|v| !v.is_empty()),
        leased: tab["leased"].as_bool().unwrap_or(false) || leases.iter().any(|lease| lease["tabId"].as_u64() == Some(*id)),
    }).collect();
    let scope = Scope { browser, origin: config.provider.origin(), owner: &owner };
    let choice = resolve_tab(&intent, &scope, remembered, &facts);
    let target = match choice { TabChoice::Exact(id) | TabChoice::Claim(id) => Some(format!("bezbrowser-tab-{id}")), TabChoice::Create => None, TabChoice::Reject => return Err(RpcError::Identity) };
    let mut page = Page::verified_bezbrowser_owner(config, target.as_deref(), Some(&owner)).await?;
    let created = target.is_none();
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
    if !matches!(intent, Intent::Fresh | Intent::Pinned(_)) {
        let id = page.target().strip_prefix("bezbrowser-tab-").and_then(|v| v.parse().ok()).ok_or(RpcError::Unavailable)?;
        if memory.remember_tab(&route, id).is_err() { page.release().await; return Err(RpcError::Unavailable); }
    }
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{adapters::{browser::{sessions::Sessions, Provider}, cdp::CdpTargetIdentity}, application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError}};
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct Fake { calls: Mutex<Vec<(String, Value)>> }
    impl BrowserMcp for Fake {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            let mut calls = self.calls.lock().unwrap();
            calls.push((tool.into(), args.clone()));
            Ok(match tool {
                "browser_tabs" if args["action"] == "list" => {
                    let owner = calls.iter().find(|(t, a)| t == "browser_tabs" && a["action"] == "create").map(|(_, a)| a["owner"].clone());
                    json!({"browserId":"profile","tabs":owner.map(|owner| vec![json!({"tabId":9,"url":"https://chatgpt.com/","owner":owner})]).unwrap_or_default(),"leases":[]})
                }
                "browser_tabs" if args["action"] == "create" => json!({"tab":{"tabId":9},"lease":{"leaseId":"lease"},"sessionId":"session"}),
                "browser_tab_claim" => json!({"lease":{"leaseId":"lease"},"sessionId":"session"}),
                "browser_tab_release" => Value::Null,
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
}
