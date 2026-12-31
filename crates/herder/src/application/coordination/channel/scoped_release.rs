//! Reconcile cross-topic releases in the existing mailbox sweep. The closing
//! event and the destination letter stay in their own topics. The nonce makes
//! retries after a crash or a concurrent scan harmless.
use super::{
    decide_post,
    gather::About,
    key_hash, parse_due,
    plan::starter,
    render_entry,
    scoped_plan::key_of,
    standing,
    task::{letter, start_of},
    Channel, Clock, Entry, GoalState, Kind, PostDecision, PostInput, Standing, Tag, Task,
};

fn release<'a>(
    channel: &'a Channel,
    task: &Task,
    now_ms: i64,
) -> Option<(&'a str, &'a super::scoped_plan::Item)> {
    let scope = channel.scope.as_ref()?;
    if task.goal.state != GoalState::Open
        || !matches!(
            standing(channel, task, now_ms),
            Standing::Free | Standing::Asked
        )
    {
        return None;
    }
    let changed = parse_due(task.goal.at.as_deref()?)?;
    let latest = task
        .after
        .iter()
        .filter_map(|reference| {
            let remote = scope.remote_closed(reference)?;
            let at = parse_due(remote.at.as_deref()?)?;
            (at >= changed && scope.was_blocker(task, remote)).then_some((at, remote))
        })
        .max_by(|(a, x), (b, y)| (a, &x.topic, &x.id).cmp(&(b, &y.topic, &y.id)))?;
    // A later (or tied) local closure already sends the ordinary release.
    let later_local = task
        .after
        .iter()
        .filter_map(|reference| scope.local_id(reference))
        .filter_map(|id| channel.tasks.get(&super::task_key(id)))
        .any(|prior| {
            !prior.goal.state.open()
                && prior
                    .goal
                    .at
                    .as_deref()
                    .and_then(parse_due)
                    .is_some_and(|at| at >= latest.0)
        });
    (!later_local).then_some((scope.topic.as_str(), latest.1))
}

pub fn letters(channel: &Channel, clock: &Clock) -> Vec<String> {
    channel
        .tasks
        .values()
        .filter_map(|task| {
            let (topic, before) = release(channel, task, clock.now_ms)?;
            let to = starter(channel, task)?;
            let key = key_of(&before.topic, &before.id);
            let nonce = format!(
                "after-{}",
                key_hash(&format!(
                    "{topic}/{}\n{key}\n{}",
                    task.id,
                    before.at.as_deref()?
                ))
            );
            let rest = before.note.as_deref().map(start_of).unwrap_or_default();
            let text = format!(
                "{}\n\nBefore it: {key} closed. {rest}",
                letter(topic, task, &to)
            );
            let input = PostInput {
                from: "herder",
                text: &text,
                kind: Kind::Message,
                tag: Some(Tag::Important),
                to: vec![to],
                reply_to: None,
                paths: vec![],
                ttl_ms: None,
                nonce: Some(&nonce),
                via: None,
                verified: false,
            };
            match decide_post(channel, input, clock.now_ms, clock.at, &nonce) {
                Ok(PostDecision::Append { mut post, .. }) => {
                    post.about = Some(About::of(&task.id, true));
                    Some(render_entry(&Entry::Post(post)))
                }
                _ => None,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::{
        fold,
        scoped_plan::{Plan, Scope},
    };
    use super::*;
    use std::sync::Arc;

    #[test]
    fn closure_releases_and_writes_one_letter_even_after_replay() {
        let raw = r#"{"type":"task","id":"ship","from":"a","text":"ship","after":["other/api"],"assignee":"a","at":"2026-01-01"}"#;
        let mut a = fold(raw);
        let b = fold(
            r#"{"type":"task","id":"api","from":"b","text":"api","state":"done","at":"2026-01-02","note":"ready"}"#,
        );
        let attach = |a: &mut Channel| {
            let plan = Arc::new(Plan::from_channels([("app", &*a), ("other", &b)]));
            a.scope = Some(Scope::new("app", plan, a));
        };
        attach(&mut a);
        let clock = Clock {
            now_ms: parse_due("2026-01-02").unwrap(),
            at: "2026-01-02",
            new_id: "unused",
        };
        let posted = letters(&a, &clock);
        assert_eq!(posted.len(), 1);
        assert!(posted[0].contains("other/api closed. ready"));
        let mut replayed = fold(&format!("{raw}\n{}", posted[0]));
        attach(&mut replayed);
        assert!(letters(&replayed, &clock).is_empty());
    }
}
