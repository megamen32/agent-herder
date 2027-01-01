//! The file edge of waking: finds due wakes over all topics and records the
//! delivered ones as lines in the topic, so a restart never wakes twice.
//! Letters written by hand into the file wake their addressee as well.

use super::{
    channel::{Channel, Clock, Entry, OUTCOME_UNKNOWN, Outcome, Wake, Work, due_lines, failure_lines, key_hash, render_entry, session::canonical, taught, wakes_for, way},
    channel_store::ChannelStore,
    mailbox::{Context, topic_key, topic_link},
    mailbox_notice::{Notice, Reader, notice},
    plan_read,
};
use serde_json::{Value, json};
use std::{collections::{BTreeSet, HashMap, HashSet}, io, time::SystemTime};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopicWake {
    pub topic: String,
    pub wake: Wake,
    pub reader: Reader,
}

/// Remembers which files changed, so an idle mailbox costs one `stat` per topic.
#[derive(Default)]
pub struct Scan {
    seen: HashMap<String, (u64, Option<SystemTime>)>,
    /// Only these topics can become due on a change outside their own file.
    scoped: BTreeSet<String>,
    /// The same for the forward pass, which runs first so its copies wake in this round.
    forwarded: super::mailbox_address::Stamps,
    /// Who works, by topic: an item in one topic counts for letters in all.
    work: HashMap<String, Work>,
    /// Sessions that have had the how-to, by topic: once is enough for all.
    taught: HashMap<String, BTreeSet<String>>,
}

impl Scan {
    /// `full` reads every topic again (retries and hourly re-wakes need it).
    pub fn due(
        &mut self,
        store: &ChannelStore,
        now_ms: i64,
        full: bool,
    ) -> io::Result<Vec<TopicWake>> {
        // A letter that cannot be copied now must not hold back the others.
        if let Err(error) = super::mailbox_address::forward_letters(store, &mut self.forwarded, full, now_ms) {
            crate::application::log_queue::line(format!("mailbox forward failed: {error}"));
        }
        let topics = store.topics()?;
        let known = self.seen.len();
        self.seen.retain(|topic, _| topics.binary_search(topic).is_ok());
        self.scoped.retain(|topic| topics.binary_search(topic).is_ok());
        let mut changed = Vec::new();
        let mut stamps = HashMap::new();
        for topic in topics {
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
            let channel = store.read(&path)?;
            if plan_read::uses_qualified_after(&channel) {
                self.scoped.insert(topic.clone());
            } else {
                self.scoped.remove(&topic);
            }
            stamps.insert(topic.clone(), stamp);
            changed.push((topic, channel));
        }
        if changed.is_empty() && self.seen.len() == known {
            return Ok(Vec::new());
        }

        let plan = full.then(|| plan_read::snapshot(&changed));
        if !full {
            // An unchanged topic can be released by a changed prerequisite.
            // Revisit only topics with qualified references, not every mailbox.
            for topic in self.scoped.iter().filter(|topic| !stamps.contains_key(*topic)) {
                if let Some(path) = store.topic_path(topic) {
                    changed.push((topic.clone(), store.read(&path)?));
                }
            }
        }
        let mut ready = Vec::new();
        for (topic, mut channel) in changed {
            if let Some(plan) = &plan {
                plan_read::scope(&topic, &mut channel, plan);
            } else if self.scoped.contains(&topic) {
                let plan = plan_read::reachable(store, &topic, &channel, &[]);
                plan_read::scope(&topic, &mut channel, &plan);
            }
            let wrote = if (full || channel.scope.is_some())
                && let Some(path) = store.topic_path(&topic)
                && remind_due(store, &path, &topic, &channel, now_ms, full)?
            {
                channel = store.read(&path)?;
                true
            } else {
                false
            };
            if wrote || stamps.contains_key(&topic) {
                self.work.insert(topic.clone(), Work::of(&topic, &channel));
                self.taught.insert(topic.clone(), taught(&channel));
                ready.push((topic, channel));
            }
        }
        // A failed reminder can be retried on the next incremental scan.
        self.seen.extend(stamps);
        let work = self.work.values().fold(Work::default(), Work::join);
        let wakes = |(topic, channel): &(String, Channel)| {
            let topic = topic.clone();
            let wakes = wakes_for(channel, &work, now_ms).into_iter();
            wakes
                .map(|wake| {
                    let session = canonical(&wake.session);
                    let taught = self.taught.values().any(|known| known.contains(&session));
                    let reader = Reader { taught, way: way(channel, &wake.member) };
                    TopicWake { topic: topic.clone(), wake, reader }
                })
                .collect::<Vec<_>>()
        };
        Ok(ready.iter().flat_map(wakes).collect())
    }
}

