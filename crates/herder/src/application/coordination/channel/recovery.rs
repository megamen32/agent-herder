//! The planner or author to assign when a PR needs attention.

use super::{Channel, Task, address, deferred::HERDER, tree};

pub(crate) fn recipient(channel: &Channel, topic: &str, task: &Task, now_ms: i64) -> String {
    let available = |name: &str| {
        let local = address::local_to(channel, topic, name);
        let holder = if let Some(role) = address::role_of(channel, &local) {
            channel
                .addresses
                .get(role)
                .filter(|entry| address::standing(entry, now_ms) == address::Standing::Live)
                .and_then(|entry| entry.holder.clone())?
        } else {
            address::holder_of(channel, &local).unwrap_or_else(|| local.clone())
        };
        (!matches!(holder.as_str(), "owner" | HERDER)
            && !super::super::hand_out::is_hands(&holder)
            && super::blocked::reachable(channel, &holder))
        .then_some(local)
    };
    let path = tree::path(channel, task);
    std::iter::once(task)
        .chain(path.into_iter().rev())
        .find_map(|branch| branch.lead.as_deref().and_then(&available))
        .or_else(|| available(&task.goal.from))
        .or_else(|| available(address::COORDINATOR))
        .unwrap_or_else(|| {
            // The project coordinator can keep the letter for its next holder.
            "coordinator@agent-herder".into()
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::coordination::channel::fold;

    #[test]
    fn pull_repair_routes_to_the_planner_then_author_then_coordinator() {
        let input = r#"{"type":"join","from":"planner","session":"codex:planner"}
{"type":"join","from":"author","session":"codex:author"}
{"type":"join","from":"coord","session":"codex:coord"}
{"type":"address","kind":"role","from":"planner","name":"planning","holder":"planner","untilMs":10}
{"type":"address","kind":"role","from":"coord","name":"coordinator","holder":"coord","untilMs":20}
{"type":"task","id":"p","text":"plan","from":"owner","lead":"planning"}
{"type":"task","id":"a","text":"a","from":"author","parent":"p"}"#;
        let c = fold(input);
        assert_eq!(recipient(&c, "topic", &c.tasks["a"], 0), "planning");
        assert_eq!(recipient(&c, "topic", &c.tasks["a"], 10), "author");

        let c = fold(&input.replace(r#""session":"codex:planner""#, r#""session":null"#));
        assert_eq!(recipient(&c, "topic", &c.tasks["a"], 0), "author");
        let c = fold(&format!(
            "{input}\n{}",
            r#"{"type":"wake","from":"author","upTo":0,"atMs":11,"failed":"session_not_found"}"#
        ));
        assert_eq!(recipient(&c, "topic", &c.tasks["a"], 11), "coordinator");
        assert_eq!(
            recipient(&c, "topic", &c.tasks["a"], 20),
            "coordinator@agent-herder"
        );
    }
}
