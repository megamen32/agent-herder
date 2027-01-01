//! At most one quiet report. No routing changes, no usage from other topics
//! in the report, and no mail when the project identity is ambiguous.
use super::{HOUR_MS, State, WEEK_MS, report};
use crate::application::coordination::{
    channel::{
        Channel, Kind, Outcome, PostDecision, PostInput, READ_ONLY_REPORT_VIA, Tag, coordinator,
        decide_post,
    },
    channel_store::ChannelStore,
    mailbox_session::canonical,
    timestamp,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io};

#[derive(Deserialize, Serialize)]
pub(crate) struct Pending {
    topic: String,
    recipient: String,
    session: String,
    at: i64,
}

fn candidates(state: &State, now: i64) -> BTreeMap<String, f64> {
    let mut projects: BTreeMap<String, f64> = BTreeMap::new();
    for account in state.accounts.values() {
        let Some(week) = report::current_week(account.week, now).filter(|w| {
            now - w.observed < HOUR_MS && account.attempted.is_some_and(|at| w.observed >= at)
        }) else {
            continue;
        };
        let start = week.reset - WEEK_MS;
        let mark = (now - start) as f64 * 100. / WEEK_MS as f64;
        if week.used_percent <= mark || account.inventory_unavailable {
            continue;
        }
        let mut project_totals: BTreeMap<&str, f64> = BTreeMap::new();
        for thread in account.threads.values() {
            let since = start.max(now - HOUR_MS);
            let usd: f64 = thread
                .calls
                .values()
                .filter(|c| (since..=now).contains(&c.at))
                .map(|c| report::reference_usd(&c.model, c.tokens))
                .sum();
            if usd > 0. {
                *project_totals.entry(&thread.project).or_default() += usd;
            }
        }
        for (id, usd) in &project_totals {
            projects
                .entry(format!("claude-web:{id}"))
                .and_modify(|cost| *cost = cost.max(*usd))
                .or_insert(*usd);
        }
        // A coordinator may be bound to the project or a session inside it.
        // Attribute either address to the whole project's observed cost.
        for (session, thread) in &account.threads {
            if let Some(&usd) = project_totals.get(thread.project.as_str()) {
                projects
                    .entry(format!("claude-web:{session}"))
                    .and_modify(|cost| *cost = cost.max(usd))
                    .or_insert(usd);
            }
        }
    }
    projects
}

fn binding(channel: &Channel, now: i64) -> Option<(String, String)> {
    let who = coordinator(channel, now)?;
    let session = canonical(channel.members.get(&who)?.session.as_deref()?);
    session.starts_with("claude-web:").then_some((who, session))
}

/// Select a live coordinator whose exact bound session appears in the
/// observed project. No guessing a mailbox topic from a project title.
pub(crate) fn prepare(
    store: &ChannelStore,
    state: &State,
    now: i64,
) -> io::Result<Option<Pending>> {
    let candidates = candidates(state, now);
    if candidates.is_empty() {
        return Ok(None);
    }
    let mut matches = Vec::new();
    for topic in store.topics()? {
        let Some(path) = store.topic_path(&topic) else {
            continue;
        };
        let channel = store.read(&path)?;
        if let Some((recipient, session)) = binding(&channel, now)
            && let Some(&usd) = candidates.get(&session)
        {
            matches.push((
                usd,
                Pending {
                    topic,
                    recipient,
                    session,
                    at: now,
                },
            ));
        }
    }
    matches.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.topic.cmp(&b.1.topic)));
    // A session claiming multiple projects is not a unique destination.
    let mut counts = BTreeMap::new();
    for (_, row) in &matches {
        *counts.entry(row.session.clone()).or_insert(0_u32) += 1;
    }
    Ok(matches
        .into_iter()
        .map(|(_, row)| row)
        .find(|row| counts[&row.session] == 1))
}

const TEXT: &str = "Расход Claude идёт быстрее недельной отметки. Для коротких шагов берите меньшую модель, если её хватает. Длинный остывший или почти полный тред лучше заменить новым с коротким брифом; то, что может подождать, вынесите в список дел. Сверить расход можно через discover_model_quotas {}. Это совет, работа не остановлена.";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Delivery {
    Delivered,
    Retry,
    Expired,
}

fn post(channel: &Channel, pick: &Pending, now: i64) -> Outcome<Delivery> {
    let nonce = format!("claude-usage-{}", pick.at);
    if channel.posts.iter().any(|p| {
        p.from == "herder"
            && p.via.as_deref() == Some(READ_ONLY_REPORT_VIA)
            && p.nonce.as_deref() == Some(nonce.as_str())
    }) {
        return Outcome {
            result: Delivery::Delivered,
            line: None,
        };
    }
    if super::due(Some(pick.at), now) {
        return Outcome {
            result: Delivery::Expired,
            line: None,
        };
    }
    if binding(channel, now) != Some((pick.recipient.clone(), pick.session.clone())) {
        return Outcome {
            result: Delivery::Retry,
            line: None,
        };
    }
    let input = PostInput {
        from: "herder",
        text: TEXT,
        kind: Kind::Message,
        tag: Some(Tag::Report),
        to: vec![pick.recipient.clone()],
        reply_to: None,
        paths: vec![],
        ttl_ms: None,
        nonce: Some(&nonce),
        via: Some(READ_ONLY_REPORT_VIA),
        verified: false,
    };
    match decide_post(channel, input, now, &timestamp(now), &nonce) {
        Ok(PostDecision::Append { line, .. }) => Outcome {
            result: Delivery::Delivered,
            line: Some(line),
        },
        Ok(PostDecision::Duplicate(_)) => Outcome {
            result: Delivery::Delivered,
            line: None,
        },
        Err(_) => Outcome {
            result: Delivery::Retry,
            line: None,
        },
    }
}

/// The durable pending delivery is kept on error. The next attempt first
/// sees any prior receipt under the channel's normal append lock.
pub(crate) fn send(store: &ChannelStore, pick: &Pending, now: i64) -> io::Result<Delivery> {
    let path = store
        .topic_path(&pick.topic)
        .ok_or_else(|| io::Error::other("invalid topic"))?;
    store.transact(&path, |channel| post(channel, pick, now))
}

#[cfg(test)]
mod tests;
