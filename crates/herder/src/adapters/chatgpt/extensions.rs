//! MCP servers a person or an agent adds to a ChatGPT account ("custom MCP server").
//!
//! The page steps are in `native/extensions_page.rs`, the order of the steps in
//! `adapters/browser/extensions.rs`; this file decides over what the page said.
use crate::{
    adapters::ahap_contract::{Extension, ExtensionLogin, ExtensionOutcome, ExtensionReceipt},
    domain::{
        extension_change::ExtensionChange,
        extensions::{ExtensionKind, ExtensionScope},
    },
};
use reqwest::Url;
use serde::Deserialize;
use serde_json::Value;

pub(crate) const PLUGINS: &str = "/plugins";

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(crate) struct Plugin {
    pub id: String,
    pub name: String,
    pub app: Option<String>,
    enabled: bool,
    installed: bool,
}

#[derive(Debug, Deserialize, PartialEq)]
pub(crate) struct Listing {
    complete: bool,
    pub plugins: Vec<Plugin>,
}

/// An id goes into an address, so only the letters ChatGPT uses there pass.
fn plain_id(id: &str) -> bool {
    (1..=128).contains(&id.len()) && id.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
}

pub(crate) fn plugin_path(id: &str) -> String {
    format!("{PLUGINS}/{id}")
}

/// What the page of one app says about its server and its login.
#[derive(Debug, Default, Deserialize, PartialEq)]
pub(crate) struct AppPage {
    url: Option<String>,
    /// The states of the account's logins for the app; `None` when the page did not say.
    links: Option<Vec<String>>,
    #[serde(default)]
    connect: bool,
}

/// The form takes an address and nothing else.
pub(crate) fn server_url(change: &ExtensionChange) -> Result<&str, &'static str> {
    let server = change.server.as_ref().ok_or("server_required")?;
    match &server.url {
        None => Err("only_url_servers_supported"),
        Some(_) if !server.headers.is_empty() => Err("headers_not_supported"),
        Some(url) if Url::parse(url).is_err() => Err("server_needs_url_or_command"),
        Some(url) => Ok(url),
    }
}

/// A step that found no control to press names it; everything else is the step's answer.
pub(crate) fn seen(answer: Value) -> Result<Value, &'static str> {
    match answer["missing"].as_str() {
        None => Ok(answer),
        Some("plugin_list") => Err("chatgpt_plugin_list_not_loaded"),
        Some("plugin_page") => Err("chatgpt_plugin_page_not_loaded"),
        Some("plugin_menu" | "delete_item") => Err("chatgpt_plugin_menu_not_recognized"),
        Some("delete_question" | "delete_button") => Err("chatgpt_delete_question_not_recognized"),
        Some("add_button" | "custom_mcp_item") => Err("chatgpt_add_menu_not_recognized"),
        Some("connect_button") => Err("chatgpt_connect_button_not_found"),
        Some(_) => Err("chatgpt_mcp_form_not_recognized"),
    }
}

pub(crate) fn listing(answer: Value) -> Option<Listing> {
    serde_json::from_value::<Listing>(answer)
        .ok()
        .filter(|listing| listing.plugins.iter().all(|plugin| plain_id(&plugin.id)))
}

/// The app of this name. The rest of a cut list may hold another one, so nothing is decided over it.
pub(crate) fn named<'a>(listing: &'a Listing, name: &str) -> Result<Option<&'a Plugin>, &'static str> {
    let mut found = listing.plugins.iter().filter(|plugin| plugin.name == name);
    match (found.next(), found.next()) {
        (Some(_), Some(_)) => Err("name_is_not_unique"),
        _ if !listing.complete => Err("chatgpt_plugin_list_is_not_complete"),
        (one, _) => Ok(one),
    }
}

/// The saved app is an account-scoped grant, not permission to create or replace a server.
pub(crate) fn saved_app(plugin: Option<&Plugin>) -> Result<&Plugin, &'static str> {
    let plugin = plugin.ok_or("not_found_in_scope")?;
    if !plugin.enabled {
        return Err("chatgpt_saved_app_disabled");
    }
    if !plugin.app.as_deref().is_some_and(plain_id) {
        return Err("chatgpt_saved_app_not_recognized");
    }
    Ok(plugin)
}

/// Only a whole list proves that an app is gone.
pub(crate) fn gone(listing: &Listing, id: &str) -> bool {
    listing.complete && listing.plugins.iter().all(|plugin| plugin.id != id)
}

pub(crate) fn rows(listing: &Listing) -> Vec<Extension> {
    let status = |plugin: &Plugin| match (plugin.enabled, plugin.installed) {
        (false, _) => "disabled",
        (true, true) => "installed",
        (true, false) => "not_installed",
    };
    listing
        .plugins
        .iter()
        .map(|plugin| Extension {
            kind: ExtensionKind::Mcp,
            name: plugin.name.clone(),
            scope: ExtensionScope::Global,
            status: status(plugin).to_owned(),
            error: None,
            transport: Some("http".to_owned()),
            target: None,
            source: None,
            description: None,
            project: None,
        })
        .collect()
}

#[derive(Debug, PartialEq)]
pub(crate) enum Existing {
    /// The same server: only its login may be missing.
    Same,
    /// Another server and the caller allowed to replace it.
    Replace,
}

