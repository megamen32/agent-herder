//! A blocked item needs a decision, not a new attempt at the work. Route to
//! existing people and roles using mailbox evidence, without asking a model
//! to infer the cause or whether the owner needs to act.
use super::{
    address, gather::About, parse::line_id, task::start_of, tree, Channel, GoalState, Task,
};
use serde::Serialize;

pub const QUESTION_READER: &str = "claude-goal-tree";

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Handler<'a> {
    Follower { name: &'a str },
    Planner { name: &'a str },
    Author { name: &'a str },
    Coordinator { name: &'a str },
    Owner,
}

/// A bound member without a recorded delivery refusal. A gone session is
/// discovered by normal mailbox delivery; an unknown outcome is not a refusal.
pub(super) fn reachable(c: &Channel, name: &str) -> bool {
    !c.refused.contains_key(name)
        && c.members
            .get(name)
            .and_then(|m| m.session.as_deref())
            .is_some_and(|s| !s.is_empty())
}

fn planner<'a>(c: &'a Channel, topic: &str, task: &Task, now_ms: i64) -> Option<&'a str> {
    let direction = tree::path(c, task)
        .into_iter()
        .rev()
        .find(|t| t.level.as_deref() == Some("direction") && t.goal.state.open())?;
    let lead = direction.lead.as_deref()?;
    let local = address::local_to(c, topic, lead);
    let name = match address::role_of(c, &local) {
        Some(role) => {
            let role = c.addresses.get(role)?;
            if address::standing(role, now_ms) != address::Standing::Live {
                return None;
            }
            role.holder.as_deref()?
        }
        None if local == lead => c.members.get(lead)?.from.as_str(),
        None => return None,
    };
    reachable(c, name).then_some(name)
}

/// A bare owner mark is not a question. The handler still needs to decide
/// what can be done without the owner, or supply a question with options.
pub fn handler<'a>(
    c: &'a Channel,
    topic: &str,
    task: &'a Task,
    now_ms: i64,
) -> Option<Handler<'a>> {
    if task.goal.state != GoalState::Blocked || super::pull_wait::current(task, now_ms).is_some() {
        return None;
    }
    if task.needs_owner
        && task
            .question
            .as_ref()
            .is_some_and(|q| !q.options.is_empty())
    {
        return Some(Handler::Owner);
    }
    if let Some(name) = task.followers.iter().find(|f| reachable(c, f)) {
        return Some(Handler::Follower { name });
    }
    if let Some(name) = planner(c, topic, task, now_ms) {
        return Some(Handler::Planner { name });
    }
    let author = task.goal.from.as_str();
    if !matches!(author, "owner" | super::deferred::HERDER)
        && !super::super::hand_out::is_hands(author)
        && reachable(c, author)
    {
        return Some(Handler::Author { name: author });
    }
    let name = c
        .addresses
        .get(address::COORDINATOR)
        .filter(|role| address::standing(role, now_ms) == address::Standing::Live)
        .and_then(|role| role.holder.as_deref())
        .filter(|name| reachable(c, name))
        .unwrap_or(address::COORDINATOR);
    Some(Handler::Coordinator { name })
}

