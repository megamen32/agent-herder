//! Topic-qualified reads of the existing `after` graph. This is a projection
//! of the channel replay, not another persisted plan.
use super::{task::Closure, task_key, validate_member, validate_topic, Channel, Task};
use std::{collections::BTreeMap, sync::Arc};
use work_graph::{Link, Lookup, Node};

pub fn valid_after(reference: &str) -> bool {
    match reference.trim().split_once('/') {
        Some((topic, id)) => validate_topic(topic).is_ok() && validate_member(id).is_ok(),
        None => validate_member(reference).is_ok(),
    }
}

pub fn key_of(topic: &str, id: &str) -> String {
    format!("{topic}/{}", task_key(id))
}

pub fn reference_key(topic: &str, reference: &str) -> String {
    match reference.trim().split_once('/') {
        Some((other, id)) => key_of(other, id),
        None => key_of(topic, reference),
    }
}

fn link(topic: &str, task: &Task) -> Link {
    Link {
        id: key_of(topic, &task.id),
        parent: None,
        after: task
            .after
            .iter()
            .map(|id| reference_key(topic, id))
            .collect(),
        closed: !task.goal.state.open(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub topic: String,
    pub id: String,
    pub(super) last_close: Option<Closure>,
    pub note: Option<String>,
    link: Link,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    items: BTreeMap<String, Item>,
    reverse: BTreeMap<String, Vec<String>>,
}

impl Plan {
    pub fn from_channels<'a>(channels: impl IntoIterator<Item = (&'a str, &'a Channel)>) -> Self {
        let mut plan = Self::default();
        for (topic, channel) in channels {
            for task in channel.tasks.values() {
                let link = link(topic, task);
                if !link.closed {
                    for prior in &link.after {
                        plan.reverse
                            .entry(prior.clone())
                            .or_default()
                            .push(link.id.clone());
                    }
                }
                plan.items.insert(
                    link.id.clone(),
                    Item {
                        topic: topic.into(),
                        id: task.id.clone(),
                        last_close: task.last_close.clone(),
                        note: task.goal.note.clone(),
                        link,
                    },
                );
            }
        }
        plan
    }

    pub fn item(&self, key: &str) -> Option<&Item> {
        self.items.get(key)
    }

    pub fn waiting_on(&self, topic: &str, task: &Task) -> Vec<String> {
        if !task.goal.state.open() {
            return Vec::new();
        }
        work_graph::unmet(self, &link(topic, task))
            .into_iter()
            .map(|node| node.id.clone())
            .collect()
    }

    pub fn waits_for_item(&self, key: &str) -> Vec<&Item> {
        self.reverse
            .get(key)
            .into_iter()
            .flatten()
            .filter_map(|id| {
                let item = self.item(id)?;
                work_graph::unmet(self, &item.link)
                    .iter()
                    .any(|node| node.id == key)
                    .then_some(item)
            })
            .collect()
    }
}

impl Lookup for Plan {
    type Node = Link;

    fn get(&self, key: &str) -> Option<&Link> {
        self.item(key).map(|item| &item.link)
    }
}

/// The local topic is always the caller's current replay (including under a
/// write lock); the snapshot supplies only other topics to this query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    pub topic: String,
    pub plan: Arc<Plan>,
    local: Arc<BTreeMap<String, Link>>,
}

impl Lookup for Scope {
    type Node = Link;

    fn get(&self, key: &str) -> Option<&Link> {
        if key
            .split_once('/')
            .is_some_and(|(topic, _)| topic == self.topic)
        {
            self.local.get(key)
        } else {
            self.plan.get(key)
        }
    }
}

impl Scope {
    pub fn new(topic: &str, plan: Arc<Plan>, channel: &Channel) -> Self {
        let local = channel
            .tasks
            .values()
            .map(|task| {
                let node = link(topic, task);
                (node.id.clone(), node)
            })
            .collect();
        Self {
            topic: topic.into(),
            plan,
            local: Arc::new(local),
        }
    }

