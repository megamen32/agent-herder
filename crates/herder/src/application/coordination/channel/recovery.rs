//! Recipient of a PR dependency repair when no worker route can take it.

use super::deferred::HERDER;
use super::{address, tree, Channel, Task};

pub(crate) fn recipient(channel: &Channel, topic: &str, task: &Task, now_ms: i64) -> String {
    let agent =
        |name: &&str| !matches!(*name, "owner" | HERDER) && !super::super::hand_out::is_hands(name);
    let path = tree::path(channel, task);
    let planner = std::iter::once(task)
        .chain(path.into_iter().rev())
        .find_map(|branch| {
            let lead = address::local_to(channel, topic, branch.lead.as_deref().filter(agent)?);
            if let Some(role) = address::role_of(channel, &lead) {
                let entry = channel.addresses.get(role)?;
                if address::standing(entry, now_ms) != address::Standing::Live {
                    return None;
                }
            }
            Some(lead)
        });
    let author = task.goal.from.as_str();
    planner
        .or_else(|| agent(&author).then(|| author.to_owned()))
        .unwrap_or_else(|| {
            if channel
                .addresses
                .get(address::COORDINATOR)
                .is_some_and(|entry| address::standing(entry, now_ms) == address::Standing::Live)
            {
                address::COORDINATOR.into()
            } else {
                "coordinator@agent-herder".into()
            }
        })
}
