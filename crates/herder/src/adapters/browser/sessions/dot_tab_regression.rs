//! A full profile frees the tab herder opened for a Dot (live pro100, 20.12.2026: such tabs were
//! kept forever because only pages with herder's draft marker could close). A Dot tab herder never
//! opened (the owner's own) stays.
use super::tab_regression::{Browser, config};
use super::*;
use crate::application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError};
use std::sync::{Arc, atomic::Ordering};

const DOT: &str = "dot_35ff2d12a14b7a36af7b888a77fa7c540775de6088f229e28fa98cd2db28cf17_6b194f3b506081929df3a21f625fe807";
const DOT_URL: &str = "https://chatgpt.com/dots/35ff2d12a14b7a36af7b888a77fa7c540775de6088f229e28fa98cd2db28cf17~6b194f3b506081929df3a21f625fe807";

/// A full profile of ChatGPT tabs: the others are somebody's chats and the Dot page in tab 7.
struct Full(Arc<Browser>);

impl BrowserMcp for Full {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        if tool == "browser_tabs" && args["action"] == "list" {
            let tabs: Vec<_> = (1..=super::super::tab_open::HARD_CEILING as u64)
                .filter(|id| *id != 7 || self.0.3.load(Ordering::SeqCst) == 0)
                .map(|id| {
                    let url = if id == 7 { DOT_URL.to_owned() } else { format!("https://chatgpt.com/c/c0010000-0000-4000-8000-{id:012}") };
                    json!({"tabId": id, "windowId": 1, "url": url})
                })
                .collect();
            return Ok(json!({"tabs": tabs, "leases": []}));
        }
        if tool == "browser_tabs" && args["action"] == "close" {
            assert_eq!(args["tabId"], 7, "only the Dot tab may close");
        }
        if let Some(expr) = args["params"]["expression"].as_str()
            && expr.contains("data-chatgpt-selection-message-id")
        {
            // The Dot page as observed live: no draft marker, an empty composer, nothing generating.
            let href = if args["tabId"] == 7 { DOT_URL.to_owned() } else { format!("https://chatgpt.com/c/c0010000-0000-4000-8000-{:012}", args["tabId"]) };
            return Ok(json!({"result": {"value": {"marker": null, "href": href, "editors": [0], "files": 0, "stop": [false], "user": false}}}));
        }
        self.0.call(tool, args)
    }
}

#[tokio::test]
async fn full_profile_closes_herder_s_quiet_dot_tab_and_never_the_owner_s() {
    let home = tempfile::tempdir().unwrap();
    let browser = Arc::new(Browser::default());
    let mut config = config(home.path(), browser.clone());
    config.bezbrowser = Some(Arc::new(Full(browser.clone())));
    let fresh = || super::super::tab_open::open_now(&config, super::super::tab_choice::Intent::Fresh, &[]);
    // Nobody's record names the Dot tab: it is the owner's and stays; none of these tabs is ours, so the create goes on.
    assert!(fresh().await.is_ok());
    assert_eq!(browser.3.load(Ordering::SeqCst), 0, "a tab herder did not open was closed");
    // Herder opened it for the Dot session: quiet and empty, it goes to make room.
    super::super::tab_open::memory(&config).unwrap().remember_tab(&format!("conversation/{DOT}"), 7).unwrap();
    assert!(fresh().await.is_ok());
    assert_eq!(browser.3.load(Ordering::SeqCst), 1, "the Dot tab was not closed");
}

/// Live pro100, 20.12.2026: a send opened its writer tab next to a tab that already showed the Dot,
/// and from then on every read and delivery of the Dot failed with identity_mismatch (two tabs, one
/// chat). Both show the same account's chat: the read takes the newest tab instead of refusing.
#[tokio::test]
async fn two_tabs_on_the_dot_are_read_from_the_newest_instead_of_refused() {
    struct Twice(std::sync::Mutex<Vec<Value>>);
    impl BrowserMcp for Twice {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            if tool == "browser_tabs" {
                return Ok(json!({"tabs": [{"tabId": 826, "url": DOT_URL}, {"tabId": 935, "url": DOT_URL}], "leases": []}));
            }
            self.0.lock().unwrap().push(json!({"tool": tool, "tabId": args["tabId"]}));
            Err(ParentSinkError::unknown("fixture stops after the choice"))
        }
    }
    let mcp = Arc::new(Twice(Default::default()));
    let identity = crate::adapters::cdp::CdpTargetIdentity {
        node_id: "node".into(), instance_id: "instance".into(), browser_context_id: "profile".into(), target_id: "unused".into(),
    };
    let observed = crate::adapters::chatgpt::passive::observe_cached(mcp.clone(), identity, "profile", DOT, "account").await;
    assert!(!matches!(observed, Err(crate::adapters::chatgpt::passive::PassiveError::Duplicate)), "two tabs on one Dot refused the read");
    let claims = mcp.0.lock().unwrap();
    assert_eq!(claims.first().map(|c| c["tabId"].clone()), Some(json!(935)), "{claims:?}");
}

/// Live pro100, 26.12.2026: a blank tab turned into the Dot's page, herder no longer knew it as its own, and 13 such copies
/// kept the profile full. The room lives on the server and another tab shows it: a quiet copy goes, the last one stays.
#[tokio::test]
async fn a_full_profile_closes_a_quiet_copy_of_a_dot_another_tab_shows() {
    struct Copies(Arc<Browser>, std::sync::Mutex<Vec<u64>>);
    impl BrowserMcp for Copies {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            let mut closed = self.1.lock().unwrap();
            if tool == "browser_tabs" && args["action"] == "list" {
                let tabs: Vec<_> = (1..=super::super::tab_open::HARD_CEILING as u64).filter(|id| !closed.contains(id))
                    .map(|id| json!({"tabId": id, "windowId": 1, "active": id == 1, "url": DOT_URL})).collect();
                return Ok(json!({"tabs": tabs, "leases": []}));
            }
            if tool == "browser_tabs" && args["action"] == "close" { closed.push(args["tabId"].as_u64().unwrap()); }
            drop(closed);
            if args["params"]["expression"].as_str().is_some_and(|expr| expr.contains("data-chatgpt-selection-message-id")) {
                return Ok(json!({"result": {"value": {"marker": null, "href": DOT_URL, "editors": [0], "files": 0, "stop": [false], "user": false}}}));
            }
            self.0.call(tool, args)
        }
    }
    let home = tempfile::tempdir().unwrap();
    let browser = Arc::new(Browser::default());
    let copies = Arc::new(Copies(browser.clone(), Default::default()));
    let mut config = config(home.path(), browser);
    config.bezbrowser = Some(copies.clone());
    assert!(super::super::tab_open::open_now(&config, super::super::tab_choice::Intent::Fresh, &[]).await.is_ok());
    let closed = copies.1.lock().unwrap().clone();
    assert!(!closed.is_empty() && !closed.contains(&1) && !closed.contains(&(super::super::tab_open::HARD_CEILING as u64)), "{closed:?}");
}
