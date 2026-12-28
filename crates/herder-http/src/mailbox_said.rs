//! Reads what woken sessions wrote and sends the answers in it as letters.
//! The decisions are in `coordination::mailbox_said`.

use crate::mailbox::Owners;
use futures_util::{StreamExt, stream::FuturesUnordered};
use herder::application::coordination::{
    channel_store::ChannelStore,
    mailbox::Context,
    mailbox_said::{Heard, Listen, finished_words, has_new_words, is_over, listens, send},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    io,
    sync::Arc,
    time::{Duration, SystemTime},
};

const TICK: Duration = Duration::from_secs(30);
/// For all reads of one session. A long claude.ai chat takes up to 40 seconds
/// for each of two; it holds nobody else's answer, only the next round.
const READ: Duration = Duration::from_secs(90);

/// Pages of a finished turn that are read; the last words come separately.
const PAGES: usize = 20;

/// What a session shows: its `session_status` first, then its messages, so that
/// a finished turn is read whole.
#[derive(Clone, Debug, Default)]
pub struct Shown {
    pub status: Value,
    pub page: Value,
    /// The newest finished answer, which may be past the first page.
    pub last: Option<String>,
}

#[derive(Default)]
pub struct Listener {
    /// By topic and member.
    heard: BTreeMap<(String, String), Heard>,
    /// By topic: the file as it was read and whom to listen to by it.
    files: HashMap<String, (Stamp, Vec<Listen>)>,
}

type Stamp = (u64, Option<SystemTime>);

impl Listener {
    /// One pass at `now_ms` over everyone whose words may hold an answer.
    pub async fn round<F, R>(&mut self, store: &ChannelStore, now_ms: i64, read: F) -> io::Result<()>
    where
        F: Fn(Listen, Heard) -> R,
        R: Future<Output = Option<Shown>>,
    {
        let all = tokio::task::block_in_place(|| open_letters(store, &mut self.files, now_ms))?;
        self.heard.retain(|(topic, member), _| all.iter().any(|l| l.topic == *topic && l.member == *member));
        let mut due: Vec<(Listen, Heard)> = Vec::new();
        for listen in all {
            let id = (listen.topic.clone(), listen.member.clone());
            let heard = Heard::of(self.heard.get(&id).copied(), &listen);
            self.heard.insert(id, heard);
            if heard.is_due(now_ms) {
                due.push((listen, heard));
            }
        }
        let reads = due.into_iter().map(|(listen, heard)| {
            let shown = read(listen.clone(), heard);
            async move { (listen, shown.await) }
        });
        let mut reads = reads.collect::<FuturesUnordered<_>>();
        while let Some((listen, shown)) = reads.next().await {
            let Some(shown) = shown else {
                // A failed status/messages/send read must not advance Heard.
                continue;
            };
            let over = is_over(&shown.status, listen.woken_at_ms);
            let mut words = finished_words(&shown.page, over);
            words.extend(shown.last.as_deref());
            let sent = tokio::task::block_in_place(|| send(store, &listen, &words));
            match &sent {
                Ok(seqs) if !seqs.is_empty() => {
                    herder::qlog!("mailbox answer taken topic={} member={} letters={seqs:?}", listen.topic, listen.member);
                }
                Ok(_) => {}
                Err(error) => herder::qlog!("mailbox answer failed topic={} member={}: {error}", listen.topic, listen.member),
            }
            if let Some(heard) = self.heard.get_mut(&(listen.topic.clone(), listen.member.clone())) {
                *heard = heard.after(&shown.status, sent.is_err(), now_ms);
            }
        }
        Ok(())
    }
}

/// Reads only the files that changed, so an idle mailbox costs one `stat` per topic.
fn open_letters(
    store: &ChannelStore,
    files: &mut HashMap<String, (Stamp, Vec<Listen>)>,
    now_ms: i64,
) -> io::Result<Vec<Listen>> {
    for topic in store.topics()? {
        let Some(path) = store.topic_path(&topic) else { continue };
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        let stamp = (meta.len(), meta.modified().ok());
        if files.get(&topic).is_none_or(|(seen, _)| *seen != stamp) {
            let found = listens(&store.read(&path)?, &topic, now_ms);
            files.insert(topic, (stamp, found));
        }
    }
    let all = files.values().flat_map(|(_, found)| found);
    Ok(all.filter(|listen| listen.is_open(now_ms)).cloned().collect())
}

/// `session_status`, then `session_messages`, through the session's owner. A
/// long session starts with its oldest page: while it works only its newest
/// finished answer is added, and all pages are read once, when its turn is over.
async fn shown<F, R>(listen: Listen, heard: Heard, ask: F) -> Option<Shown>
where
    F: Fn(&'static str, Value) -> R,
    R: Future<Output = Option<Value>>,
{
    let read = async {
        let status = ask("session_status", json!({})).await?;
        if !has_new_words(
            &status,
            listen.woken_at_ms,
            heard.last_activity_ms(),
            heard.was_running(),
            heard.needs_retry(),
        ) {
            return Some(Shown { status, page: json!({"messages": []}), last: None });
        }
        let mut page = ask("session_messages", json!({})).await?["page"].take();
        let mut last = None;
        if !page["next_cursor"].is_null() {
            last = ask("session_last_assistant", json!({})).await.and_then(|said| Some(said["text"].as_str()?.to_owned()));
            for _ in 1..PAGES {
                let cursor = page["next_cursor"].take();
                if cursor.is_null() || !is_over(&status, listen.woken_at_ms) {
                    break;
                }
                // The newest answer is in `last` in any case.
                let Some(mut next) = ask("session_messages", json!({"cursor": cursor})).await else { break };
                let mut next = next["page"].take();
                let rows = next["messages"].as_array_mut().map(std::mem::take).unwrap_or_default();
                page["messages"].as_array_mut()?.extend(rows);
                page["next_cursor"] = next["next_cursor"].take();
            }
        }
        Some(Shown { status, page, last })
    };
    tokio::time::timeout(READ, read).await.ok().flatten()
}

pub fn spawn(store: ChannelStore, owners: Arc<Owners>) {
    tokio::spawn(async move {
        let mut listener = Listener::default();
        loop {
            tokio::time::sleep(TICK).await;
            let round = match Context::now("said".into()) {
                Ok(now) => {
                    let read = |listen: Listen, heard: Heard| {
                        let (owners, session) = (owners.clone(), listen.session.clone());
                        shown(listen, heard, move |tool, more| {
                            let (owners, session) = (owners.clone(), session.clone());
                            async move { owners.read(tool, &session, more).await }
                        })
                    };
                    listener.round(&store, now.now_ms, read).await
                }
                Err(error) => Err(error),
            };
            if let Err(error) = round {
                herder::qlog!("mailbox answers round failed: {error}");
            }
        }
    });
}

#[cfg(test)]
#[path = "mailbox_said_tests.rs"]
mod tests;
