//! Read edge for the goal tools and the mailbox's regular reconciliation.
use super::channel::{
    scoped_plan::{Plan, Scope},
    Channel,
};
use super::channel_store::ChannelStore;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::Arc,
};

pub fn all(store: &ChannelStore) -> io::Result<Vec<(String, Channel)>> {
    Ok(store
        .topics()?
        .into_iter()
        .filter_map(|topic| {
            let path = store.topic_path(&topic)?;
            store.read(&path).ok().map(|channel| (topic, channel))
        })
        .collect())
}

pub fn snapshot(channels: &[(String, Channel)]) -> Arc<Plan> {
    Arc::new(Plan::from_channels(
        channels
            .iter()
            .map(|(topic, channel)| (topic.as_str(), channel)),
    ))
}

pub(super) fn uses_qualified_after(channel: &Channel) -> bool {
    references(channel).any(|id| id.contains('/'))
}

pub fn scope(topic: &str, channel: &mut Channel, plan: &Arc<Plan>) {
    scope_for(topic, channel, plan, &[]);
}

/// Include proposed prerequisites before the change is written to the topic.
pub(super) fn scope_for(topic: &str, channel: &mut Channel, plan: &Arc<Plan>, proposed: &[String]) {
    if uses_qualified_after(channel) || proposed.iter().any(|id| id.contains('/')) {
        channel.scope = Some(Scope::new(topic, plan.clone(), channel));
    }
}

fn references(channel: &Channel) -> impl Iterator<Item = &str> {
    channel
        .tasks
        .values()
        .flat_map(|task| task.after.iter().map(String::as_str))
}

fn referenced<'a>(refs: impl IntoIterator<Item = &'a str>) -> impl Iterator<Item = &'a str> {
    refs.into_iter()
        .filter_map(|id| id.trim().split_once('/').map(|(topic, _)| topic))
}

/// Mutations and single-topic reads only need the reachable topics, not a
/// replay of the entire board. No topic lock is held while reading another.
pub fn reachable(
    store: &ChannelStore,
    topic: &str,
    local: &Channel,
    proposed: &[String],
) -> Arc<Plan> {
    let mut pending: Vec<_> =
        referenced(references(local).chain(proposed.iter().map(String::as_str)))
            .map(str::to_owned)
            .collect();
    let mut seen = BTreeSet::from([topic.to_owned()]);
    let mut channels = BTreeMap::new();
    while let Some(other) = pending.pop() {
        if !seen.insert(other.clone()) {
            continue;
        }
        let Some(channel) = store
            .topic_path(&other)
            .and_then(|path| store.read(&path).ok())
        else {
            continue;
        };
        pending.extend(referenced(references(&channel)).map(str::to_owned));
        channels.insert(other, channel);
    }
    Arc::new(Plan::from_channels(
        channels
            .iter()
            .map(|(topic, channel)| (topic.as_str(), channel)),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::coordination::channel::fold;

    #[test]
    fn only_a_topic_with_explicit_refs_needs_an_overlay() {
        let mut a =
            fold(r#"{"type":"task","id":"a","from":"a","text":"a","after":["other/x","same"]}"#);
        assert_eq!(referenced(references(&a)).collect::<Vec<_>>(), ["other"]);
        assert!(uses_qualified_after(&a));
        scope("a", &mut a, &snapshot(&[]));
        assert!(a.scope.is_some());
        let mut b = fold(r#"{"type":"task","id":"b","from":"b","text":"b","after":["same"]}"#);
        assert!(!uses_qualified_after(&b));
        scope("b", &mut b, &snapshot(&[]));
        assert!(b.scope.is_none());
        scope_for("b", &mut b, &snapshot(&[]), &["other/x".to_owned()]);
        assert!(b.scope.is_some());
    }
}