    pub fn waiting_on(&self, task: &Task) -> Vec<String> {
        let current = link(&self.topic, task);
        let prefix = format!("{}/", self.topic);
        work_graph::unmet(self, &current)
            .into_iter()
            .map(|node| node.id.strip_prefix(&prefix).unwrap_or(&node.id).to_owned())
            .collect()
    }

    pub fn hint(&self, task: &Task) -> Option<String> {
        let id = key_of(&self.topic, &task.id);
        let mut parts = Vec::new();
        for reference in &task.after {
            let known = self.get(&reference_key(&self.topic, reference));
            match known {
                None => parts.push(format!(
                    "{reference}: no such item yet, so nothing waits for it."
                )),
                Some(before) if before.is_open() && work_graph::waits_for(self, before, &id) => {
                    parts.push(format!(
                        "{reference}: waits for this item itself, so neither waits."
                    ))
                }
                _ => {}
            }
        }
        (!parts.is_empty()).then(|| parts.join(" "))
    }

    pub fn local_id<'a>(&self, reference: &'a str) -> Option<&'a str> {
        match reference.trim().split_once('/') {
            Some((topic, id)) if topic == self.topic => Some(id),
            Some(_) => None,
            None => Some(reference),
        }
    }

    pub fn was_blocker(&self, task: &Task, before: &Item) -> bool {
        let mut prior = before.link.clone();
        prior.closed = false;
        !work_graph::waits_for(self, &prior, &key_of(&self.topic, &task.id))
    }

    pub fn remote_closed(&self, reference: &str) -> Option<&Item> {
        self.local_id(reference).is_none().then_some(())?;
        let item = self.plan.item(&reference_key(&self.topic, reference))?;
        item.link.closed.then_some(item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::coordination::channel::{fold, standing, Standing};

    #[test]
    fn cross_topic_last_close_unblocks_and_reverse_edges_are_real() {
        let a = fold(
            r#"{"type":"task","id":"ship","from":"a","text":"ship","after":["other/API","unknown/no"]}"#,
        );
        let mut b = fold(r#"{"type":"task","id":"api","from":"b","text":"api"}"#);
        let mut a = a;
        let snapshot =
            |a: &Channel, b: &Channel| Arc::new(Plan::from_channels([("app", a), ("other", b)]));
        a.scope = Some(Scope::new("app", snapshot(&a, &b), &a));
        let ship = &a.tasks["ship"];
        assert_eq!(standing(&a, ship, 0), Standing::After);
        let scope = a.scope.as_ref().unwrap();
        assert_eq!(scope.plan.waiting_on("app", ship), ["other/api"]);
        assert_eq!(scope.plan.waits_for_item("other/api")[0].id, "ship");
        assert!(scope.hint(ship).unwrap().starts_with("unknown/no:"));
        assert_eq!(scope.local_id("app/ship"), Some("ship"));
        assert_eq!(scope.local_id("other/api"), None);
        assert!(scope.remote_closed("other/api").is_none());
        b.tasks.get_mut("api").unwrap().goal.state = super::super::GoalState::Done;
        a.scope = Some(Scope::new("app", snapshot(&a, &b), &a));
        assert_eq!(standing(&a, &a.tasks["ship"], 0), Standing::Free);
        assert!(a
            .scope
            .as_ref()
            .unwrap()
            .remote_closed("other/api")
            .is_some());
        assert!(valid_after("other/API"));
        assert!(!valid_after("../api"));
    }

    #[test]
    fn cross_topic_cycles_do_not_create_blockers() {
        let a = fold(r#"{"type":"task","id":"x","from":"a","text":"x","after":["b/y"]}"#);
        let b = fold(r#"{"type":"task","id":"y","from":"b","text":"y","after":["a/x"]}"#);
        let plan = Plan::from_channels([("a", &a), ("b", &b)]);
        assert!(plan.waiting_on("a", &a.tasks["x"]).is_empty());
        assert!(plan.waits_for_item("a/x").is_empty());
    }
}
