//! A letter to a chat whose usage limit is used up is not answered before the
//! limit resets, which may take days. The letter still goes there and waits;
//! beside it whoever holds the topic's role `deputy` gets the letter at once, in
//! the name of its writer, so that an answer goes there like any other.
//! Without a deputy its writer hears that, and until when, so that nobody
//! stands still for an answer that cannot come. Only `send` touches the disk.

use super::{
    channel::{
        Channel, Kind, MAX_TEXT_BYTES, Outcome, Post, PostDecision, PostInput, Wake, address::holder_of, can_wait,
        decide_post, session::canonical,
    },
    channel_store::ChannelStore,
    mailbox::Context,
    timestamp,
};
use serde_json::Value;

/// The role that answers while the others are out of their limit.
pub const DEPUTY: &str = "deputy";
const HERDER: &str = "herder";
/// Marks such a letter in the file, so that it is never relayed itself.
const VIA: &str = "limit";

/// When the used-up limit resets, by the answer of `session_status` with
/// `include_limit`. Without a clear reading nothing is known to be used up.
pub fn used_up(status: &Value, now_ms: i64) -> Option<i64> {
    let limit = &status["limit"];
    let reset = limit["resets_at_ms"].as_i64().filter(|reset| *reset > now_ms);
    reset.filter(|_| limit["status"] == "limited")
}

/// Whether a second look is worth it: the turn that a letter starts may be the
/// one that meets the limit, and a failed read says nothing. A session whose
/// harness reports no limit at all is not asked again.
pub fn look_again(status: Option<&Value>) -> bool {
    status.is_none_or(|status| !status["limit"].is_null())
}

/// The letters of a wake whose writers wait for an answer.
fn urgent<'a>(channel: &Channel, wake: &'a Wake) -> Vec<&'a Post> {
    let letters = wake.letters.iter();
    letters.filter(|post| post.via.as_deref() != Some(VIA) && !can_wait(channel, &wake.member, post)).collect()
}

/// Whether the limit of the addressee matters to anyone at all.
pub fn concerns(channel: &Channel, wake: &Wake) -> bool {
    !urgent(channel, wake).is_empty()
}

/// Who answers for `wake`: not the addressee itself under another name, and not
/// the writer.
fn deputy(channel: &Channel, wake: &Wake, writer: &str) -> Option<String> {
    let deputy = holder_of(channel, DEPUTY)?;
    let session = channel.members.get(&deputy)?.session.as_deref().filter(|session| !session.is_empty())?;
    let other = deputy != wake.member && deputy != writer && canonical(session) != canonical(&wake.session);
    other.then_some(deputy)
}

fn for_deputy(wake: &Wake, post: &Post, until: &str) -> String {
    let head = format!(
        "{} has used up its limit until {until}, so you, the deputy, answer in its place. Decide what the project's rules allow \
and what can be undone; leave the rest to {} and say so. Letter #{}:\n",
        wake.member, wake.member, post.seq,
    );
    quoted(&head, post)
}

/// A letter handed on under `head`, no longer than a letter may be.
pub(super) fn quoted(head: &str, post: &Post) -> String {
    let cut = format!("\n(cut here; mailbox_read shows letter #{} whole)", post.seq);
    if head.len() + post.text.len() <= MAX_TEXT_BYTES {
        return format!("{head}{}", post.text);
    }
    let end = post.text.floor_char_boundary(MAX_TEXT_BYTES.saturating_sub(head.len() + cut.len()));
    format!("{head}{}{cut}", &post.text[..end])
}

fn for_writer(wake: &Wake, post: &Post, until: &str) -> String {
    format!(
        "{} has used up its limit until {until} and nobody deputises for it here. Your letter #{} waits for it. Do not \
stand still until then: decide yourself what your task allows and what can be undone, or ask someone else.",
        wake.member, post.seq,
    )
}

/// The lines for all urgent letters of a wake; none for those already relayed.
pub fn relay_lines(channel: &Channel, wake: &Wake, until_ms: i64, ctx: &Context) -> Vec<String> {
    let until = timestamp(until_ms);
    let line = |post: &&Post| {
        // A deputy was not screened by the sender. Return only the wait note.
        let deputy = post.audience.is_none().then(|| deputy(channel, wake, &post.from)).flatten();
        // Nobody reads the letters of herder itself.
        let to = deputy.clone().or_else(|| (post.from != HERDER).then(|| post.from.clone()))?;
        let text = if deputy.is_some() { for_deputy(wake, post, &until) } else { for_writer(wake, post, &until) };
        let nonce = format!("limit-{}-{}", post.seq, wake.member);
        let input = PostInput {
            from: if deputy.is_some() { &post.from } else { HERDER },
            text: &text,
            kind: Kind::Message,
            tag: deputy.as_ref().and(post.tag),
            to: vec![to],
            reply_to: deputy.is_none().then_some(post.seq),
            paths: vec![],
            ttl_ms: None,
            nonce: Some(&nonce),
            via: Some(VIA),
            verified: false,
        };
        match decide_post(channel, input, ctx.now_ms, &ctx.at, &format!("{}-{}", ctx.new_id, post.seq)) {
            Ok(PostDecision::Append { line, .. }) => Some(line),
            // A repeated nonce: the letter is already there.
            _ => None,
        }
    };
    urgent(channel, wake).iter().filter_map(line).collect()
}

