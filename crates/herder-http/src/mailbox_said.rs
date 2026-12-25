//! Reads what woken sessions wrote and sends the answers in it as letters.
//! The decisions are in `coordination::mailbox_said`.

use crate::mailbox::Owners;
use herder::application::coordination::{
    channel_store::ChannelStore,
    mailbox::Context,
    mailbox_said::{Listen, finished_words, is_over, listens, next_try, send},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    io,
    sync::Arc,
    time::{Duration, SystemTime},
};

const TICK: Duration = Duration::from_secs(30);
/// One slow session must not hold the answers of the others for long.
const READ: Duration = Duration::from_secs(30);

/// Readings of one member since its last wake.
#[derive(Clone, Copy, Debug)]
struct Heard {
    woken_at_ms: i64,
    tries: usize,
    /// `None` when its turn is over and read.
    next_ms: Option<i64>,
}

/// What a session shows: its `session_status` first, then its newest messages,
/// so that a finished turn is read whole.
#[derive(Clone, Debug, Default)]
pub struct Shown {
    pub status: Value,
    pub page: Value,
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
        F: Fn(String) -> R,
        R: Future<Output = Option<Shown>>,
    {
        let all = tokio::task::block_in_place(|| open_letters(store, &mut self.files, now_ms))?;
        self.heard.retain(|(topic, member), _| all.iter().any(|l| l.topic == *topic && l.member == *member));
        let mut due = Vec::new();
        for listen in all {
            let id = (listen.topic.clone(), listen.member.clone());
            let first = Heard { woken_at_ms: listen.woken_at_ms, tries: 1, next_ms: Some(next_try(0, listen.woken_at_ms)) };
            let heard = self.heard.entry(id).or_insert(first);
            if heard.woken_at_ms != listen.woken_at_ms {
                *heard = first;
            }
            if heard.next_ms.is_some_and(|at| at <= now_ms) {
                due.push(listen);
            }
        }
        let shown = futures_util::future::join_all(due.iter().map(|listen| read(listen.session.clone()))).await;
        for (listen, shown) in due.iter().zip(shown) {
            let shown = shown.unwrap_or_default();
            let over = is_over(&shown.status, listen.woken_at_ms);
            let words = finished_words(&shown.page, over);
            let sent = tokio::task::block_in_place(|| send(store, listen, &words));
            match &sent {
                Ok(seqs) if !seqs.is_empty() => {
                    herder::qlog!("mailbox answer taken topic={} member={} letters={seqs:?}", listen.topic, listen.member);
                }
                Ok(_) => {}
                Err(error) => herder::qlog!("mailbox answer failed topic={} member={}: {error}", listen.topic, listen.member),
            }
            if let Some(heard) = self.heard.get_mut(&(listen.topic.clone(), listen.member.clone())) {
                heard.next_ms = (!over || sent.is_err()).then(|| next_try(heard.tries, now_ms));
                heard.tries += 1;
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

/// `session_status`, then `session_messages`, through the session's owner.
async fn shown(owners: Arc<Owners>, session: String) -> Option<Shown> {
    let read = async {
        let status = owners.clone().read("session_status", &session).await?;
        let page = owners.read("session_messages", &session).await?["page"].take();
        Some(Shown { status, page })
    };
    tokio::time::timeout(READ, read).await.ok().flatten()
}

pub fn spawn(store: ChannelStore, owners: Arc<Owners>) {
    tokio::spawn(async move {
        let mut listener = Listener::default();
        loop {
            tokio::time::sleep(TICK).await;
            let round = match Context::now("said".into()) {
                Ok(now) => listener.round(&store, now.now_ms, |session| shown(owners.clone(), session)).await,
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
