//! Answers taken from what a woken agent simply writes. The notice asks it to
//! begin a line with `Answer <topic>#<number>:`; the text after it becomes the
//! letter, so nobody spends a tool call, and another reading of the whole
//! context, on an answer. Without that line nothing is sent, so an agent that
//! has nothing to say says nothing.
//!
//! Only a letter that a notice gave to this very session can be answered this
//! way, once, and an answer sent by a tool counts as well.

#[cfg(unix)]
use super::channel_store::ChannelStore;
use super::{
    channel::{Channel, Code, Kind, MAX_TEXT_BYTES, Outcome, PostDecision, PostInput, Tag, decide_post},
    mailbox::Context,
};
use regex::Regex;
use serde_json::Value;
use std::{collections::BTreeSet, sync::LazyLock};
#[cfg(unix)]
use std::io;

const MINUTE_MS: i64 = 60_000;
/// An agent at work may answer late, but not a day later.
const LISTEN_MS: i64 = 6 * 60 * MINUTE_MS;
/// Pauses before each reading of a session; the last one repeats.
const PAUSES_MS: [i64; 6] = [30_000, MINUTE_MS, 2 * MINUTE_MS, 4 * MINUTE_MS, 8 * MINUTE_MS, 15 * MINUTE_MS];
/// A claude.ai session at work may finish a message without a new activity time,
/// so its words are read again after this time in any case.
const READ_AGAIN_MS: i64 = 60 * MINUTE_MS;

/// A woken session whose words may hold answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listen {
    pub topic: String,
    pub member: String,
    pub session: String,
    pub woken_at_ms: i64,
    /// Letters the notice carried in full and that have no answer yet.
    pub open: BTreeSet<u64>,
}

impl Listen {
    pub fn is_open(&self, now_ms: i64) -> bool {
        now_ms.saturating_sub(self.woken_at_ms) < LISTEN_MS && !self.open.is_empty()
    }
}

/// What the notice tells its reader to begin the answer with.
pub fn opening(topic: &str, seq: u64) -> String {
    format!("Answer {topic}#{seq}:")
}

/// Whom of a topic to listen to now.
pub fn listens(channel: &Channel, topic: &str, now_ms: i64) -> Vec<Listen> {
    channel
        .members
        .values()
        .filter_map(|member| {
            let session = member.session.as_deref().filter(|session| !session.is_empty())?;
            let (_, woken_at_ms) = *channel.woken.get(&member.from)?;
            let given = channel.given.get(&member.from)?;
            let known = |seq: &u64| channel.posts.iter().any(|post| post.seq == *seq);
            let open: BTreeSet<u64> =
                given.keys().filter(|seq| known(seq) && !is_answered(channel, &member.from, **seq)).copied().collect();
            let listen = Listen {
                topic: topic.into(),
                member: member.from.clone(),
                session: session.into(),
                woken_at_ms,
                open,
            };
            Some(listen).filter(|listen| listen.is_open(now_ms))
        })
        .collect()
}

/// When to read the session for the `tries`-th time after the first.
fn next_try(tries: usize, now_ms: i64) -> i64 {
    now_ms.saturating_add(PAUSES_MS[tries.min(PAUSES_MS.len() - 1)])
}

