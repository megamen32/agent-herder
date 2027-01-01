//! `listExtensions` and `applyExtension` of ChatGPT: the Plugins pages in a tab of their own.
//!
//! Decisions are in `chatgpt/extensions.rs`. Before the first press that changes the account every
//! failure is `NothingChanged`; after it, a lost answer is an unknown outcome.
use super::{Config, port::Page, protocol::RpcError, tab_choice::Intent, tab_open};
use crate::{
    adapters::{
        ahap_contract::{ExtensionOutcome, ExtensionReceipt, ListExtensionsOptions},
        chatgpt::{
            ChatGptReader,
            extensions::{
                self as decide, AppPage, ConnectEffect, Existing, Listing, Place, Plugin,
                SavedConnection, Submitted,
            },
        },
    },
    domain::{
        extension_change::{ExtensionAction, ExtensionChange},
        extensions::ExtensionKind,
    },
};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::{Instant, sleep, timeout};

/// Less than the 120 s an adapter call of a browser may take, with room to close the tab.
const STEPS: Duration = Duration::from_secs(95);
const LOAD: Duration = Duration::from_secs(15);
const WAIT_MS: u64 = 15_000;
/// After "Connect": the page asks the server, then leaves for its login page.
const CONNECT: Duration = Duration::from_secs(25);
/// For a server with a login the site needs longer than one look at the page (more than 15 s on 25.12).
const CREATE: Duration = Duration::from_secs(40);
const LOOK: Duration = Duration::from_millis(700);

pub(super) async fn dispatch(config: &Config, method: &str, params: &Value) -> Result<Value, RpcError> {
    let options = params.get("options").cloned().unwrap_or_else(|| json!({}));
    if method == "listExtensions" {
        let asked: ListExtensionsOptions = serde_json::from_value(options).map_err(|_| RpcError::Invalid)?;
        if asked.kind == Some(ExtensionKind::Skill) || asked.cwd.is_some() {
            return Ok(json!([]));
        }
        let mut page = open(config).await?;
        let rows = match timeout(STEPS, async { listing(reader(&mut page)?).await }).await {
            Ok(Ok(listing)) => Ok(json!(decide::rows(&listing))),
            _ => Err(RpcError::Unavailable),
        };
        page.close_created().await;
        return rows;
    }
    let change: ExtensionChange = serde_json::from_value(options).map_err(|_| RpcError::NothingChanged("invalid_arguments"))?;
    if change.kind != ExtensionKind::Mcp || change.project.is_some() {
        return Err(RpcError::NothingChanged("action_unsupported"));
    }
    if change.change == ExtensionAction::Add {
        decide::server_url(&change).map_err(RpcError::NothingChanged)?;
    }
    let mut page = open(config).await.map_err(unopened)?;
    let target = page.target().to_owned();
    let mut touched = false;
    let applied = match timeout(STEPS, apply(&mut page, config, &target, &change, &mut touched)).await {
        Ok(applied) => applied,
        Err(_) => Err(Stop::Lost),
    };
    match &applied {
        // The tab waits for the login: whoever does it takes it over.
        Ok(receipt) if receipt.login.is_some() => page.release().await,
        _ => page.close_created().await,
    }
    match applied {
        Ok(receipt) => Ok(json!(receipt)),
        Err(stop) => Err(stop.error(touched)),
    }
}

