//! The brief view of the goal tree (`goal_list {brief: true}`): branches only,
//! so one coordinator can oversee many projects. No item texts, no harness
//! lists. Without a topic the answer stays under `BUDGET`: what waits for the
//! owner or a decision first, then what is stuck, then what moves; whatever
//! does not fit is counted per topic, never dropped silently. A goal may name
//! a goal of another topic as `parent` (`topic/id`): that only places it here.
//! See docs/goal-tree.md, "Above the projects".

use super::channel::tree::{self, Need};
use super::channel::{Channel, GoalState, Task, task_key};
use super::goals::NOT_A_TASK;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// The most JSON the view of all topics returns.
pub const BUDGET: usize = 8 * 1024;
/// How much of a first line a title or a decision keeps.
pub const TITLE_CHARS: usize = 120;

fn short(line: &str) -> String {
    let line = line.trim();
    match line.char_indices().nth(TITLE_CHARS) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.into(),
    }
}

fn cyrillic(line: &str) -> bool {
    line.chars().any(|c| ('\u{400}'..='\u{4ff}').contains(&c))
}

/// Advisory only: ask for an explicit readable title when an item is first filed.
pub(super) fn with_title_advice(
    new_item: bool,
    title: Option<&str>,
    hint: Option<String>,
) -> Option<String> {
    let readable = title.map(str::trim).is_some_and(|title| {
        let path_only = title.starts_with('/')
            || title.starts_with('\\')
            || title.starts_with("./")
            || title.starts_with("../")
            || (title.as_bytes().get(1) == Some(&b':') && title.contains(['/', '\\']))
            || (title.split_whitespace().count() == 1 && title.contains(['/', '\\']));
        cyrillic(title) && !path_only
    });
    if !new_item || readable {
        return hint;
    }
    let advice = "Please add a short Russian title with goal_set: pass the item id and title (one line, up to 80 characters).";
    Some(match hint {
        Some(hint) => format!("{hint}\n{advice}"),
        None => advice.into(),
    })
}

/// The title written for the owner; without one a short Russian line of the
/// text if it has one, else its first line.
pub fn title(task: &Task) -> String {
    if let Some(title) = task.title.as_deref().filter(|title| !title.trim().is_empty()) {
        return short(title.trim());
    }
    let text = &task.goal.text;
    let russian = text.lines().map(str::trim).find(|line| cyrillic(line) && line.chars().count() <= TITLE_CHARS);
    short(russian.unwrap_or_else(|| text.lines().next().unwrap_or_default()))
}

fn first(text: &Option<String>) -> Option<String> {
    let line = text.as_deref()?.lines().map(str::trim).find(|line| !line.is_empty())?;
    Some(short(line))
}

/// One item in brief form: never its text.
pub fn node(channel: &Channel, task: &Task, now_ms: i64) -> Value {
    let mut value = Map::new();
    value.insert("id".into(), json!(task.id));
    if let Some(level) = task.level.as_deref().filter(|level| !level.trim().is_empty()) {
        value.insert("level".into(), json!(level));
    }
    value.insert("title".into(), json!(title(task)));
    if tree::branch(channel, task) {
        let need = tree::need(channel, task, now_ms);
        value.insert("need".into(), json!(need.word()));
        if let Some(reason) = need.reason() {
            value.insert("reason".into(), json!(reason));
        }
        let counts = json!(tree::counts(channel, task));
        let some: Map<String, Value> = counts.as_object().into_iter().flatten().filter(|(_, n)| *n != 0).map(|(k, n)| (k.clone(), n.clone())).collect();
        value.insert("children".into(), Value::Object(some));
    } else {
        value.insert("state".into(), json!(task.goal.state));
    }
    if let Some(measure) = &task.measure {
        value.insert("measure".into(), json!(measure));
    }
    if let Some(decision) = first(&task.goal.note) {
        value.insert("decision".into(), json!(decision));
    }
    if let Some(ask) = task.question.as_ref().filter(|_| task.needs_owner) {
        value.insert("question".into(), json!(short(&ask.text)));
    }
    Value::Object(value)
}

/// Where a branch stands in the order of the view.
fn rank(channel: &Channel, task: &Task, now_ms: i64) -> (u8, &'static str) {
    match tree::need(channel, task, now_ms) {
        Need::Owner => (0, "owner"),
        Need::Decide { .. } => (1, "decide"),
        _ if task.goal.state == GoalState::Blocked || tree::counts(channel, task).stuck > 0 => (2, "stuck"),
        _ => (3, "moving"),
    }
}

