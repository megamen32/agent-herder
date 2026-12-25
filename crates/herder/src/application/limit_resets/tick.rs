//! Edge: one pass over the accounts every few minutes. The journal is on disk
//! before a provider is asked to spend, so a crash in between is seen later as
//! an attempt without an answer and repeated under the same request id.
use super::{
    Failure,
    journal::{self, Account, Journal},
    letters, plan,
    settings::{self, Settings},
};
use crate::{
    adapters::limit_resets::{Endpoints, Login, Provider, logins},
    application::coordination::{channel_store::ChannelStore, mailbox},
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{collections::HashSet, io, path::Path, time::Duration};

const EVERY: Duration = Duration::from_secs(300);
const START_AFTER: Duration = Duration::from_secs(60);
const DAY: i64 = 24 * plan::HOUR;

/// Runs until the process ends. Off means no request to any provider.
pub fn spawn(store: ChannelStore) {
    tokio::spawn(async move {
        tokio::time::sleep(START_AFTER).await;
        loop {
            if let Err(error) = run(&store).await {
                crate::qlog!("limit resets: {error}");
            }
            tokio::time::sleep(EVERY).await;
        }
    });
}

pub async fn run(store: &ChannelStore) -> io::Result<()> {
    let settings = settings::load();
    let (true, Some(path)) = (settings.enabled, journal::path()) else { return Ok(()) };
    let provider = Provider::new(Endpoints::default()).ok_or_else(|| io::Error::other("no HTTP client"))?;
    // Another herder on this host may hold the journal; it does the same work.
    let Some(_lock) = lock(&path)? else { return Ok(()) };
    let logins = logins(&provider).await;
    let now = chrono::Utc::now().timestamp_millis();
    pass(&provider, &logins, &settings, &path, now, |text, important| tell(store, &settings, text, important)).await
}

fn lock(path: &Path) -> io::Result<Option<std::fs::File>> {
    std::fs::create_dir_all(path.parent().ok_or_else(|| io::Error::other("journal has no directory"))?)?;
    let file = std::fs::File::create(path.with_extension("lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => Err(error),
    }
}

/// One pass at the moment `now`. `tell` returns whether the letter was kept.
pub(super) async fn pass(
    provider: &Provider,
    logins: &[Login],
    settings: &Settings,
    path: &Path,
    now: i64,
    tell: impl Fn(String, bool) -> bool,
) -> io::Result<()> {
    let mut journal = journal::load(path)?;
    // A reset that burned since the last pass is reported before a new reading forgets it.
    report(&mut journal, settings, now, &tell);
    forget(&mut journal, logins, now);
    let mut owners = HashSet::new();
    for login in logins {
        one(provider, login, settings, path, now, &mut journal, &mut owners).await?;
    }
    report(&mut journal, settings, now, &tell);
    journal::save(path, &journal)
}

async fn one(
    provider: &Provider,
    login: &Login,
    settings: &Settings,
    path: &Path,
    now: i64,
    journal: &mut Journal,
    owners: &mut HashSet<String>,
) -> io::Result<()> {
    let due = |journal: &Journal| {
        let resets = journal.accounts.get(&login.id).map(|account| account.resets.as_slice()).unwrap_or_default();
        plan::units(&login.id, resets, settings.lead_ms)
            .into_iter()
            .find(|unit| plan::spend_now(unit, journal.claims.get(&unit.key), now))
    };
    let spending = due(journal).is_some();
    let reading = plan::read_now(journal.accounts.get(&login.id), spending, now);
    if !reading && !spending {
        owners.extend(journal.accounts.get(&login.id).and_then(|account| account.owner.clone()));
        return Ok(());
    }
    let access = login.open(now).await;
    let account = journal.accounts.entry(login.id.clone()).or_default();
    account.provider = login.provider.into();
    account.label = login.label.clone();
    if reading {
        let answer = match &access {
            Ok(access) => provider.read(access).await,
            Err(failure) => Err(failure.clone()),
        };
        match answer {
            Ok(reading) => {
                account.succeeded(reading.resets, reading.owner, now);
                journal.told.retain(|key, _| !key.starts_with(&format!("unread:{}:", login.id)));
                settle(journal, &login.id, settings.lead_ms);
            }
            Err(failure) => account.failed(&failure, now),
        }
    }
    // Two keys of one account hold the same resets.
    let owner = journal.accounts.get(&login.id).and_then(|account| account.owner.clone());
    if owner.is_some_and(|owner| !owners.insert(owner)) {
        journal.accounts.remove(&login.id);
        return Ok(());
    }
    let (Some(unit), Ok(access)) = (due(journal), access) else { return Ok(()) };
    let claim = plan::started(journal.claims.get(&unit.key), now);
    let request = plan::request_id(&unit.key, claim.refusals);
    journal.claims.insert(unit.key.clone(), claim.clone());
    journal::save(path, journal)?;
    let outcome = provider.spend(&access, &unit.reset, &request).await;
    crate::qlog!("limit resets: {} {}: {outcome:?}", login.label, unit.reset.window);
    journal.claims.insert(unit.key, plan::answered(claim, outcome));
    // The next pass reads what is left.
    if let Some(account) = journal.accounts.get_mut(&login.id) {
        account.read_at_ms = 0;
    }
    journal::save(path, journal)
}

fn settle(journal: &mut Journal, id: &str, lead_ms: i64) {
    let listed: HashSet<String> = journal
        .accounts
        .get(id)
        .map(|account| plan::units(id, &account.resets, lead_ms).into_iter().map(|unit| unit.key).collect())
        .unwrap_or_default();
    let prefix = format!("{id}/");
    for (key, claim) in journal.claims.iter_mut().filter(|(key, _)| key.starts_with(&prefix)) {
        plan::settle_missing(claim, listed.contains(key));
    }
}

/// Pure: an account whose sign-in vanished stays while it holds a reset that can
/// still burn, so that the owner hears of it. Old records go.
fn forget(journal: &mut Journal, logins: &[Login], now: i64) {
    let known: HashSet<&str> = logins.iter().map(|login| login.id.as_str()).collect();
    journal.accounts.retain(|id, account| {
        if known.contains(id.as_str()) {
            return true;
        }
        account.failed(&Failure::new("login_missing"), now);
        account.resets.iter().any(|reset| reset.expires_at_ms.is_some_and(|at| at > now - DAY))
    });
    journal.claims.retain(|_, claim| now - claim.last_at_ms < 120 * DAY);
    journal.told.retain(|_, at| now - *at < 120 * DAY);
}

impl Account {
    fn succeeded(&mut self, resets: Vec<super::Reset>, owner: Option<String>, now: i64) {
        *self = Self {
            provider: std::mem::take(&mut self.provider),
            label: std::mem::take(&mut self.label),
            owner,
            read_at_ms: now,
            resets,
            ..Self::default()
        };
    }

    fn failed(&mut self, failure: &Failure, now: i64) {
        self.retry_at_ms = plan::retry_at(failure, self.failures, now);
        self.failures += 1;
        self.failing_since_ms.get_or_insert(now);
        self.failure = Some(failure.reason.clone());
    }
}

/// Everything new goes into one letter; what was not kept is tried again.
fn report(journal: &mut Journal, settings: &Settings, now: i64, tell: impl Fn(String, bool) -> bool) {
    let letters = letters::pending(journal, settings.lead_ms, now);
    if letters.is_empty() {
        return;
    }
    let important = letters.iter().any(|letter| letter.important);
    let text = letters.iter().map(|letter| letter.text.as_str()).collect::<Vec<_>>().join("\n");
    if tell(text, important) {
        journal.told.extend(letters.into_iter().map(|letter| (letter.key, now)));
    }
}

fn tell(store: &ChannelStore, settings: &Settings, text: String, important: bool) -> bool {
    let nonce: String = Sha256::digest(text.as_bytes())[..16].iter().map(|byte| format!("{byte:02x}")).collect();
    let letter = json!({
        "topic": super::super::lease_queue::TOPIC, "me": "herder-limits", "nonce": nonce,
        "tag": if important { "important" } else { "report" },
        "to": settings.notify, "text": format!("Бесплатные сбросы лимитов (для владельца):\n{text}"),
    });
    let sent = mailbox::Context::now("limit-resets".into())
        .map_err(|error| error.to_string())
        .and_then(|ctx| mailbox::call(store, "mailbox_post", letter, &ctx).map_err(str::to_owned));
    if let Err(error) = &sent {
        crate::qlog!("limit resets: letter not kept: {error}");
    }
    sent.is_ok()
}

#[cfg(test)]
#[path = "tick_tests.rs"]
mod tests;