/// The answers in the words of an agent: letter number and text, in order.
/// A line with the placeholder of the notice is a quotation, not an answer.
pub fn answers(text: &str, topic: &str) -> Vec<(u64, String)> {
    static OPENING: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?im)^[ \t*_`]*(?:answer|ответ)[ \t]+([a-z0-9._-]+)#(\d+)[*_`]*:[*_`]*").unwrap());
    let marks: Vec<_> = OPENING.captures_iter(text).collect();
    let ends = marks.iter().skip(1).map(|next| next.get(0).unwrap().start()).chain([text.len()]);
    marks
        .iter()
        .zip(ends)
        .filter(|(mark, _)| &mark[1] == topic)
        .filter_map(|(mark, end)| {
            let said = text[mark.get(0).unwrap().end()..end].trim();
            (!matches!(said, "" | "…" | "...")).then(|| Some((mark[2].parse().ok()?, bounded(said))))?
        })
        .collect()
}

fn bounded(text: &str) -> String {
    let end = (0..=text.len().min(MAX_TEXT_BYTES)).rev().find(|end| text.is_char_boundary(*end));
    text[..end.unwrap_or(0)].to_owned()
}

/// Whether the session has ended a turn after it was woken, by its
/// `session_status`: then all it had to say is said.
pub fn is_over(status: &Value, woken_at_ms: i64) -> bool {
    super::mailbox_cold::is_quiet(status) && activity_ms(status).is_some_and(|at| at > woken_at_ms)
}

fn activity_ms(status: &Value) -> Option<i64> {
    crate::application::session_children::activity_ms(&status["lastActivityAt"]).and_then(|at| i64::try_from(at).ok())
}

/// The finished words of the agent on a `session_messages` page. While it still
/// works, its last message may be half written.
pub fn finished_words(page: &Value, over: bool) -> Vec<&str> {
    let rows = page["messages"].as_array().map_or(&[][..], Vec::as_slice);
    let finished = if over { rows.len() } else { rows.len().saturating_sub(1) };
    let own = rows[..finished].iter().filter(|row| row["role"] == "assistant");
    own.filter_map(|row| row["text"].as_str()).collect()
}

/// Sends the answers found in `words`; gives the numbers of the letters they
/// answer. The topic is asked again under its lock, since the agent may have
/// answered by a tool in the meantime.
#[cfg(unix)]
pub fn send(store: &ChannelStore, listen: &Listen, words: &[&str]) -> io::Result<Vec<u64>> {
    let mut sent = Vec::new();
    let found = words.iter().flat_map(|text| answers(text, &listen.topic));
    for (seq, text) in found {
        if !listen.open.contains(&seq) || sent.contains(&seq) {
            continue;
        }
        let path = store.topic_path(&listen.topic).ok_or_else(|| io::Error::other("invalid topic"))?;
        let ctx = Context::now("said".into())?;
        store.transact(&path, |channel| answer_outcome(channel, listen, seq, &text, &ctx))?.map_err(io::Error::other)?;
        sent.push(seq);
    }
    Ok(sent)
}

fn is_answered(channel: &Channel, member: &str, seq: u64) -> bool {
    channel.posts.iter().any(|post| post.from == member && post.reply_to == Some(seq))
}

/// The answer as a line of the topic, unless the member has answered already.
fn answer_outcome(channel: &Channel, listen: &Listen, seq: u64, text: &str, ctx: &Context) -> Outcome<Result<(), Code>> {
    if is_answered(channel, &listen.member, seq) {
        return Outcome { line: None, result: Ok(()) };
    }
    // The answer to news is news: it need not wake a chat gone cold.
    let news = channel.posts.iter().any(|post| post.seq == seq && post.tag.is_some_and(Tag::folds));
    let nonce = format!("said-{seq}");
    let letter = PostInput {
        from: &listen.member,
        text,
        kind: Kind::Message,
        tag: news.then_some(Tag::Report),
        to: vec![],
        reply_to: Some(seq),
        paths: vec![],
        ttl_ms: None,
        nonce: Some(&nonce),
        via: Some(&ctx.via),
        verified: false,
    };
    match decide_post(channel, letter, ctx.now_ms, &ctx.at, &ctx.new_id) {
        Ok(PostDecision::Append { line, .. }) => Outcome { line: Some(line), result: Ok(()) },
        Ok(PostDecision::Duplicate(_)) => Outcome { line: None, result: Ok(()) },
        Err(code) => Outcome { line: None, result: Err(code) },
    }
}

/// Readings of one member since its last wake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Heard {
    woken_at_ms: i64,
    tries: usize,
    /// `None` when its turn is over and read.
    next_ms: Option<i64>,
    /// What the status showed when the words were last read and sent.
    read: Option<Read>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Read {
    activity_ms: i64,
    over: bool,
    at_ms: i64,
}

impl Heard {
    /// What is known about the member; a newer wake begins anew.
    pub fn of(known: Option<Self>, listen: &Listen) -> Self {
        let first = Self { woken_at_ms: listen.woken_at_ms, tries: 1, next_ms: Some(next_try(0, listen.woken_at_ms)), read: None };
        known.filter(|known| known.woken_at_ms == listen.woken_at_ms).unwrap_or(first)
    }

    pub fn is_due(&self, now_ms: i64) -> bool {
        self.next_ms.is_some_and(|at| at <= now_ms)
    }

    /// Whether the session may hold words that were not read yet. A provider
    /// activity time may be stale even at the wake; read once and periodically
    /// independently of that time. Still require a newer time to mark the turn
    /// over, since the last message of a running one is left out.
    pub fn has_new_words(&self, status: &Value) -> bool {
        let Some(activity) = activity_ms(status) else { return true };
        let same = self.read.is_some_and(|read| {
            (read.activity_ms, read.over) == (activity, is_over(status, self.woken_at_ms))
                && self.next_ms.is_some_and(|now| now.saturating_sub(read.at_ms) < READ_AGAIN_MS)
        });
        !same
    }

    /// After a try: `status` as it was read, `failed` when the session could not
    /// be read or an answer in it could not be sent. Then all is read again.
    pub fn after(self, status: &Value, failed: bool, now_ms: i64) -> Self {
        let over = is_over(status, self.woken_at_ms);
        let next_ms = (!over || failed).then(|| next_try(self.tries, now_ms));
        let read = match activity_ms(status) {
            _ if failed => None,
            Some(activity_ms) if self.has_new_words(status) => Some(Read { activity_ms, over, at_ms: now_ms }),
            _ => self.read,
        };
        Self { tries: self.tries + 1, next_ms, read, ..self }
    }
}

#[cfg(test)]
mod tests {
    use super::super::channel::fold;
    use super::*;
    use serde_json::json;

    #[test]
    fn an_answer_is_what_follows_its_opening_line() {
        let found = |text: &str| answers(text, "agents");
        let one = |seq, text: &str| vec![(seq, text.to_owned())];
        assert_eq!(found("Answer agents#5: port 80"), one(5, "port 80"));
        assert_eq!(found("Looking.\n\n**Answer agents#5:** yes\n\n- a\n- b\n"), one(5, "yes\n\n- a\n- b"));
        assert_eq!(found("ответ agents#5:\nда"), one(5, "да"));
        assert_eq!(
            found("Answer agents#5: a\nAnswer k3s#6: other topic\nAnswer agents#7: c"),
            [(5, "a".to_owned()), (7, "c".to_owned())]
        );
        for none in ["Done.", "> Answer agents#5: quoted", "see Answer agents#5: x", "Answer agents#5: …", "Answer agents#5:", "Answer agents #5 x"] {
            assert_eq!(found(none), [], "{none}");
        }
        let long = found(&format!("Answer agents#5: {}", "я".repeat(MAX_TEXT_BYTES)));
        assert!(long[0].1.len() <= MAX_TEXT_BYTES && long[0].1.ends_with('я'));
        assert_eq!(found(&format!("{} yes", opening("agents", 5))), one(5, "yes"));
    }

    const TOPIC: &str = r#"{"type":"join","from":"b","session":"s-1"}
{"type":"join","from":"idle","session":"s-2"}
{"from":"a","text":"1","to":["b"]}
{"from":"a","text":"2","to":["b"]}
{"from":"a","text":"3","to":["b"]}
{"type":"wake","from":"b","upTo":3,"atMs":1000,"given":[1,2]}"#;

    #[test]
    fn only_given_letters_without_an_answer_are_waited_for() {
        let open = |lines: &str, now| {
            listens(&fold(lines), "t", now).into_iter().map(|l| (l.member, l.session, l.open)).collect::<Vec<_>>()
        };
        let of_b = |seqs: &[u64]| vec![("b".to_owned(), "s-1".to_owned(), seqs.iter().copied().collect())];
        assert_eq!(open(TOPIC, 2000), of_b(&[1, 2]), "3 was only named");
        let answered = format!("{TOPIC}\n{}", r#"{"from":"b","text":"x","replyTo":1}"#);
        assert_eq!(open(&answered, 2000), of_b(&[2]), "by any means");
        assert_eq!(open(TOPIC, 1000 + LISTEN_MS), []);
    }

    #[test]
    fn a_half_written_message_is_left_for_later() {
        let page = json!({"messages":[
            {"role":"user","text":"u"}, {"role":"assistant","text":"a"}, {"role":"assistant","text":"b"}]});
        assert_eq!(finished_words(&page, true), ["a", "b"]);
        assert_eq!(finished_words(&page, false), ["a"]);
        assert!(finished_words(&Value::Null, false).is_empty());
    }

    #[test]
    fn a_turn_is_over_only_after_the_wake() {
        let status = |state: &str, at: i64| json!({"status":state,"lastActivityAt":at});
        assert!(is_over(&status("idle", 11), 10));
        assert!(!is_over(&status("idle", 10), 10), "it has not begun yet");
        assert!(!is_over(&status("running", 11), 10));
        assert!(!is_over(&Value::Null, 10));
    }

    #[test]
    fn readings_grow_rarer_and_end_with_the_turn() {
        assert_eq!([0, 1, 5, 50].map(|tries| next_try(tries, 0) / 1000), [30, 60, 900, 900]);
        let listen = listens(&fold(TOPIC), "t", 2000).remove(0);
        let first = Heard::of(None, &listen);
        assert!(!first.is_due(30_999) && first.is_due(31_000));
        let [running, idle] = ["running", "idle"].map(|state| json!({"status":state,"lastActivityAt":31_000}));
        let second = first.after(&running, false, 31_000);
        assert!(!second.is_due(90_999) && second.is_due(91_000));
        assert!(!first.after(&idle, false, 31_000).is_due(i64::MAX), "all is read");
        assert!(first.after(&idle, true, 31_000).is_due(91_000), "the answer is still to be sent");
        assert!(first.after(&Value::Null, true, 31_000).is_due(91_000), "an unreadable session is not asked at once again");
        assert_eq!(Heard::of(Some(second), &listen), second);
        let woken = Listen { woken_at_ms: 500_000, ..listen };
        assert_eq!(Heard::of(Some(second.after(&idle, false, 0)), &woken), Heard::of(None, &woken));
    }

    #[test]
    fn an_answer_by_a_tool_in_the_meantime_is_enough() {
        let listen = listens(&fold(TOPIC), "t", 2000).remove(0);
        let ctx = Context {
            now_ms: 2000,
            at: "1970-01-01T00:00:02Z".into(),
            new_id: "fixture-answer".into(),
            new_key: "fixture-key".into(),
            via: "said".into(),
            session: None,
            mark: None,
            public_base: "https://herder.example/".into(),
            harnesses: Default::default,
        };
        let line = |topic: &str| answer_outcome(&fold(topic), &listen, 1, "x", &ctx).line;
        assert!(line(TOPIC).unwrap().contains("\"replyTo\":1"));
        assert_eq!(line(&format!("{TOPIC}\n{}", r#"{"from":"b","text":"y","replyTo":1}"#)), None);
    }

    #[test]
    fn a_session_is_read_only_when_it_may_hold_new_words() {
        let status = |state: &str, at: i64| json!({"status":state,"lastActivityAt":at});
        let new = Heard::of(None, &listens(&fold(TOPIC), "t", 2000).remove(0));
        let read = |state: &str, failed| new.after(&status(state, 1500), failed, 2000);
        for (heard, status, expected, why) in [
            (new, status("idle", 1000), true, "provider time may be stale on first read"),
            (new, status("running", 999), true, "provider time may precede the wake"),
            (new, status("running", 1500), true, "never read"),
            (read("running", false), status("running", 1500), false, "the same words"),
            (read("running", false), status("running", 1501), true, "newer words"),
            (read("running", false), status("idle", 1500), true, "the last message is finished now"),
            (read("running", true), status("running", 1500), true, "the last try failed"),
            (read("running", false), json!({"status":"running"}), true, "no time: read"),
        ] {
            assert_eq!(heard.has_new_words(&status), expected, "{why}");
        }
    }

    /// Found by maha-dot in review: a message may be finished while the turn runs
    /// on and its activity time stands still.
    #[test]
    fn a_long_turn_with_an_old_activity_time_is_still_read_every_hour() {
        let running = json!({"status":"running","lastActivityAt":1500});
        let mut heard = Heard::of(None, &listens(&fold(TOPIC), "t", 2000).remove(0));
        let mut read_at = Vec::new();
        while let Some(now) = heard.next_ms.filter(|now| *now < LISTEN_MS) {
            if heard.has_new_words(&running) {
                read_at.push(now);
            }
            heard = heard.after(&running, false, now);
        }
        assert!(read_at.len() <= 7, "{read_at:?}");
        assert!(read_at.windows(2).all(|two| two[1] - two[0] <= READ_AGAIN_MS + 15 * MINUTE_MS), "{read_at:?}");
        assert!(LISTEN_MS - read_at.last().unwrap() <= READ_AGAIN_MS + 15 * MINUTE_MS, "{read_at:?}");
    }
}
