//! The planner or author to assign when a PR needs attention.

use super::{address, deferred::HERDER, tree, Channel, Task};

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::coordination::channel::fold;

    #[test]
    fn pull_repair_routes_to_the_planner_then_author_then_coordinator() {
        let c = fold(r#"{"type":"task","id":"p","text":"plan","from":"owner","lead":"planner"}
{"type":"task","id":"a","text":"a","from":"author","parent":"p"}"#);
        let t = &c.tasks["a"];
        assert_eq!(recipient(&c, "topic", t, 0), "planner");
        let no_parent = Task {
            parent: None,
            ..t.clone()
        };
        assert_eq!(recipient(&c, "topic", &no_parent, 0), "author");
        let owner = Task {
            goal: super::super::Goal {
                from: "owner".into(),
                ..no_parent.goal.clone()
            },
            ..no_parent
        };
        assert_eq!(
            recipient(&c, "topic", &owner, 0),
            "coordinator@agent-herder"
        );
    }
}