pub(super) fn letter(
    c: &Channel,
    topic: &str,
    task: &Task,
    now_ms: i64,
) -> Option<(Vec<String>, String, String, About)> {
    // Cancelled directions stay quiet even if old items under them remain blocked.
    if tree::cancelled(c, task) {
        return None;
    }
    let id = &task.id;
    let (to, text, step) = match handler(c, topic, task, now_ms)? {
        Handler::Owner => {
            let q = task.question.as_ref()?;
            (QUESTION_READER, format!(
                "Only the owner can decide the blocked item {topic}/{id}. The question is on the progress page; do not send the owner a notification.\n\n{}\nOptions: {}",
                q.text, q.options.join(" | ")
            ), "owner")
        }
        handler => {
            let name = match handler {
                Handler::Follower { name } | Handler::Planner { name } | Handler::Author { name } => name,
                _ => address::COORDINATOR,
            };
            let note = task.goal.note.as_deref().map(start_of).unwrap_or_default();
            (name, format!(
                "Please decide the next step for blocked item {topic}/{id}.\n{}\nLast note: {note}\n\nCheck for work already started before retrying. Reopen with state open and an explicit assignee (empty to hand it out), record what still has to happen, or close with proof. If only the owner can decide, set needsOwner and a short question with options in plain Russian on the item. Do not send the owner a notification.",
                start_of(&task.goal.text)
            ), "review")
        }
    };
    // Note edits and wake retries do not start a new blocked episode. A
    // confirmed refusal may change the recipient, but never repeats a letter.
    let nonce = format!(
        "blocked-{}",
        line_id(&format!("{id}|{:?}|{step}|{to}", task.blocked_since))
    );
    Some((vec![to.into()], text, nonce, About::of(id, false)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::coordination::channel::{due_lines, fold, Clock};

    const INPUT: &str = r#"
{"type":"join","from":"reader","session":"codex:one"}
{"type":"join","from":"planner","session":"codex:two"}
{"type":"address","kind":"role","from":"planner","name":"planning","holder":"planner","untilMs":100}
{"type":"task","from":"workflow","id":"plan","text":"Repair diagnostics","level":"direction","lead":"planning"}
{"type":"task","from":"workflow","id":"item","text":"Repair nightly","parent":"plan","state":"blocked","at":"2026-12-30T12:00:00Z"}
{"type":"task","from":"reader","id":"item","follow":true}
"#;

    #[test]
    fn a_bound_follower_wins_until_mailbox_records_a_refusal() {
        let c = fold(INPUT);
        assert!(reachable(&c, "reader"));
        assert!(!reachable(&c, "workflow"));
        assert_eq!(
            handler(&c, "t", &c.tasks["item"], 1),
            Some(Handler::Follower { name: "reader" })
        );
        let c = fold(&format!("{INPUT}{{\"type\":\"wake\",\"from\":\"reader\",\"upTo\":0,\"atMs\":2,\"failed\":\"session_not_found\"}}"));
        assert_eq!(planner(&c, "t", &c.tasks["item"], 2), Some("planner"));
        assert_eq!(planner(&c, "t", &c.tasks["item"], 100), None);
        assert_eq!(
            handler(&c, "t", &c.tasks["item"], 2),
            Some(Handler::Planner { name: "planner" })
        );
        assert_eq!(
            handler(&c, "t", &c.tasks["item"], 100),
            Some(Handler::Coordinator {
                name: "coordinator"
            })
        );
        assert_eq!(handler(&c, "t", &c.tasks["plan"], 1), None);
    }

    #[test]
    fn only_the_genuine_block_gets_one_letter_to_its_author() {
        let input = r#"{"type":"join","from":"writer","session":"codex:three"}
{"type":"task","from":"writer","id":"broken","text":"Investigate a failure","state":"blocked"}
{"type":"task","from":"writer","id":"waiting","text":"Await a dependency","state":"blocked","until":"https://github.com/o/r/pull/42 is merged"}"#;
        let c = fold(input);
        let clock = Clock {
            now_ms: 2,
            at: "1970-01-01T00:00:00.002Z",
            new_id: "mail",
        };
        assert_eq!(handler(&c, "t", &c.tasks["waiting"], 2), None);
        let lines = due_lines(&c, "t", &clock);
        assert_eq!(lines.len(), 1);
        let reread = fold(&format!("{input}\n{}", lines[0]));
        assert_eq!(reread.posts[0].to, ["writer"]);
        assert!(reread.posts[0].text.contains("t/broken"));
        assert!(due_lines(&reread, "t", &clock).is_empty());
    }

    #[test]
    fn only_a_question_with_options_is_escalated_via_herder_mail() {
        let bare = INPUT.to_owned()
            + r#"{"type":"task","from":"reader","id":"item","needsOwner":true}"#
            + "\n";
        let c = fold(&bare);
        assert_eq!(
            handler(&c, "t", &c.tasks["item"], 1),
            Some(Handler::Follower { name: "reader" })
        );
        let asked = bare
            + r#"{"type":"task","from":"reader","id":"item","question":{"text":"Перенести проверку?","options":["Да","Нет"]}}"#
            + "\n";
        let c = fold(&asked);
        let task = &c.tasks["item"];
        assert_eq!(handler(&c, "t", task, 1), Some(Handler::Owner));
        let (to, text, _, about) = letter(&c, "t", task, 1).unwrap();
        assert_eq!(to, ["claude-goal-tree"]);
        assert_eq!(about.item, "item");
        assert!(text.contains("Перенести проверку?") && text.contains("Да | Нет"));
        let clock = Clock {
            now_ms: 2,
            at: "2026-12-30T12:00:01Z",
            new_id: "mail",
        };
        let lines = due_lines(&c, "t", &clock);
        assert_eq!(lines.len(), 1);
        let sent = fold(&(asked + &lines.join("\n")));
        assert!(due_lines(&sent, "t", &clock).is_empty());
    }
}
