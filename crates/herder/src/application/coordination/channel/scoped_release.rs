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
    let latest = task
        .after
        .iter()
        .filter_map(|reference| {
            let remote = scope.remote_closed(reference)?;
            let at = parse_due(remote.last_close.as_ref()?.at.as_deref()?)?;
            let key = key_of(&remote.topic, &remote.id);
            let waiting_since = task.after_since.get(&key).copied().flatten()?;
            (at >= waiting_since && scope.was_blocker(task, remote)).then_some((at, remote))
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
                    .last_close
                    .as_ref()
                    .and_then(|close| close.at.as_deref())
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
            let close = before.last_close.as_ref()?;
            let nonce = format!(
                "after-{}",
                key_hash(&format!(
                    "{topic}/{}\n{key}\n{}\n{}",
                    task.id,
                    close.at.as_deref()?,
                    close.episode,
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
    fn editing_the_dependent_before_the_first_sweep_preserves_its_release() {
        let raw = r#"{"type":"task","id":"ship","from":"a","text":"ship","after":["other/API"],"assignee":"a","at":"2026-01-01"}
{"type":"task","id":"retro","from":"a","text":"retro","assignee":"a","at":"2026-01-01"}
{"type":"task","id":"ship","from":"a","note":"edited before scan","at":"2026-01-03"}
{"type":"task","id":"retro","from":"a","after":["other/api"],"at":"2026-01-03"}"#;
        let b = fold(
            r#"{"type":"task","id":"api","from":"b","text":"api","at":"2026-01-01"}
{"type":"task","id":"api","from":"b","state":"done","at":"2026-01-02","note":"ready"}"#,
        );
        let replay = |raw: &str| {
            let mut a = fold(raw);
            let plan = Arc::new(Plan::from_channels([("app", &a), ("other", &b)]));
            a.scope = Some(Scope::new("app", plan, &a));
            a
        };
        let clock = Clock {
            now_ms: parse_due("2026-01-03").unwrap(),
            at: "2026-01-03",
            new_id: "unused",
        };
        let posted = letters(&replay(raw), &clock);
        assert_eq!(posted.len(), 1);
        assert!(posted[0].contains("other/api closed. ready"));
        assert!(posted[0].contains("ship"));
        assert!(letters(&replay(&format!("{raw}\n{}", posted[0])), &clock).is_empty());
    }

    #[test]
    fn closure_releases_once_per_episode_even_after_a_result_edit() {
        let raw = r#"{"type":"task","id":"ship","from":"a","text":"ship","after":["other/api"],"assignee":"a","at":"2026-01-01"}"#;
        let closed = r#"{"type":"task","id":"api","from":"b","text":"api","state":"done","at":"2026-01-02","note":"ready"}"#;
        let mut a = fold(raw);
        let attach = |a: &mut Channel, b: &Channel| {
            let plan = Arc::new(Plan::from_channels([("app", &*a), ("other", b)]));
            a.scope = Some(Scope::new("app", plan, a));
        };
        let clock = |at: &'static str| Clock {
            now_ms: parse_due(at).unwrap(),
            at,
            new_id: "unused",
        };
        attach(&mut a, &fold(closed));
        let first = clock("2026-01-02");
        let posted = letters(&a, &first);
        assert_eq!(posted.len(), 1);
        assert!(posted[0].contains("other/api closed. ready"));
        let mut replayed = fold(&format!("{raw}\n{}", posted[0]));
        attach(&mut replayed, &fold(closed));
        assert!(letters(&replayed, &first).is_empty());

        let edit = r#"{"type":"task","id":"api","from":"b","note":"corrected result","at":"2026-01-03"}"#;
        let edited = fold(&format!("{closed}\n{edit}"));
        attach(&mut replayed, &edited);
        let later = clock("2026-01-03");
        assert!(letters(&replayed, &later).is_empty());
        assert_eq!(
            standing(&replayed, &replayed.tasks["ship"], later.now_ms),
            Standing::Free
        );

        let reopen = r#"{"type":"task","id":"api","from":"b","state":"open","at":"2026-01-04"}"#;
        let close_again = r#"{"type":"task","id":"api","from":"b","state":"done","note":"ready again","at":"2026-01-04"}"#;
        let reopened = fold(&format!("{closed}\n{edit}\n{reopen}"));
        let again = clock("2026-01-04");
        attach(&mut replayed, &reopened);
        assert_eq!(
            standing(&replayed, &replayed.tasks["ship"], again.now_ms),
            Standing::After
        );
        let reclosed = fold(&format!("{closed}\n{edit}\n{reopen}\n{close_again}"));
        attach(&mut replayed, &reclosed);
        let posted_again = letters(&replayed, &again);
        assert_eq!(posted_again.len(), 1);
        assert!(posted_again[0].contains("other/api closed. ready again"));
    }
}
