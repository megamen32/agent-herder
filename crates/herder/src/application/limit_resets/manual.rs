//! An explicit confirmation names one use, not "whatever reset is next".
use super::{
    journal::{self, Account, Claim, Journal, State},
    plan::{self, Unit},
    reconcile,
    settings::{self, Settings},
    tick, Failure, Outcome, Reset,
};
use crate::adapters::limit_resets::logins;
pub use crate::adapters::limit_resets::{logins::Source, Access, Endpoints, Login, Provider};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::Path;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Confirmation {
    pub account: String,
    pub token: String,
}

#[derive(Debug)]
pub enum Problem {
    Journal(std::io::Error),
    Busy,
    Changed,
    Read(Failure),
    Provider(Outcome),
}

impl From<std::io::Error> for Problem {
    fn from(error: std::io::Error) -> Self {
        Self::Journal(error)
    }
}

/// Undated grants can be used deliberately, but never by the expiry timer.
pub(super) fn units(id: &str, resets: &[Reset], lead_ms: i64) -> Vec<Unit> {
    let mut units = plan::units(id, resets, lead_ms);
    units.extend(
        resets
            .iter()
            .filter(|r| r.expires_at_ms.is_none())
            .flat_map(|reset| {
                (1..=reset.left.min(16)).rev().map(move |left| Unit {
                    key: format!("{id}/{}#{left}", reset.id),
                    reset: reset.clone(),
                    due_ms: i64::MAX,
                    expires_ms: i64::MAX,
                })
            }),
    );
    units
}

fn token(unit: &Unit, claim: Option<&Claim>) -> String {
    // Separate this from the provider's idempotency key and bind the display
    // to the expiry and the attempt it observed, not just the grant.
    plan::request_id(
        &format!("confirm:{}:{}", unit.key, unit.expires_ms),
        claim.map_or(0, |claim| claim.tries),
    )
}

fn available(journal: &Journal, id: &str, settings: &Settings, now: i64) -> Vec<Unit> {
    journal
        .accounts
        .get(id)
        .into_iter()
        .flat_map(|account| units(id, &account.resets, settings.lead_ms))
        .filter(|unit| {
            now < unit.expires_ms
                && !journal
                    .claims
                    .get(&unit.key)
                    .is_some_and(|c| c.state.settled())
        })
        .collect()
}

fn select(
    journal: &Journal,
    request: &Confirmation,
    settings: &Settings,
    now: i64,
) -> Result<Unit, Problem> {
    let unit = available(journal, &request.account, settings, now)
        .into_iter()
        .find(|unit| token(unit, journal.claims.get(&unit.key)) == request.token)
        .ok_or(Problem::Changed)?;
    // A previous request may still be taking effect. Allow a retry of the
    // same use (same provider request id), never of a different one.
    let prefix = format!("{}/", request.account);
    if journal.claims.iter().any(|(key, c)| {
        key.starts_with(&prefix)
            && ((key == &unit.key && c.state == State::Unknown && now - c.last_at_ms < plan::RETRY)
                || (key != &unit.key
                    && (c.state == State::Unknown && now < c.expires_ms
                        || c.state == State::Done && now - c.last_at_ms < plan::RETRY)))
    }) {
        return Err(Problem::Busy);
    }
    Ok(unit)
}

pub(super) fn view(
    journal: &Journal,
    id: &str,
    account: &Account,
    settings: &Settings,
    now: i64,
    verified: bool,
    renewals: &Value,
) -> Value {
    let held = available(journal, id, settings, now);
    let list: Vec<_> = account.resets.iter().filter_map(|reset| {
        let uses: Vec<_> = held.iter().filter(|unit| unit.reset.id == reset.id).collect();
        let unit = *uses.first()?;
        let auto = settings.enabled && account.failure.is_none() && reset.expires_at_ms.is_some();
        let renewals: Vec<_> = renewals.as_array().into_iter().flatten().filter(|w| {
            let kind = crate::application::coordination::limit_board::kind(w);
            reset.window == "full" || kind.as_deref() == Some(reset.window.as_str())
                || reset.window == "model" && kind.as_deref() == Some("weekly")
        }).filter_map(|w| w["reset_at"].as_i64().filter(|at| *at > now / 1000)).collect();
        Some(json!({
            "window": reset.window, "left": uses.len(), "expiresAt": reset.expires_at_ms,
            "spendAt": auto.then_some(unit.due_ms),
            "whenExhausted": auto && settings.spends_exhausted(&account.provider),
            "renewals": renewals,
            "token": (verified && account.failure.is_none()).then(|| token(unit, journal.claims.get(&unit.key))),
        }))
    }).collect();
    json!({"account": verified.then_some(id), "unread": account.failure.is_some() || (account.read_at_ms == 0 && list.is_empty()), "grants": list})
}

pub async fn spend(request: &Confirmation) -> Result<(), Problem> {
    let path = journal::path().ok_or_else(|| std::io::Error::other("no journal path"))?;
    let provider =
        Provider::new(Default::default()).ok_or_else(|| std::io::Error::other("no HTTP client"))?;
    let logins = logins(&provider).await;
    spend_with(
        &provider,
        &logins,
        &settings::load(),
        &path,
        request,
        || chrono::Utc::now().timestamp_millis(),
    )
    .await
}

/// Effects shared with the timer; the injected edge also permits loopback-only tests.
pub async fn spend_with(
    provider: &Provider,
    logins: &[Login],
    settings: &Settings,
    path: &Path,
    request: &Confirmation,
    now: impl Fn() -> i64,
) -> Result<(), Problem> {
    let _lock = tick::lock(path)?.ok_or(Problem::Busy)?;
    let mut journal = journal::load(path)?;
    let id = &request.account;
    select(&journal, request, settings, now())?;
    let login = logins
        .iter()
        .find(|login| &login.id == id)
        .ok_or_else(|| Problem::Read(Failure::new("login_missing")))?;
    let access = login.open(provider, now()).await.map_err(Problem::Read)?;
    let reading = provider.read(&access).await.map_err(Problem::Read)?;
    if journal.accounts[id]
        .owner
        .as_ref()
        .is_some_and(|owner| Some(owner) != reading.owner.as_ref())
    {
        return Err(Problem::Changed);
    }
    let at = now();
    reconcile::learn(
        &mut journal,
        id,
        (login.provider, &login.label),
        Ok((reading.resets, reading.owner)),
        settings.lead_ms,
        at,
    );
    journal::save(path, &journal)?;
    let unit = select(&journal, request, settings, at)?;
    let outcome = tick::claim(provider, &access, path, &mut journal, (id, &unit), at, true).await?;
    match outcome {
        Outcome::Done => {
            let at = now();
            let reading = provider
                .read(&access)
                .await
                .map(|reading| (reading.resets, reading.owner));
            reconcile::learn(
                &mut journal,
                id,
                (login.provider, &login.label),
                reading,
                settings.lead_ms,
                at,
            );
            if let Err(error) = journal::save(path, &journal) {
                // The receipt is already durable. Only the additional read could not be saved.
                crate::qlog!("limit reset: could not keep the refreshed grant list: {error}");
            }
            Ok(())
        }
        other => Err(Problem::Provider(other)),
    }
}

#[cfg(test)]
#[path = "manual_tests.rs"]
mod tests;
