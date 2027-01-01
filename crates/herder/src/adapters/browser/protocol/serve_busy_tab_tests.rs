//! Replay the heavily polled Pro100 conversations through the busy RPC path.
use super::{Dispatcher, Runner};
use crate::adapters::browser::{Provider, idle_tabs};
use crate::application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

struct Browser {
    listing: Value,
    claims: Mutex<Vec<u64>>,
}

impl BrowserMcp for Browser {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        Ok(match tool {
            "browser_tabs" if args["action"] == "list" => self.listing.clone(),
            "browser_tab_claim" => {
                self.claims.lock().unwrap().push(args["tabId"].as_u64().unwrap());
                json!({"lease":{"leaseId":"fixture-lease"}})
            }
            // The chat changed after discovery. Refusing this read must still
            // release the claim without letting the poll reset the idle clock.
            "browser_cdp" if args["params"]["expression"].as_str().is_some_and(|s| s.contains("location.pathname")) =>
                json!({"result":{"value":{"origin":"https://chatgpt.com","path":"/","href":"https://chatgpt.com/"}}}),
            "browser_cdp" => json!({}),
            "browser_script_list" => json!({"value":[]}),
            "browser_script_events" => json!({"events":[],"next":0}),
            "browser_script_save" | "browser_script_delete" | "browser_tab_release" => Value::Null,
            _ => panic!("unexpected browser operation: {tool}"),
        })
    }
}

#[tokio::test]
async fn busy_background_reads_do_not_reset_the_idle_clock() {
    let capture: Value = serde_json::from_str(include_str!("pro100_idle_snapshot.json")).unwrap();
    let route = |tab: u64| format!("c0010000-0000-4000-8000-{tab:012}");
    let tabs: Vec<_> = capture["tabs"].as_array().unwrap().iter().map(|row| {
        let tab = row["tab"].as_u64().unwrap();
        let path = match row["kind"].as_str().unwrap() {
            "home" => "/".to_owned(),
            "dot" => format!("/dots/{}~{}", "a".repeat(64), "b".repeat(32)),
            _ => format!("/c/{}", route(tab)),
        };
        json!({"tabId":tab,"windowId":1,"url":format!("https://chatgpt.com{path}"),
            "routeKey":(row["stored_runner_label"] == true).then_some("chatgpt:fixture"),
            "leased":row["live_lease"]})
    }).collect();
    let browser = Arc::new(Browser { listing: json!({"tabs":tabs,"leases":[]}), claims: Mutex::default() });
    let home = tempfile::tempdir().unwrap();
    let profile = "browser-idle-busy-pro100-snapshot";
    let mut config = super::super::tests::config(Provider::ChatGpt);
    config.home = home.path().to_path_buf();
    config.cwd = home.path().to_path_buf();
    config.browser_id = Some(profile.into());
    config.bezbrowser = Some(browser.clone());
    config.endpoint = "https://chatgpt.com".into();
    for tab in [18, 20] {
        idle_tabs::used_before(profile, tab, idle_tabs::IDLE * 2);
    }
    for (tab, background) in [(18, true), (20, true), (18, false)] {
        let params = json!({"id":route(tab),"background":background,"limit":1});
        let _ = <Runner as Dispatcher>::answer_while_busy(&config, "getSessionMessages", &params).await;
        assert_eq!(browser.claims.lock().unwrap().last(), Some(&tab), "must reach the actual lease path");
        assert_eq!(idle_tabs::used_ago(profile, tab).unwrap() >= idle_tabs::IDLE, background,
            "only a requested read may extend tab lifetime (tab {tab})");
    }
}
