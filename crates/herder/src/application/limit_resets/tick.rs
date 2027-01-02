//! Edge: one pass over the accounts every few minutes. The journal is on disk
//! before a provider is asked to spend, so a crash in between is seen later as
//! an attempt without an answer and repeated under the same request id.
use super::{
    Failure, Outcome,
    journal::{self, Journal},
    letters, plan, reconcile,
    settings::{self, Settings},
};
use crate::{
    adapters::limit_resets::{Access, Endpoints, Login, Provider, logins},
    application::coordination::{channel_store::ChannelStore, mailbox},
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{collections::HashSet, io, path::Path, time::Duration};

const EVERY: Duration = Duration::from_secs(300);
const START_AFTER: Duration = Duration::from_secs(60);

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

pub(super) fn lock(path: &Path) -> io::Result<Option<std::fs::File>> {
    std::fs::create_dir_all(path.parent().ok_or_else(|| io::Error::other("journal has no directory"))?)?;
    let file = std::fs::File::create(path.with_extension("lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => Err(error),
    }
}

/// Run a timer pass with an explicit provider edge and clock.
pub async fn run_pass(
    provider: &Provider, logins: &[Login], settings: &Settings, path: &Path, now: i64,
) -> io::Result<()> {
    if settings.enabled && let Some(_lock) = lock(path)? {
        pass(provider, logins, settings, path, now, |_, _| false).await?;
    }
    Ok(())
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
    let known = logins.iter().map(|login| login.id.as_str()).collect();
    reconcile::forget(&mut journal, &known, now);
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
    let id = &login.id;
    let spending = reconcile::due(journal, id, settings, now).is_some();
    let looking = reconcile::look_now(journal, id, settings, login.look_is_a_turn(), now);
    let reading = plan::read_now(journal.accounts.get(id), spending, now);
    if !reading && !spending && !looking {
        reconcile::first_of_owner(journal, id, owners);
        return Ok(());
    }
    let access = login.open(provider, now).await;
    if reading {
        read(provider, login, &access, settings, now, journal).await;
    }
    if !reconcile::first_of_owner(journal, id, owners) {
        return Ok(());
    }
    if reconcile::look_now(journal, id, settings, login.look_is_a_turn(), now) {
        let answer = match &access {
            Ok(access) => provider.usage(access, now).await,
            Err(failure) => Err(failure.clone()),
        };
        reconcile::looked(journal, id, answer, now);
        // The look may have made a reset due that was listed hours ago.
        let spending = reconcile::due(journal, id, settings, now).is_some();
        if spending && !reading && plan::read_now(journal.accounts.get(id), true, now) {
            read(provider, login, &access, settings, now, journal).await;
        }
    }
    let (Some(unit), Ok(access)) = (reconcile::due(journal, id, settings, now), access) else {
        return Ok(());
    };
    let outcome = claim(provider, &access, path, journal, (id, &unit), now, false).await?;
    crate::qlog!("limit resets: {} {}: {outcome:?}", login.label, unit.reset.window);
    Ok(())
}

pub(super) async fn claim(
    provider: &Provider, access: &Access, path: &Path, journal: &mut Journal,
    (id, unit): (&str, &plan::Unit), now: i64, manual: bool,
) -> io::Result<Outcome> {
    let request = reconcile::start(journal, unit, now);
    journal.claims.get_mut(&unit.key).expect("start wrote the claim").manual |= manual;
    journal::save(path, journal)?;
    let outcome = provider.spend(access, &unit.reset, &request).await;
    reconcile::finish(journal, id, unit, outcome.clone());
    journal::save(path, journal)?;
    Ok(outcome)
}

async fn read(
    provider: &Provider,
    login: &Login,
    access: &Result<Access, Failure>,
    settings: &Settings,
    now: i64,
    journal: &mut Journal,
) {
    let answer = match access {
        Ok(access) => provider.read(access).await.map(|reading| (reading.resets, reading.owner)),
        Err(failure) => Err(failure.clone()),
    };
    reconcile::learn(journal, &login.id, (login.provider, &login.label), answer, settings.lead_ms, now);
}

/// Everything new goes into one letter; what was not kept is tried again.
fn report(journal: &mut Journal, settings: &Settings, now: i64, tell: impl Fn(String, bool) -> bool) {
    let letters = letters::pending(journal, settings, now);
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