/// The wakes that may start now, the longest waiting letter first, so that a
/// busy topic does not keep another one out of a session they share. `busy`
/// are the sessions that still take an earlier delivery.
pub fn startable(
    mut due: Vec<TopicWake>,
    busy: &HashSet<String>,
    may_try: impl Fn(&TopicWake) -> bool,
) -> Vec<TopicWake> {
    due.retain(|due| may_try(due) && !busy.contains(&due.wake.session));
    due.sort_by(|a, b| waits_since(a).cmp(&waits_since(b)));
    due
}

fn waits_since(due: &TopicWake) -> Option<&str> {
    due.wake.letters.first()?.at.as_deref()
}

/// Writes the letters about items that became due; `true` when it wrote any.
/// The decision is taken again under the lock, so nothing is written twice.
fn remind_due(
    store: &ChannelStore,
    path: &std::path::Path,
    topic: &str,
    channel: &Channel,
    now_ms: i64,
    full: bool,
) -> io::Result<bool> {
    let at = super::timestamp(now_ms);
    let new_id = format!("due-{now_ms}");
    let clock = Clock { now_ms, at: &at, new_id: &new_id };
    let lines = |channel: &Channel| {
        let mut due = if full { due_lines(channel, topic, &clock) } else { Vec::new() };
        due.extend(super::channel::scoped_release::letters(channel, &clock));
        due
    };
    if lines(channel).is_empty() {
        return Ok(false);
    }
    let reader = super::channel::blocked::QUESTION_READER;
    if full && !channel.members.contains_key(reader) && channel.tasks.values().any(|task|
        matches!(super::channel::blocked::handler(channel, topic, task, now_ms), Some(super::channel::blocked::Handler::Owner))
    ) {
        let _ = super::newcomers::introduce(store, path, &[reader.into()], &at);
    }
    store.transact(path, |replay| {
        let mut fresh = replay.clone();
        if let Some(scope) = &channel.scope {
            super::plan_read::scope(topic, &mut fresh, &scope.plan);
        }
        let lines = lines(&fresh);
        Outcome {
            result: !lines.is_empty(),
            line: (!lines.is_empty()).then(|| lines.join("\n")),
        }
    })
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

/// The arguments of `deliver_message` and the letters they carry in full. The
/// letter goes into the running turn, or through the queue when there is none.
pub fn delivery(
    store: &ChannelStore,
    due: &TopicWake,
    refusals: usize,
    ctx: &Context,
) -> Option<(Value, Vec<u64>)> {
    let key = topic_key(store, &due.topic, ctx).ok()?;
    let link = topic_link(&ctx.public_base, &due.topic, &key);
    let code = super::mailbox_marks::code(&store.link_secret(&ctx.new_key).ok()?, &due.wake.session);
    let Notice { text, given } = notice(&due.topic, &due.wake, due.reader, &link, &code);
    let args = json!({
        "session_ref": super::mailbox_session::canonical(&due.wake.session),
        "message": text,
        "mode": "current",
        "request_key": request_key(due, refusals),
    });
    Some((args, given))
}

/// What an address is needed for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Use {
    /// `deliver_message` takes the address of a claude.ai session as it is.
    Deliver,
    /// Reading tools know every session by herder's reference alone.
    Read,
}