/// Writes them; the number of letters written.
pub fn send(store: &ChannelStore, topic: &str, wake: &Wake, until_ms: i64, ctx: &Context) -> std::io::Result<usize> {
    let path = store.topic_path(topic).ok_or_else(|| std::io::Error::other("invalid topic"))?;
    store.transact(&path, |channel| {
        let lines = relay_lines(channel, wake, until_ms, ctx);
        Outcome { result: lines.len(), line: (!lines.is_empty()).then(|| lines.join("\n")) }
    })
}

#[cfg(test)]
mod tests {
    use super::super::channel::{Tag, fold};
    use super::*;
    use serde_json::json;

    const NOW: i64 = 1_798_206_298_705;

    fn topic(lines: &[Value]) -> Channel {
        let member = |name: &str| json!({"type":"join","from":name,"session":format!("session:{name}")});
        let all = [member("boss"), member("worker"), member("stand-in")].into_iter().chain(lines.iter().cloned());
        fold(&all.map(|line| format!("{line}\n")).collect::<String>())
    }

    fn deputy_is(name: &str) -> Value {
        json!({"type":"address","from":name,"name":"deputy","kind":"role","holder":name,"untilMs":NOW + 1000})
    }

    fn letter(tag: &str, text: &str) -> Value {
        json!({"from":"worker","text":text,"to":["boss"],"tag":tag})
    }

    /// (to, text, tag) of what is written for the letters to `boss`.
    fn relayed(channel: &Channel) -> Vec<(String, String, Option<Tag>)> {
        written(channel).into_iter().map(|post| (post.to[0].clone(), post.text, post.tag)).collect()
    }

    fn written(channel: &Channel) -> Vec<Post> {
        let letters = channel.posts.iter().filter(|post| post.to == ["boss"]).cloned().collect();
        let wake = Wake { member: "boss".into(), session: "session:boss".into(), up_to: 9, letters, lapsed: vec![], roles: vec![], waits: None, asks: vec![], finished: None };
        let ctx = Context {
            now_ms: NOW, at: "T".into(), new_id: "id".into(), new_key: String::new(), via: "t".into(),
            session: None, mark: None, public_base: String::new(), harnesses: Default::default,
        };
        let lines = relay_lines(channel, &wake, NOW + 60_000, &ctx).join("\n");
        fold(&format!("{lines}\n")).posts
    }

    #[test]
    fn only_a_clear_refusal_with_a_reset_ahead_is_a_used_up_limit() {
        let limit = |status: &str, reset: Value| json!({"limit":{"status":status,"resets_at_ms":reset}});
        assert_eq!(used_up(&limit("limited", json!(NOW + 1)), NOW), Some(NOW + 1));
        for other in [limit("limited", json!(NOW)), limit("limited", Value::Null), limit("ok", json!(NOW + 1)), json!({"limit":null}), Value::Null] {
            assert_eq!(used_up(&other, NOW), None, "{other}");
        }
        assert!(look_again(None) && look_again(Some(&limit("ok", Value::Null))));
        assert!(!look_again(Some(&json!({"status":"idle","limit":null}))), "it reports no limits");
    }

    #[test]
    fn the_deputy_gets_the_question_whole_as_a_letter_of_its_writer() {
        let channel = topic(&[deputy_is("stand-in"), letter("question", "may I restart?")]);
        let [(to, text, tag)] = &relayed(&channel)[..] else { panic!() };
        assert_eq!((to.as_str(), *tag), ("stand-in", Some(Tag::Question)));
        assert!(text.contains("may I restart?") && text.contains("leave the rest to boss"), "{text}");
        assert_eq!(written(&channel)[0].from, "worker", "so an answer goes there");
        assert!(text.contains(&timestamp(NOW + 60_000)), "{text}");
    }

    #[test]
    fn screened_mail_waits_without_quoting_it_to_the_deputy() {
        let mut restricted = letter("question", "screened text");
        restricted["audience"] = json!(["boss"]);
        let channel = topic(&[deputy_is("stand-in"), restricted]);
        let [(to, text, _)] = &relayed(&channel)[..] else { panic!() };
        assert_eq!(to, "worker");
        assert!(!text.contains("screened text"), "{text}");
    }

    #[test]
    fn without_a_deputy_the_writer_hears_until_when() {
        for lines in [vec![], vec![deputy_is("boss")], vec![deputy_is("worker")]] {
            let channel = topic(&[lines, vec![letter("important", "may I restart?")]].concat());
            let [(to, text, _)] = &relayed(&channel)[..] else { panic!() };
            assert_eq!(to, "worker");
            assert!(text.contains("nobody deputises") && text.contains("Your letter #1"), "{text}");
        }
    }

    #[test]
    fn reports_relayed_letters_and_those_of_herder_stay() {
        let own = json!({"from":"herder","text":"due","to":["boss"],"tag":"important"});
        let relayed_before = json!({"from":"herder","text":"x","to":["boss"],"via":"limit"});
        let channel = topic(&[letter("report", "done"), own, relayed_before]);
        assert_eq!(relayed(&channel), []);
    }

    #[test]
    fn a_letter_at_the_size_limit_is_cut_and_says_so() {
        let channel = topic(&[deputy_is("stand-in"), letter("question", &"я".repeat(MAX_TEXT_BYTES / 2))]);
        let [(_, text, _)] = &relayed(&channel)[..] else { panic!() };
        assert!(text.len() <= MAX_TEXT_BYTES && text.ends_with("shows letter #1 whole)"));
    }
}
