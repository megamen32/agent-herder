//! Shared ordering and project occupancy for the scheduler and its read-only explanation.
use super::{Channel, GoalState, Standing, Task, WorkerModels, Slots, is_hands, standing};
use crate::application::coordination::channel::{chains, gains};
use std::cmp::Reverse;

pub(in crate::application::coordination) fn occupied(channel: &Channel, topic: &str, models: &WorkerModels, slots: &Slots, task: &Task, now: i64) -> bool {
    let Some(who) = task.assignee.as_deref() else { return false; };
    match standing(channel, task, now) {
        Standing::Branch => task.goal.state == GoalState::Active
            && (is_hands(who) || models.places.values().any(|place| place.members.iter().any(|member| member == who))),
        Standing::Held | Standing::Asked => is_hands(who) && !slots.only_waits(topic, task),
        _ => false,
    }
}

pub(super) fn ranked_queue<'a, T>(channel: &Channel, queue: impl IntoIterator<Item = (&'a String, &'a Task, T)>) -> Vec<(&'a String, &'a Task, T)> {
    let mut queue: Vec<_> = queue.into_iter().collect();
    let (chains, gains) = (chains(channel), gains(channel));
    queue.sort_by_cached_key(|(key, task, _)| (!task.urgent, gains.get(*key).copied(), Reverse(chains.get(*key).copied())));
    queue
}

pub(in crate::application::coordination) fn queue_order<'a>(channel: &Channel, queue: impl Iterator<Item = (&'a String, &'a Task)>) -> impl Iterator<Item = (&'a String, &'a Task)> {
    ranked_queue(channel, queue.map(|(key, task)| (key, task, ()))).into_iter().map(|(key, task, ())| (key, task))
}