type Key = (String, String);

struct Branch<'a> {
    topic: &'a str,
    task: &'a Task,
    channel: &'a Channel,
    rank: (u8, &'static str),
    up: Option<Key>,
    /// Its brief form, read once.
    value: Value,
}

/// The open branches of every readable topic, with the branch each is under.
fn branches<'a>(topics: &'a [(String, Option<Channel>)], now_ms: i64) -> BTreeMap<Key, Branch<'a>> {
    let mut all: BTreeMap<Key, Branch> = BTreeMap::new();
    for (topic, channel) in topics {
        let Some(channel) = channel else { continue };
        let open = |task: &&Task| task.goal.state.open() && !tree::cancelled(channel, task);
        let branch = |task: &&Task| tree::branch(channel, task);
        for task in channel.tasks.values().filter(open).filter(branch) {
            let up = tree::parent_of(channel, task).map(|parent| (topic.clone(), task_key(&parent.id)));
            let key = (topic.clone(), task_key(&task.id));
            let value = node(channel, task, now_ms);
            all.insert(key, Branch { topic, task, channel, rank: rank(channel, task, now_ms), up, value });
        }
    }
    // Under a closed item an open branch stands as a root.
    let known: BTreeSet<Key> = all.keys().cloned().collect();
    for branch in all.values_mut() {
        branch.up = branch.up.take().filter(|up| known.contains(up));
    }
    // Goals placed under a goal of another topic, unless that makes a circle.
    let cross: Vec<(Key, Key)> = all
        .iter()
        .filter(|(_, b)| b.up.is_none())
        .filter_map(|(key, b)| {
            let (topic, id) = tree::above_topic(b.task)?;
            let target = (topic.to_owned(), task_key(id));
            all.contains_key(&target).then(|| (key.clone(), target))
        })
        .collect();
    let links: BTreeMap<Key, Key> = cross.iter().cloned().collect();
    let up_of = |key: &Key| all.get(key).and_then(|b| b.up.clone()).or_else(|| links.get(key).cloned());
    let fine: Vec<(Key, Key)> = cross
        .into_iter()
        .filter(|(key, target)| {
            let mut seen = BTreeSet::new();
            let mut at = Some(target.clone());
            while let Some(next) = at {
                if next == *key || !seen.insert(next.clone()) {
                    return next != *key;
                }
                at = up_of(&next);
            }
            true
        })
        .collect();
    for (key, target) in fine {
        if let Some(branch) = all.get_mut(&key) {
            branch.up = Some(target);
        }
    }
    all
}

fn render(all: &BTreeMap<Key, Branch>, order: &[Key], shown: &BTreeSet<Key>, key: &Key) -> Value {
    let branch = &all[key];
    let mut value = branch.value.clone();
    let parent_topic = branch.up.as_ref().map(|up| up.0.as_str());
    if parent_topic.is_some_and(|topic| topic != branch.topic) {
        value["topic"] = json!(branch.topic);
    }
    let under: Vec<Value> = order
        .iter()
        .filter(|child| shown.contains(*child) && all[*child].up.as_ref() == Some(key))
        .map(|child| render(all, order, shown, child))
        .collect();
    if !under.is_empty() {
        value["under"] = json!(under);
    }
    value
}

/// Items of a topic without a tree, in one line.
fn plain(topic: &str, channel: &Channel) -> Value {
    let open: Vec<&Task> = channel.tasks.values().filter(|task| task.goal.state.open()).collect();
    let stuck = open.iter().filter(|task| task.goal.state == GoalState::Blocked).count();
    let owner = open.iter().filter(|task| task.needs_owner).count();
    json!({"topic": topic, "open": open.len(), "stuck": stuck, "owner": owner})
}

fn view(topics: &[(String, Option<Channel>)], all: &BTreeMap<Key, Branch>, order: &[Key], shown: &BTreeSet<Key>) -> Value {
    let mut entries = Vec::new();
    let mut unreadable = Vec::new();
    for (topic, channel) in topics {
        let Some(channel) = channel else {
            unreadable.push(topic.clone());
            continue;
        };
        let mine: Vec<&Key> = order.iter().filter(|key| key.0 == *topic).collect();
        if mine.is_empty() {
            entries.push(plain(topic, channel));
            continue;
        }
        let roots: Vec<Value> = order
            .iter()
            .filter(|key| key.0 == *topic && shown.contains(*key))
            .filter(|key| all[*key].up.as_ref().is_none_or(|up| !shown.contains(up)))
            .map(|key| render(all, order, shown, key))
            .collect();
        let mut hidden: BTreeMap<&str, usize> = BTreeMap::new();
        for key in mine.into_iter().filter(|key| !shown.contains(*key)) {
            *hidden.entry(all[key].rank.1).or_default() += 1;
        }
        let mut entry = json!({"topic": topic, "tree": roots});
        if !hidden.is_empty() {
            entry["hidden"] = json!(hidden);
        }
        entries.push(entry);
    }
    let mut value = json!({"topics": entries, "note": NOT_A_TASK});
    if !unreadable.is_empty() {
        value["unreadable"] = json!(unreadable);
    }
    value
}

