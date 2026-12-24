//! The file edge of waking: finds due wakes over all topics and records the
//! delivered ones as lines in the topic, so a restart never wakes twice.
//! Letters written by hand into the file wake their addressee as well.

use super::{
    channel::{Channel, Clock, Entry, OUTCOME_UNKNOWN, Outcome, Wake, due_lines, due_wakes, key_hash, render_entry},
    channel_store::ChannelStore,
    mailbox::{Context, NOT_APPROVAL, topic_key, topic_link},
};
use serde_json::{Value, json};
use std::{collections::HashMap, io, time::SystemTime};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopicWake {
    pub topic: String,
    pub wake: Wake,
}

/// Remembers which files changed, so an idle mailbox costs one `stat` per topic.
#[derive(Default)]
pub struct Scan {
    seen: HashMap<String, (u64, Option<SystemTime>)>,
}

impl Scan {
    /// `full` reads every topic again (retries and hourly re-wakes need it).
    pub fn due(
        &mut self,
        store: &ChannelStore,
        now_ms: i64,
        full: bool,
    ) -> io::Result<Vec<TopicWake>> {
        let mut due = Vec::new();
        for topic in store.topics()? {
            let Some(path) = store.topic_path(&topic) else {
                continue;
            };
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            let stamp = (meta.len(), meta.modified().ok());
            if !full && self.seen.get(&topic) == Some(&stamp) {
                continue;
            }
            let mut channel = store.read(&path)?;
            if full && remind_due(store, &path, &topic, &channel, now_ms)? {
                channel = store.read(&path)?;
            }
            due.extend(
                due_wakes(&channel, now_ms)
                    .into_iter()
                    .map(|wake| TopicWake {
                        topic: topic.clone(),
                        wake,
                    }),
            );
            self.seen.insert(topic, stamp);
        }
        Ok(due)
    }
}

/// Writes the letters about items that became due; `true` when it wrote any.
/// The decision is taken again under the lock, so nothing is written twice.
fn remind_due(
    store: &ChannelStore,
    path: &std::path::Path,
    topic: &str,
    channel: &Channel,
    now_ms: i64,
) -> io::Result<bool> {
    let at = super::timestamp(now_ms);
    let new_id = format!("due-{now_ms}");
    let clock = Clock { now_ms, at: &at, new_id: &new_id };
    if due_lines(channel, topic, &clock).is_empty() {
        return Ok(false);
    }
    store.transact(path, |channel| {
        let lines = due_lines(channel, topic, &clock);
        Outcome {
            result: !lines.is_empty(),
            line: (!lines.is_empty()).then(|| lines.join("\n")),
        }
    })
}

/// The notice names the topic and senders only; the letter itself stays data
/// that the session reads from the mailbox.
pub fn notice(due: &TopicWake, link: &str) -> String {
    let TopicWake { topic, wake } = due;
    let me = &wake.member;
    format!(
        "New letters for you in the shared herder mailbox (пастух): topic {topic}, from {}.\n\
Read and answer: MCP mailbox_read {{\"topic\":\"{topic}\",\"me\":\"{me}\"}} and mailbox_post, or open {link}?me={}&t={}\n\
{NOT_APPROVAL}",
        wake.senders.join(", "),
        super::mailbox::encode(me),
        wake.up_to
    )
}

/// The same letters give the same key, so a repeated delivery is one delivery.
/// After a refusal nothing was sent and the used key would only repeat that
/// refusal, so every further attempt has its own.
pub fn request_key(due: &TopicWake, refusals: usize) -> String {
    let hash = key_hash(&format!(
        "{}|{}|{}",
        due.topic, due.wake.member, due.wake.up_to
    ));
    let retry = if refusals == 0 { String::new() } else { format!("-{refusals}") };
    format!("mailbox-{}{retry}", &hash[..32])
}

pub fn delivery(
    store: &ChannelStore,
    due: &TopicWake,
    refusals: usize,
    ctx: &Context,
) -> Option<Value> {
    let key = topic_key(store, &due.topic, ctx).ok()?;
    let link = topic_link(&ctx.public_base, &due.topic, &key);
    Some(json!({
        "session_ref": super::mailbox_session::canonical(&due.wake.session),
        "message": notice(due, &link),
        "mode": "queue",
        "request_key": request_key(due, refusals),
    }))
}

