//! Restart-safe escalation of genuinely blocked work, to an agent, not the owner.

use super::deferred::{Standing, HERDER};
use super::task::start_of;
use super::{
    address, decide_post, standing, tree, Channel, Clock, GoalState, Kind, PostDecision, PostInput,
    Tag, Task,
};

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

pub(super) fn letter(
    channel: &Channel,
    topic: &str,
    task: &Task,
    clock: &Clock<'_>,
) -> Option<String> {
    if task.goal.state != GoalState::Blocked
        || task.needs_owner
        || matches!(
            standing(channel, task, clock.now_ms),
            Standing::Pull | Standing::Closed
        )
    {
        return None;
    }
    let to = recipient(channel, topic, task, clock.now_ms);
    let nonce = format!(
        "recover-{}",
        super::line_id(&format!("{}|{:?}", super::task_key(&task.id), task.goal.at))
    );
    let item = serde_json::json!({"topic": topic, "id": task.id});
    let text = format!(
        "Please decide the next step for blocked goal item {item}:\n{}\n\nLast result: {}\n\n        Continue the work or hand it to another agent; clear the blocked state when it can proceed.         Ask the owner only if their decision is needed, with a specific question in Russian on the item.",
        start_of(&task.goal.text), start_of(task.goal.note.as_deref().unwrap_or("no result"))
    );
    let input = PostInput {
        from: HERDER,
        text: &text,
        kind: Kind::Message,
        tag: Some(Tag::Important),
        to: vec![to],
        reply_to: None,
        paths: vec![],
        ttl_ms: None,
        nonce: Some(&nonce),
        via: Some("goal-recovery"),
        verified: false,
    };
    match decide_post(channel, input, clock.now_ms, clock.at, clock.new_id).ok()? {
        PostDecision::Append { line, .. } => Some(line),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::coordination::channel::{fold, pull_wait};

    #[test]
    fn only_a_genuine_block_gets_one_immediate_letter_to_the_planner() {
        let base = r#"{"type":"task","id":"p","text":"plan","from":"owner","lead":"planner"}
{"type":"task","id":"a","text":"a","from":"author","parent":"p","state":"blocked","note":"no result"}"#;
        let c = fold(base);
        let clock = Clock {
            now_ms: 10,
            at: "1970-01-01T00:00:00.010Z",
            new_id: "r1",
        };
        let t = &c.tasks["a"];
        let line = letter(&c, "topic", t, &clock).unwrap();
        let reread = fold(&format!("{base}\n{line}"));
        assert_eq!(reread.posts[0].to, ["planner"]);
        assert!(letter(&reread, "topic", &reread.tasks["a"], &clock).is_none());
        let waiting = Task {
            pull_wait: pull_wait::delivery("https://github.com/o/r/pull/42"),
            ..t.clone()
        };
        assert!(letter(&c, "topic", &waiting, &clock).is_none());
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