/// The first `count` branches in order, with the branches they are under.
fn with_above(all: &BTreeMap<Key, Branch>, order: &[Key], count: usize) -> BTreeSet<Key> {
    let mut shown = BTreeSet::new();
    for key in order.iter().take(count) {
        let mut at = Some(key.clone());
        while let Some(next) = at.filter(|next| shown.insert(next.clone())) {
            at = all[&next].up.clone();
        }
    }
    shown
}

/// The brief view of these topics in at most `budget` bytes of JSON.
pub fn all(topics: &[(String, Option<Channel>)], now_ms: i64, budget: usize) -> Value {
    let found = branches(topics, now_ms);
    let mut order: Vec<Key> = found.keys().cloned().collect();
    let gains = |b: &Branch| tree::gain(b.channel, b.task);
    order.sort_by_cached_key(|key| {
        let b = &found[key];
        (b.rank.0, gains(b), key.clone())
    });
    let fits = |count: usize| view(topics, &found, &order, &with_above(&found, &order, count)).to_string().len() <= budget;
    // The longest beginning of the order that fits.
    let (mut low, mut high) = (0, order.len());
    while low < high {
        let middle = (low + high).div_ceil(2);
        if fits(middle) { low = middle } else { high = middle - 1 }
    }
    view(topics, &found, &order, &with_above(&found, &order, low))
}

/// Every branch of one topic.
pub fn topic(name: &str, channel: &Channel, now_ms: i64) -> Value {
    all(&[(name.to_owned(), Some(channel.clone()))], now_ms, usize::MAX)
}

/// One item with its full text, the items above it and those right under it.
pub fn item(name: &str, channel: &Channel, id: &str, now_ms: i64) -> Option<Value> {
    let task = channel.tasks.get(&task_key(id))?;
    let mut full = serde_json::to_value(task).expect("task serializes");
    full["topic"] = json!(name);
    super::goal_tree::annotate(channel, task, now_ms, &mut full);
    let path: Vec<Value> = tree::path(channel, task).iter().map(|above| json!({"id": above.id, "title": title(above)})).collect();
    let children: Vec<Value> = tree::children(channel, task).iter().map(|child| node(channel, child, now_ms)).collect();
    Some(json!({"item": full, "path": path, "children": children, "note": NOT_A_TASK}))
}

/// Whether `goal_list` answers the brief view: asked for, one item by id, or
/// no topic at all (every item of every topic once answered 318,000
/// characters), unless `brief: false` or a hand-out question (`asks`).
pub fn wants_brief(topic: bool, id: bool, brief: Option<bool>, asks: bool) -> bool {
    id || brief == Some(true) || (!topic && !asks && brief != Some(false))
}

/// `goal_list` with `id` or `brief`: reads the topics and answers.
#[cfg(unix)]
pub fn read(store: &super::channel_store::ChannelStore, picked: Option<&str>, id: Option<&str>, now_ms: i64) -> Result<Value, super::channel::Code> {
    let load = |topic: &str| store.topic_path(topic).and_then(|path| store.read(&path).ok());
    match (picked, id) {
        (None, Some(_)) => Err("topic_or_cwd_required"),
        (Some(topic), Some(id)) => item(topic, &load(topic).ok_or("coordination_unavailable")?, id, now_ms).ok_or("task_not_found"),
        (Some(name), None) => Ok(topic(name, &load(name).ok_or("coordination_unavailable")?, now_ms)),
        (None, None) => {
            let names = store.topics().map_err(|_| "coordination_unavailable")?;
            let topics: Vec<(String, Option<Channel>)> = names.into_iter().map(|name| (name.clone(), load(&name))).collect();
            Ok(all(&topics, now_ms, BUDGET))
        }
    }
}

#[cfg(test)]
#[path = "goal_brief_tests.rs"]
mod tests;