fn same_server(shown: &str, wanted: &str) -> bool {
    matches!((Url::parse(shown), Url::parse(wanted)), (Ok(a), Ok(b)) if a == b)
}

/// An app of this name is already there.
pub(crate) fn existing(page: &AppPage, wanted: &str, force: bool) -> Result<Existing, &'static str> {
    match (page.url.as_deref(), force) {
        (Some(shown), _) if same_server(shown, wanted) => Ok(Existing::Same),
        (_, true) => Ok(Existing::Replace),
        (Some(_), false) => Err("name_taken"),
        (None, false) => Err("name_taken_by_an_unread_server"),
    }
}

/// What a submitted form led to.
#[derive(Debug, PartialEq)]
pub(crate) enum Submitted {
    /// `connect`: the question to connect the new app is open.
    Created { connect: bool },
    /// The server has no OAuth. Nothing was created; the form is still open.
    WithoutLogin,
    /// The words of the site; nothing was created.
    Refused(String),
    /// The site is still at work.
    Waiting,
    /// The request broke off: the app may exist.
    Unanswered,
}

pub(crate) fn submitted(answer: &Value) -> Submitted {
    let (created, discovered) = (&answer["created"], &answer["discovered"]);
    match (created["ok"].as_bool(), discovered["ok"].as_bool()) {
        (Some(true), _) => Submitted::Created { connect: answer["connect"] == true },
        (Some(false), _) if created["status"] == 0 => Submitted::Unanswered,
        (Some(false), _) => Submitted::Refused(refusal_text(created)),
        (None, Some(false)) if discovered["status"] == 404 => Submitted::WithoutLogin,
        (None, Some(false)) => Submitted::Refused(refusal_text(discovered)),
        _ => Submitted::Waiting,
    }
}

/// `None`: the page showed neither a login nor a button that asks for one.
pub(crate) fn connected(page: &AppPage) -> Option<bool> {
    match &page.links {
        Some(links) if links.iter().any(|state| state == "ACTIVE") => Some(true),
        Some(_) => Some(false),
        None if page.connect => Some(false),
        None => None,
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum SavedConnection {
    Connect,
    Report(ExtensionOutcome),
}

/// Incomplete link observations are not a reason to submit a second connection.
pub(crate) fn saved_connection(page: &AppPage) -> SavedConnection {
    match &page.links {
        None => SavedConnection::Report(ExtensionOutcome::NotConfirmed),
        Some(links) if links.iter().any(|state| state == "ACTIVE") => {
            SavedConnection::Report(ExtensionOutcome::Working)
        }
        Some(_) if page.connect => SavedConnection::Connect,
        Some(_) => SavedConnection::Report(ExtensionOutcome::NotConnected),
    }
}

/// A newly created app changed the account before Connect. For enable-by-name,
/// only a confirmed new link counts, and readback must name the same account app.
#[derive(Clone, Copy)]
pub(crate) enum ConnectEffect<'a> {
    Created,
    Existing,
    Saved(&'a Plugin),
}

impl ConnectEffect<'_> {
    pub(crate) fn changed(self, linked: bool) -> bool {
        matches!(self, Self::Created) || (linked && matches!(self, Self::Saved(_)))
    }

    pub(crate) fn accepts(self, plugin: &Plugin) -> bool {
        match self {
            Self::Saved(wanted) => wanted.id == plugin.id && wanted.app == plugin.app,
            _ => true,
        }
    }
}

/// Where the tab is after "Connect" was pressed.
#[derive(Debug, PartialEq)]
pub(crate) enum Place {
    /// Still on its way: the page has not left, or the login is being handed back.
    Between,
    ChatGpt,
    /// The login page of the server, without the query that carries one-time values.
    Login(String),
}

pub(crate) fn place(href: &str) -> Place {
    match Url::parse(href) {
        Ok(url) if url.origin().ascii_serialization() == "https://chatgpt.com" => {
            if url.path().starts_with("/connector/") { Place::Between } else { Place::ChatGpt }
        }
        Ok(url) if matches!(url.scheme(), "http" | "https") => {
            Place::Login(format!("{}{}", url.origin().ascii_serialization(), url.path()))
        }
        _ => Place::Between,
    }
}

pub(crate) fn receipt(outcome: ExtensionOutcome, changed: bool) -> ExtensionReceipt {
    ExtensionReceipt { outcome, changed, scope: ExtensionScope::Global, status: None, error: None, source: None, login: None }
}

pub(crate) fn login_receipt(changed: bool, url: String, browser: &str, target: &str) -> ExtensionReceipt {
    let tab = target.rsplit('-').next().and_then(|tab| tab.parse().ok());
    ExtensionReceipt {
        login: tab.map(|tab_id| ExtensionLogin { url, browser_id: browser.to_owned(), tab_id }),
        ..receipt(ExtensionOutcome::NeedsLogin, changed)
    }
}

/// ChatGPT's own words about a refusal, on one line.
fn refusal_text(answer: &Value) -> String {
    match answer["error"].as_str().map(|text| super::printable(text, 300)).filter(|text| !text.is_empty()) {
        Some(text) => text,
        None => format!("ChatGPT answered with status {}", answer["status"].as_u64().unwrap_or(0)),
    }
}

#[cfg(test)]
#[path = "extensions_tests.rs"]
mod tests;
