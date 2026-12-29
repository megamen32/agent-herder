//! The question at the end of a turn, for harnesses that run a program then: a
//! session that still has an item in work says whether it is finished or what
//! it waits for. A session that says so at once is not asked again: the item
//! is closed, stuck, or was just touched. Nothing here can keep a session from
//! ending its turn a second time.

use super::channel::{Channel, GoalState, quiet_for};
#[cfg(unix)]
use super::channel_store::ChannelStore;
use serde_json::{Value, json};

/// An item that moved a short while ago needs no question.
const FRESH_MS: i64 = 60 * 60 * 1000;
const NAMED: usize = 5;
const TEXT_CHARS: usize = 120;

/// Whether the address `known` (`harness:id`) names the session that its own
/// harness calls `native`. The hook does not know what herder calls its harness.
fn names(known: &str, native: &str) -> bool {
    known.split_once(':').is_some_and(|(_, id)| id == native)
}

/// What to ask the session its harness calls `session`; `None` when it has
/// nothing in work.
pub fn question(topics: &[(String, Channel)], session: &str, now_ms: i64) -> Option<String> {
    let mut lines = Vec::new();
    for (topic, channel) in topics {
        for task in channel.tasks.values() {
            let Some(me) = task.assignee.as_deref() else { continue };
            let known = channel.members.get(me).and_then(|member| member.session.as_deref());
            let mine = known.is_some_and(|known| names(known, session));
            let quiet = (FRESH_MS..super::channel::HOLD_MS).contains(&quiet_for(task, now_ms));
            if mine && quiet && task.goal.state == GoalState::Active && !task.needs_owner {
                let text: String = task.goal.text.lines().next().unwrap_or_default().chars().take(TEXT_CHARS).collect();
                lines.push(format!("- goal_set {{\"topic\":\"{topic}\",\"me\":\"{me}\",\"id\":\"{}\", …}}: {text}", task.id));
            }
        }
    }
    if lines.is_empty() {
        return None;
    }
    lines.truncate(NAMED);
    Some(format!(
        "Before you stop: you still have this in work.\n{}\nAre you finished, or do you wait, and for what exactly? Finished: \
state done with the proof in note; letters about it then no longer wake you. Waiting: state blocked, and in note what for. \
Neither: go on with it. This is asked once; write to nobody about it.",
        lines.join("\n"),
    ))
}

/// The answer of a Stop hook of Claude Code or Codex. `input` is what the
/// harness gives the hook; anything unclear lets the session stop.
pub fn hook(input: &Value, topics: impl FnOnce() -> Vec<(String, Channel)>, now_ms: i64) -> Value {
    let asked = input["stop_hook_active"] == true;
    let session = input["session_id"].as_str().filter(|session| !asked && !session.is_empty());
    let question = session.and_then(|session| question(&topics(), session, now_ms));
    question.map_or_else(|| json!({}), |question| json!({"decision": "block", "reason": question}))
}

/// Works on the files alone, so it needs no running herder and no key.
#[cfg(unix)]
pub fn run(input: &Value) -> Value {
    let topics = || {
        let Some(store) = ChannelStore::from_env() else { return Vec::new() };
        let names = store.topics().unwrap_or_default().into_iter();
        names.filter_map(|topic| Some((topic.clone(), store.read(&store.topic_path(&topic)?).ok()?))).collect()
    };
    hook(input, topics, super::now_ms())
}

/// Do not infer that there is no unfinished work from an unverified store.
/// The hook protocol permits ending a turn without a question; report why
/// no question was evaluated instead of supplying an invented channel view.
#[cfg(not(unix))]
pub fn run(input: &Value) -> Value {
    if input["stop_hook_active"] != true
        && input["session_id"].as_str().is_some_and(|id| !id.is_empty())
    {
        eprintln!("agent-herder: turn-end channel check unavailable on this platform");
    }
    json!({})
}

#[cfg(test)]
mod tests {
    use super::super::channel::fold;
    use super::*;

    #[test]
    fn no_session_or_reentrant_hook_never_reads_a_channel() {
        for input in [json!({}), json!({"session_id":"1","stop_hook_active":true})] {
            assert_eq!(hook(&input, || panic!("unexpected channel read"), 0), json!({}));
        }
    }

    const HOUR: i64 = 60 * 60 * 1000;
    const NOW: i64 = 100 * HOUR;

    fn topics(state: &str, hours_ago: i64) -> Vec<(String, Channel)> {
        let at = super::super::timestamp(NOW - hours_ago * HOUR);
        let lines = format!(
            r#"{{"type":"join","from":"b","session":"codex:1"}}
{{"type":"task","from":"b","id":"fix-1","text":"fix it\nall","state":"{state}","at":"{at}"}}"#
        );
        vec![("t".into(), fold(&lines))]
    }

    #[test]
    fn only_an_item_in_work_that_nobody_touched_lately_is_asked_about() {
        for (state, hours_ago, asked) in
            [("active", 2, true), ("active", 0, false), ("active", 30, false), ("blocked", 2, false), ("done", 2, false), ("open", 2, false)]
        {
            assert_eq!(question(&topics(state, hours_ago), "1", NOW).is_some(), asked, "{state} {hours_ago}");
        }
        assert_eq!(question(&topics("active", 2), "2", NOW), None, "somebody else's");
        let text = question(&topics("active", 2), "1", NOW).unwrap();
        assert!(text.contains(r#"goal_set {"topic":"t","me":"b","id":"fix-1", …}: fix it"#) && !text.contains("all\n"), "{text}");
    }

    #[test]
    fn a_session_is_known_by_the_id_its_harness_gives_it() {
        for (known, native, same) in
            [("codex:1", "1", true), ("claude:a:b", "a:b", true), ("codex:12", "1", false), ("1", "1", false), ("codex:1", "codex:1", false)]
        {
            assert_eq!(names(known, native), same, "{known} {native}");
        }
    }

    #[test]
    fn a_session_is_held_once_at_most() {
        let of = |input: Value| hook(&input, || topics("active", 2), NOW);
        assert_eq!(of(json!({"session_id":"1"}))["decision"], "block");
        for free in [json!({"session_id":"1","stop_hook_active":true}), json!({"session_id":"2"}), json!({}), Value::Null] {
            assert_eq!(of(free.clone()), json!({}), "{free}");
        }
    }
}