/// A session named by its own harness or by the instance that serves it, as
/// `name:native id`; `None` when the address serves its use as it is.
/// `names` are the harnesses and instances served here.
pub fn native_address<'a>(
    session: &'a str,
    needed: Use,
    mut names: impl Iterator<Item = &'a str>,
) -> Option<(&'a str, &'a str)> {
    let (name, native) = session.split_once(':')?;
    let cloud = crate::application::claude_web_parent::cloud_wait_session(session).is_some();
    let ready = cloud && needed == Use::Deliver;
    (!ready && !native.is_empty() && names.any(|known| known == name))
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
    given: &[u64],
    failed: Option<&str>,
    now_ms: i64,
) -> io::Result<()> {
    let path = store
        .topic_path(&due.topic)
        .ok_or_else(|| io::Error::other("invalid topic"))?;
    let refused = failed.is_some_and(|why| why != OUTCOME_UNKNOWN);
    store.transact(&path, |channel| {
        let mut lines = failure_lines(channel, &due.wake, failed, now_ms);
        // Write the wake last: a partial append can replay a notice by nonce.
        lines.push(render_entry(&Entry::Wake {
            from: due.wake.member.clone(),
            up_to: due.wake.up_to,
            at_ms: now_ms,
            failed: failed.filter(|why| *why != OUTCOME_UNKNOWN).map(Into::into),
            unconfirmed: failed == Some(OUTCOME_UNKNOWN),
            given: if refused { Vec::new() } else { given.to_vec() },
        }));
        Outcome { line: Some(lines.join("\n")), result: () }
    })
}

#[cfg(test)]
mod tests {
    use super::super::channel::Post;
    use super::*;

    #[test]
    fn the_longest_waiting_letter_goes_first_and_busy_sessions_wait() {
        let due = |topic: &str, session: &str, at: &str| {
            let letter = Post { at: Some(at.into()), ..Post::default() };
            let wake = Wake { member: "m".into(), session: session.into(), up_to: 1, letters: vec![letter], lapsed: vec![], roles: vec![], waits: None, asks: vec![], finished: None };
            TopicWake { topic: topic.into(), wake, reader: Reader::default() }
        };
        let all = vec![due("a", "1", "T3"), due("b", "1", "T1"), due("c", "2", "T0"), due("later", "3", "T0")];
        let busy = HashSet::from(["2".to_owned()]);
        let started = startable(all, &busy, |due| due.topic != "later");
        assert_eq!(started, [due("b", "1", "T1"), due("a", "1", "T3")]);
    }

