//! Recipient of a PR dependency repair when no worker route can take it.

use super::deferred::HERDER;
use super::{address, tree, Channel, Task};

fn reachable(channel: &Channel, name: &str, now_ms: i64) -> bool {
    if let Some(role) = address::role_of(channel, name)
        && !channel.addresses.get(role).is_some_and(|entry| address::standing(entry, now_ms) == address::Standing::Live)
    { return false; }
    let holder = address::holder_of(channel, name);
    let member = holder.as_deref().unwrap_or(name);
    channel.members.get(member).is_some_and(|m| m.session.as_deref().is_some_and(|s| !s.is_empty()))
        && !channel.refused.contains_key(member)
}

pub(crate) fn recipient(channel: &Channel, topic: &str, task: &Task, now_ms: i64) -> String {
    let agent =
        |name: &&str| !matches!(*name, "owner" | HERDER) && !super::super::hand_out::is_hands(name);
    let path = tree::path(channel, task);
    let planner = std::iter::once(task)
        .chain(path.into_iter().rev())
        .find_map(|branch| {
            let lead = address::local_to(channel, topic, branch.lead.as_deref().filter(agent)?);
            reachable(channel, &lead, now_ms).then_some(lead)
        });
    let author = task.goal.from.as_str();
    planner
        .or_else(|| (agent(&author) && reachable(channel, author, now_ms)).then(|| author.to_owned()))
        .unwrap_or_else(|| {
            if reachable(channel, address::COORDINATOR, now_ms) {
                address::COORDINATOR.into()
            } else {
                "coordinator@agent-herder".into()
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::fold;
    use super::super::model::{Member, Refusal};

    #[test]
    fn missing_or_refused_lead_does_not_hide_the_reachable_author() {
        let mut c = fold(r#"{"type":"task","id":"a","from":"author","text":"do","lead":"lead"}"#);
        c.members.insert("author".into(), Member { from:"author".into(), session:Some("session:a".into()), ..Member::default() });
        let task = &c.tasks["a"];
        assert_eq!(recipient(&c, "topic", task, 0), "author");
        c.members.insert("lead".into(), Member { from:"lead".into(), session:Some("session:b".into()), ..Member::default() });
        assert_eq!(recipient(&c, "topic", &c.tasks["a"], 0), "lead");
        c.refused.insert("lead".into(), Refusal { why:"unavailable".into(), after:0 });
        assert_eq!(recipient(&c, "topic", &c.tasks["a"], 0), "author");
    }
}