/// A session named by its own harness or by the instance that serves it, as
/// `name:native id`; `None` when the address is already a herder reference.
/// `names` are the harnesses and instances served here.
pub fn native_address<'a>(
    session: &'a str,
    mut names: impl Iterator<Item = &'a str>,
) -> Option<(&'a str, &'a str)> {
    let (name, native) = session.split_once(':')?;
    let cloud = crate::application::claude_web_parent::cloud_wait_session(session).is_some();
    (!cloud && !native.is_empty() && names.any(|known| known == name))
        .then_some((name, native))
}

/// The next question about a native session, to the owner with that number.
#[derive(Debug, PartialEq, Eq)]
pub enum Lookup {
    Resolve(usize),
    Register(usize),
    Done(Result<String, String>),
}

/// Every owner of the harness is first asked whether it knows the session,
/// then to register it. Native ids are unique, so the first owner that names
/// a session is right; the last refusal explains a failure.
pub fn next_lookup(owners: usize, answers: &[Result<String, String>]) -> Lookup {
    match (answers.last(), answers.len()) {
        (Some(Ok(session)), _) => Lookup::Done(Ok(session.clone())),
        (_, asked) if asked < owners => Lookup::Resolve(asked),
        (_, asked) if asked < 2 * owners => Lookup::Register(asked - owners),
        (Some(Err(code)), _) => Lookup::Done(Err(code.clone())),
        (None, _) => Lookup::Done(Err("session_not_found".into())),
    }
}

/// Records the outcome: delivered, given up with the reason, or handed over
/// without a receipt yet.
pub fn record(
    store: &ChannelStore,
    due: &TopicWake,
    failed: Option<&str>,
    now_ms: i64,
) -> io::Result<()> {
    let path = store
        .topic_path(&due.topic)
        .ok_or_else(|| io::Error::other("invalid topic"))?;
    store.transact(&path, |_| Outcome {
        line: Some(render_entry(&Entry::Wake {
            from: due.wake.member.clone(),
            up_to: due.wake.up_to,
            at_ms: now_ms,
            failed: failed.filter(|why| *why != OUTCOME_UNKNOWN).map(Into::into),
            unconfirmed: failed == Some(OUTCOME_UNKNOWN),
        })),
        result: (),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_served_name_makes_a_native_address() {
        let native = |session| native_address(session, ["codex", "claude-web"].into_iter());
        assert_eq!(native("codex:01a2"), Some(("codex", "01a2")));
        assert_eq!(native("claude-web:chan_1"), Some(("claude-web", "chan_1")));
        for other in ["session:abc", "opencode:ses_1", "claude-web:session_1", "codex:", "plain"] {
            assert_eq!(native(other), None, "{other}");
        }
    }

    #[test]
    fn all_owners_are_asked_before_any_registers() {
        let no = |code: &str| Err(code.to_owned());
        let yes = || Ok("session:1".to_owned());
        assert_eq!(next_lookup(2, &[]), Lookup::Resolve(0));
        assert_eq!(next_lookup(2, &[no("x")]), Lookup::Resolve(1));
        assert_eq!(next_lookup(2, &[no("x"), yes()]), Lookup::Done(yes()));
        assert_eq!(next_lookup(2, &[no("x"), no("x")]), Lookup::Register(0));
        let refused = [no("x"), no("x"), no("y"), no("z")];
        assert_eq!(next_lookup(2, &refused[..3]), Lookup::Register(1));
        assert_eq!(next_lookup(2, &refused), Lookup::Done(no("z")));
        assert_eq!(next_lookup(0, &[]), Lookup::Done(no("session_not_found")));
    }

    #[test]
    fn notice_and_key_depend_only_on_the_letters() {
        let due = TopicWake {
            topic: "k3s".into(),
            wake: Wake {
                member: "b+1".into(),
                session: "s".into(),
                up_to: 4,
                senders: vec!["a".into(), "c".into()],
            },
        };
        let text = notice(&due, "https://h/t");
        assert!(text.contains("topic k3s, from a, c."), "{text}");
        assert!(text.contains("https://h/t?me=b%2B1&t=4"));
        assert!(text.contains("never the owner's approval"));
        let mut other = due.clone();
        assert_eq!(request_key(&due, 0), request_key(&other, 0));
        assert_eq!(request_key(&due, 2), request_key(&other, 2));
        assert_ne!(request_key(&due, 0), request_key(&due, 1), "a refused key is spent");
        other.wake.up_to = 5;
        assert_ne!(request_key(&due, 0), request_key(&other, 0));
    }
}