    #[test]
    fn an_incremental_scan_wakes_the_unchanged_topic_when_other_closes() {
        let dir = tempfile::tempdir().unwrap();
        let store = ChannelStore::new(dir.path());
        let ctx = Context::now("mcp:test".into()).unwrap();
        super::super::mailbox::call(
            &store,
            "mailbox_join",
            json!({"topic":"app","me":"a","session":"session:a"}),
            &ctx,
        ).unwrap();

        let app = store.topic_path("app").unwrap();
        let other = store.topic_path("other").unwrap();
        let append = |path: &std::path::Path, line: &str| {
            store.transact(path, |_| Outcome { line: Some(line.into()), result: () }).unwrap();
        };
        append(&app, r#"{"type":"task","id":"ship","from":"a","text":"ship","assignee":"a","after":["other/api"],"at":"2026-01-01"}"#);
        append(&other, r#"{"type":"task","id":"api","from":"b","text":"api","at":"2026-01-01"}"#);

        let now = super::super::channel::parse_due("2026-01-02").unwrap();
        let mut scan = Scan::default();
        let release = |post: &Post| post.text.contains("other/api closed. ready");
        let before = scan.due(&store, now - 1, true).unwrap();
        assert!(!before.iter().any(|due| due.wake.letters.iter().any(release)));

        // No write to app triggers this scan: the closed prerequisite is in other.
        append(&other, r#"{"type":"task","id":"api","from":"b","state":"done","note":"ready","at":"2026-01-02"}"#);
        let due = scan.due(&store, now, false).unwrap();
        let due = due.iter().find(|due| {
            due.topic == "app" && due.wake.member == "a" && due.wake.letters.iter().any(release)
        }).expect("the next incremental scan wakes the dependent's assignee");
        let given: Vec<_> = due.wake.letters.iter().map(|post| post.seq).collect();
        record(&store, due, &given, None, now + 1).unwrap();

        assert!(scan.due(&store, now + 2, false).unwrap().iter()
            .all(|due| !due.wake.letters.iter().any(release)));
        assert_eq!(store.read(&app).unwrap().posts.iter().filter(|post| release(post)).count(), 1);
    }

    /// The owner, 30.12: the how-to came with every letter, 4,955 times a week.
    #[test]
    fn a_chat_gets_the_how_to_once_whatever_the_topic() {
        let dir = tempfile::tempdir().unwrap();
        let store = ChannelStore::new(dir.path().join("mail"));
        let ctx = Context::now("mcp:test".into()).unwrap();
        let mut scan = Scan::default();
        let mut texts = Vec::new();
        for topic in ["one", "two"] {
            for (tool, args) in [
                ("mailbox_join", json!({"topic":topic,"me":"b","session":"session:b"})),
                ("mailbox_post", json!({"topic":topic,"me":"b","text":"I use the tools","nonce":"n"})),
                ("mailbox_post", json!({"topic":topic,"me":"a","to":["b"],"tag":"question","text":"Up?","nonce":"q"})),
            ] {
                super::super::mailbox::call(&store, tool, args, &Context::now("mcp:test".into()).unwrap()).unwrap();
            }
            let due = scan.due(&store, ctx.now_ms, true).unwrap().pop().unwrap();
            let (args, given) = delivery(&store, &due, 0, &ctx).unwrap();
            texts.push(args["message"].as_str().unwrap().to_owned());
            record(&store, &due, &given, None, Context::now("wake".into()).unwrap().now_ms).unwrap();
        }
        println!("{}\n=====\n{}", texts[0], texts[1]);
        assert_eq!(texts.iter().map(|text| text.contains("This how-to comes once")).collect::<Vec<_>>(), [true, false]);
        assert!(texts[1].contains("> Up?") && !texts[1].contains("https://"), "{}", texts[1]);
    }

    #[test]
    fn only_a_served_name_makes_a_native_address() {
        let native = |session| native_address(session, Use::Deliver, ["codex", "claude-web"].into_iter());
        assert_eq!(native("codex:01a2"), Some(("codex", "01a2")));
        assert_eq!(native("claude-web:chan_1"), Some(("claude-web", "chan_1")));
        for other in ["session:abc", "opencode:ses_1", "claude-web:session_1", "codex:", "plain"] {
            assert_eq!(native(other), None, "{other}");
        }
        let read = |session| native_address(session, Use::Read, ["claude-web"].into_iter());
        assert_eq!(read("claude-web:session_1"), Some(("claude-web", "session_1")));
        assert_eq!(read("session:abc"), None);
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
    fn the_key_depends_only_on_the_letters() {
        let due = TopicWake {
            topic: "k3s".into(),
            wake: Wake { member: "b".into(), session: "s".into(), up_to: 4, letters: vec![], lapsed: vec![], roles: vec![], waits: None, asks: vec![], finished: None },
            reader: Reader::default(),
        };
        let mut other = due.clone();
        assert_eq!(request_key(&due, 0), request_key(&other, 0));
        assert_eq!(request_key(&due, 2), request_key(&other, 2));
        assert_ne!(request_key(&due, 0), request_key(&due, 1), "a refused key is spent");
        other.wake.up_to = 5;
        assert_ne!(request_key(&due, 0), request_key(&other, 0));
    }
}