/// Why the steps ended early.
enum Stop {
    Said(&'static str),
    Lost,
}

impl Stop {
    fn error(self, touched: bool) -> RpcError {
        match (touched, self) {
            (true, stop) => {
                let code = match stop { Self::Said(code) => code, Self::Lost => "chatgpt_page_lost" };
                crate::adapters::chatgpt::diag_emit(&format!("chatgpt extension outcome=unknown reason={code}"));
                RpcError::Unavailable
            }
            (false, Self::Said(code)) => RpcError::NothingChanged(code),
            (false, Self::Lost) => RpcError::NothingChanged("chatgpt_page_lost"),
        }
    }
}

fn unopened(error: RpcError) -> RpcError {
    RpcError::NothingChanged(match error {
        RpcError::TabAsk | RpcError::TabLimit(_) => "chatgpt_tabs_are_full",
        RpcError::Identity => "chatgpt_account_mismatch",
        RpcError::RateLimited(_) | RpcError::Paused(..) => "chatgpt_rate_limited",
        _ => "chatgpt_page_unavailable",
    })
}

async fn open(config: &Config) -> Result<Page, RpcError> {
    let url = format!("{}{}", config.provider.origin(), decide::PLUGINS);
    super::page::LANDING.scope(url, tab_open::open(config, Intent::Fresh)).await
}

fn reader(page: &mut Page) -> Result<&mut ChatGptReader, Stop> {
    match page {
        Page::ChatGpt(reader) => Ok(reader),
        _ => Err(Stop::Said("action_unsupported")),
    }
}

async fn step(page: &mut ChatGptReader, op: &str, mut args: Value) -> Result<Value, Stop> {
    args["waitMs"] = json!(WAIT_MS);
    let answer = page.extension_step(op, args).await.map_err(|_| Stop::Lost)?;
    decide::seen(answer).map_err(|code| {
        crate::adapters::chatgpt::diag_emit(&format!("chatgpt extension step={op} stopped: {code}"));
        Stop::Said(code)
    })
}

async fn listing(page: &mut ChatGptReader) -> Result<Listing, Stop> {
    decide::listing(step(page, "extList", json!({})).await?).ok_or(Stop::Said("chatgpt_plugin_list_not_loaded"))
}

/// Another address of ChatGPT in the same tab.
async fn go(page: &mut ChatGptReader, path: &str) -> Result<(), Stop> {
    let connection = page.connection_mut();
    let address = json!(format!("https://chatgpt.com{path}"));
    connection.evaluate(&format!("location.assign({address}), 0")).await.map_err(|_| Stop::Lost)?;
    let end = Instant::now() + LOAD;
    while Instant::now() < end {
        sleep(Duration::from_millis(250)).await;
        // While the page changes, the old document cannot answer.
        let there = connection.evaluate("document.readyState !== 'loading' && location.pathname").await;
        if there.is_ok_and(|shown| shown == path) {
            return Ok(());
        }
    }
    Err(Stop::Lost)
}

async fn app_page(page: &mut ChatGptReader, plugin: &Plugin, read_server: bool) -> Result<AppPage, Stop> {
    go(page, &decide::plugin_path(&plugin.id)).await?;
    let shown = step(page, "extPlugin", json!({"plugin": plugin.id, "name": plugin.name, "app": plugin.app, "readServer": read_server})).await?;
    serde_json::from_value(shown).map_err(|_| Stop::Said("chatgpt_plugin_page_not_loaded"))
}

/// A step that changes the account. A control that was not found means that it was not pressed.
async fn press(page: &mut ChatGptReader, op: &str, args: Value, touched: &mut bool) -> Result<Value, Stop> {
    let before = std::mem::replace(touched, true);
    let done = step(page, op, args).await;
    if matches!(done, Err(Stop::Said(_))) {
        *touched = before;
    }
    done
}

/// The page may leave before it answers, so only a fresh list proves the deletion.
async fn delete(page: &mut ChatGptReader, plugin: &Plugin, touched: &mut bool) -> Result<(), Stop> {
    if let Err(Stop::Said(code)) = press(page, "extDelete", json!({"plugin": plugin.id, "name": plugin.name}), touched).await {
        return Err(Stop::Said(code));
    }
    go(page, decide::PLUGINS).await?;
    if decide::gone(&listing(page).await?, &plugin.id) { Ok(()) } else { Err(Stop::Said("chatgpt_delete_not_confirmed")) }
}

async fn apply(
    page: &mut Page,
    config: &Config,
    target: &str,
    change: &ExtensionChange,
    touched: &mut bool,
) -> Result<ExtensionReceipt, Stop> {
    let page = reader(page)?;
    let listing = listing(page).await?;
    let found = decide::named(&listing, &change.name).map_err(Stop::Said)?;
    let url = match change.change {
        ExtensionAction::Remove => {
            let Some(plugin) = found else { return Ok(decide::receipt(ExtensionOutcome::Removed, false)) };
            app_page(page, plugin, false).await?;
            delete(page, plugin, touched).await?;
            return Ok(decide::receipt(ExtensionOutcome::Removed, true));
        }
        ExtensionAction::Enable => {
            let plugin = decide::saved_app(found).map_err(Stop::Said)?;
            let shown = app_page(page, plugin, false).await?;
            return match decide::saved_connection(&shown) {
                SavedConnection::Report(outcome) => Ok(decide::receipt(outcome, false)),
                SavedConnection::Connect => {
                    connect(page, config, target, change, ConnectEffect::Saved(plugin), touched)
                        .await
                }
            };
        }
        ExtensionAction::Add => decide::server_url(change).map_err(Stop::Said)?,
        _ => return Err(Stop::Said("action_unsupported")),
    };
    let mut replaced = false;
    if let Some(plugin) = found {
        let shown = app_page(page, plugin, true).await?;
        match decide::existing(&shown, url, change.force).map_err(Stop::Said)? {
            Existing::Same if decide::connected(&shown) != Some(false) => {
                let outcome = if decide::connected(&shown) == Some(true) { ExtensionOutcome::Working } else { ExtensionOutcome::NotConfirmed };
                return Ok(decide::receipt(outcome, false));
            }
            Existing::Same => {
                return connect(page, config, target, change, ConnectEffect::Existing, touched).await;
            }
            Existing::Replace => {
                delete(page, plugin, touched).await?;
                replaced = true;
            }
        }
    }
    let form = step(page, "extForm", json!({"name": change.name, "url": url})).await?;
    if form["ready"] != true || form["name"] != change.name.as_str() || form["url"] != url {
        return Err(Stop::Said("chatgpt_form_not_accepted"));
    }
    let mut outcome = submit(page, "OAUTH", touched).await?;
    if outcome == Submitted::WithoutLogin {
        outcome = submit(page, "NONE", touched).await?;
    }
    match outcome {
        Submitted::Created { connect: true } => {
            connect(page, config, target, change, ConnectEffect::Created, touched).await
        }
        Submitted::Created { connect: false } => Ok(decide::receipt(ExtensionOutcome::NotConfirmed, true)),
        // After `force` the former app is gone, though the new one was refused.
        Submitted::Refused(text) => Ok(ExtensionReceipt { error: Some(text), ..decide::receipt(ExtensionOutcome::NotConnected, replaced) }),
        Submitted::WithoutLogin | Submitted::Waiting | Submitted::Unanswered => Err(Stop::Said("chatgpt_create_not_answered")),
    }
}

/// Submits the form once, then only looks for the answer.
async fn submit(page: &mut ChatGptReader, auth: &str, touched: &mut bool) -> Result<Submitted, Stop> {
    let end = Instant::now() + CREATE;
    let mut outcome = decide::submitted(&press(page, "extCreate", json!({"auth": auth}), touched).await?);
    while outcome == Submitted::Waiting && Instant::now() < end {
        outcome = decide::submitted(&step(page, "extCreated", json!({})).await?);
    }
    Ok(outcome)
}

/// Presses "Connect" and follows the tab: to the end, or to the login page of the server.
async fn connect(
    page: &mut ChatGptReader,
    config: &Config,
    target: &str,
    change: &ExtensionChange,
    effect: ConnectEffect<'_>,
    touched: &mut bool,
) -> Result<ExtensionReceipt, Stop> {
    // The page of an app opens the same question that the form ends with; the answer to it is given once.
    let mut submitted = press(page, "extConnect", json!({}), touched).await?["submitted"] == true;
    let browser = config.browser_id.as_deref().unwrap_or_default();
    let (mut login, mut away) = (None, false);
    let end = Instant::now() + CONNECT;
    while Instant::now() < end {
        sleep(LOOK).await;
        let Ok(href) = page.connection_mut().evaluate("document.readyState === 'complete' ? location.href : ''").await else { continue };
        match decide::place(href.as_str().unwrap_or_default()) {
            Place::Between => away = true,
            // Seen twice: a server that knows the browser sends it straight back.
            Place::Login(url) if login.as_ref() == Some(&url) => {
                return Ok(decide::login_receipt(effect.changed(false), url, browser, target));
            }
            Place::Login(url) => (login, away) = (Some(url), true),
            Place::ChatGpt if away && login.is_some() => break,
            Place::ChatGpt => {
                let shown = step(page, "extLinked", json!({})).await?;
                if shown["answer"]["ok"] == true {
                    return Ok(decide::receipt(ExtensionOutcome::Working, effect.changed(submitted)));
                }
                if !submitted && shown["connect"] == true {
                    submitted = press(page, "extConnect", json!({}), touched).await?["submitted"] == true;
                }
            }
        }
    }
    go(page, decide::PLUGINS).await?;
    let listing = listing(page).await?;
    let found = decide::named(&listing, &change.name).map_err(Stop::Said)?;
    let Some(plugin) = found.filter(|plugin| effect.accepts(plugin)) else {
        return Ok(decide::receipt(ExtensionOutcome::NotConfirmed, effect.changed(false)));
    };
    let shown = app_page(page, plugin, false).await?;
    let connected = decide::connected(&shown);
    Ok(decide::receipt(
        match connected {
            Some(true) => ExtensionOutcome::Working,
            Some(false) => ExtensionOutcome::NotConnected,
            None => ExtensionOutcome::NotConfirmed,
        },
        effect.changed(submitted && connected == Some(true)),
    ))
}
