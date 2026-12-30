//! The goal tree in the answers of `goal_set` and `goal_list`: for a branch
//! what it needs and how the items under it stand, for an item the ids of
//! the items above it.

use super::channel::tree;
use super::channel::{Channel, Task};
use serde_json::{Value, json};

/// Adds the place of an item in the tree to its JSON.
pub fn annotate(channel: &Channel, task: &Task, now_ms: i64, value: &mut Value) {
    let path: Vec<&str> = tree::path(channel, task).iter().map(|above| above.id.as_str()).collect();
    if !path.is_empty() {
        value["path"] = json!(path);
    }
    if tree::branch(channel, task) {
        let need = tree::need(channel, task, now_ms);
        value["need"] = json!(need.word());
        if let Some(reason) = need.reason() {
            value["reason"] = json!(reason);
        }
        value["children"] = json!(tree::counts(channel, task));
    }
}

/// The items of a topic once `task` is changed: the tree reads nothing else,
/// and an answer must describe the item as it is now.
pub fn after(channel: &Channel, task: &Task) -> Channel {
    let mut next = Channel { tasks: channel.tasks.clone(), children: channel.children.clone(), members: channel.members.clone(), ..Channel::default() };
    tree::record(&mut next, super::channel::task_key(&task.id), task.clone());
    next
}

/// The hint of `goal_set`: what the tree says first, then the rest.
pub fn with_hint(channel: &Channel, task: &Task, rest: Option<String>) -> Option<String> {
    let parts: Vec<String> = [tree::hint(channel, task), rest].into_iter().flatten().collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// The file where herder notes whom it told the goal of a topic.
#[cfg(unix)]
const TOLD: &str = "tree-told.jsonl";

/// The two lines for `me` the first time it joins a topic with a goal or
/// reads its list, once per topic and agent. Best effort: a lost mark only
/// repeats two lines.
#[cfg(unix)]
pub fn tell_once(store: &super::channel_store::ChannelStore, topic: &str, me: &str, channel: &Channel) -> Option<String> {
    let me = me.trim();
    let lines = tree::orientation(channel, me).filter(|_| !me.is_empty())?;
    let path = store.root().join(TOLD);
    let mark = json!({"topic": topic, "me": me}).to_string();
    let told = std::fs::read_to_string(&path).unwrap_or_default();
    if told.lines().any(|line| line == mark) {
        return None;
    }
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&path).ok()?;
    writeln!(file, "{mark}").ok()?;
    Some(lines)
}
