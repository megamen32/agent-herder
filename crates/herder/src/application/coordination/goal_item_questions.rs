//! The owner inbox needs the questions, not a fully projected goal board.
//! Keep only this small projection and only for unchanged topic files.
use super::{channel::Channel, channel_store::ChannelStore};
use crate::application::owner_notices::{
    look::full_due,
    model::{first_line, TITLE_CHARS},
};
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, io, os::unix::fs::MetadataExt, path::PathBuf, sync::Mutex};

fn questions(topic: &str, channel: &Channel) -> Vec<Value> {
    channel
        .tasks
        .values()
        .filter(|task| task.goal.state.open())
        .filter_map(|task| {
            let question = task.question.as_ref()?;
            let title = [
                task.title.as_deref(),
                Some(task.goal.text.as_str()),
                Some(topic),
            ]
            .into_iter()
            .flatten()
            .map(|t| first_line(t, TITLE_CHARS))
            .find(|t| !t.is_empty())
            .unwrap_or_default();
            Some(
                json!({"topic":topic,"id":task.id,"title":title,"at":task.goal.at,
            "question":question,"remind":task.remind}),
            )
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp(u64, u64, u64, i64, i64, i64, i64);

fn stamp(stat: &fs::Metadata) -> Stamp {
    Stamp(
        stat.dev(),
        stat.ino(),
        stat.len(),
        stat.mtime(),
        stat.mtime_nsec(),
        stat.ctime(),
        stat.ctime_nsec(),
    )
}

#[derive(Default)]
struct Cache {
    root: PathBuf,
    topics: BTreeMap<String, (Stamp, Vec<Value>)>,
    last_full: Option<i64>,
}

static CACHED: Mutex<Option<Cache>> = Mutex::new(None);

pub(super) fn read(store: &ChannelStore, now_ms: i64) -> io::Result<Value> {
    let topics = store.topics()?;
    let now = now_ms / 1000;
    let mut held = CACHED.lock().unwrap_or_else(|e| e.into_inner());
    let cache = held.get_or_insert_with(Cache::default);
    if cache.root.as_path() != store.root() {
        *cache = Cache {
            root: store.root().to_path_buf(),
            ..Cache::default()
        };
    }
    let full = full_due(cache.last_full, now);
    let mut complete = true;
    let mut tasks = Vec::new();
    let mut seen = BTreeMap::new();
    for topic in topics {
        let Some(path) = store.topic_path(&topic) else {
            complete = false;
            continue;
        };
        let Ok(current) = fs::metadata(&path).map(|m| stamp(&m)) else {
            complete = false;
            continue;
        };
        let rows = match cache.topics.remove(&topic) {
            Some((saved, rows)) if !full && saved == current => rows,
            _ => match store.read(&path) {
                Ok(channel) => questions(&topic, &channel),
                Err(_) => {
                    complete = false;
                    continue;
                }
            },
        };
        tasks.extend_from_slice(&rows);
        seen.insert(topic, (current, rows));
    }
    cache.topics = seen;
    if full {
        cache.last_full = Some(now);
    }
    Ok(json!({"tasks":tasks,"complete":complete}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::coordination::channel::fold;

    #[test]
    fn only_open_item_questions_with_a_short_title() {
        let rows = questions("proj", &fold(&[
            json!({"type":"task","id":"explicit","from":"a","text":"Long","title":"Short",
                "state":"open","needsOwner":true,"question":{"text":"Pick?","options":["A"]}}),
            json!({"type":"task","id":"line","from":"a","text":"First\nSecond",
                "state":"open","needsOwner":true,"question":{"text":"Pick?","options":["A"]}}),
            json!({"type":"task","id":"closed","from":"a","text":"Done","state":"done","needsOwner":true,"question":{"text":"Pick?","options":["A"]}}),
            json!({"type":"task","id":"quiet","from":"a","text":"No question","state":"open"}),
        ].iter().map(Value::to_string).collect::<Vec<_>>().join("\n")));
        let mut titles: Vec<_> = rows
            .iter()
            .filter_map(|row| row["title"].as_str())
            .collect();
        titles.sort_unstable();
        assert_eq!(titles, ["First", "Short"]);
    }
}
