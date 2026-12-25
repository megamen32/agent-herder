//! Chats whose connection shows only an opaque mark (ChatGPT, claude.ai). The
//! notice that wakes a session carries a code nobody else gets; the caller who
//! brings it back is that session, and its mark is remembered for all topics.

use super::{
    channel::Channel,
    channel_store::ChannelStore,
    mailbox::{Context, derive_key},
    mailbox_session::canonical,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const CODE_LEN: usize = 16;

/// One line of `callers.jsonl`; the last line about a mark counts.
#[derive(Debug, Deserialize, PartialEq, Serialize)]
struct Known {
    mark: String,
    session: String,
}

/// Derived, so nothing has to be kept between the notice and the answer.
pub fn code(secret: &str, session: &str) -> String {
    let mut code = derive_key(secret, &format!("caller:{}", canonical(session)), 0);
    code.truncate(CODE_LEN);
    code
}

/// `id~code` as the notice writes it. Anything else is a plain id.
pub(super) fn split(me: &str) -> (&str, Option<&str>) {
    let is_code = |code: &&str| code.len() == CODE_LEN && code.bytes().all(|b| b.is_ascii_hexdigit());
    match me.trim().rsplit_once('~') {
        Some((id, code)) if !id.is_empty() && is_code(&code) => (id, Some(code)),
        _ => (me, None),
    }
}

/// The plain id in what a notice told its reader to call itself.
pub fn without_code(me: &str) -> &str {
    split(me).0
}

fn session_of(callers: &str, mark: &str) -> Option<String> {
    let known = callers.lines().rev().filter_map(|line| serde_json::from_str::<Known>(line).ok());
    known.into_iter().find(|known| known.mark == mark).map(|known| known.session)
}

/// The line to add when the code proves that the mark is the member's session.
fn learned(callers: &str, mark: &str, session: &str, secret: &str, given: &str) -> Option<String> {
    let session = canonical(session);
    let proven = !session.is_empty() && !secret.is_empty() && code(secret, &session) == given;
    let news = session_of(callers, mark).as_ref() != Some(&session);
    let known = Known { mark: mark.into(), session };
    (proven && news).then(|| serde_json::to_string(&known).expect("strings serialize"))
}

/// What a call says about its sender, next to what herder knows.
struct Seen<'a> {
    me: &'a str,
    /// The session the client names itself.
    declared: Option<&'a str>,
    mark: Option<&'a str>,
    channel: &'a Channel,
    callers: &'a str,
    secret: &'a str,
}

#[derive(Debug, PartialEq)]
struct Recognised {
    me: String,
    session: Option<String>,
    /// The line to add to the known callers.
    learned: Option<String>,
}

/// A client that names its session is believed; otherwise its mark counts, and
/// a code may teach herder whose mark it is. Only a member's id gets codes, so
/// any other id that looks like one with a code is left whole.
fn recognised(seen: &Seen<'_>) -> Recognised {
    let member = |id: &str| seen.channel.members.contains_key(id.trim());
    let (me, given) = match split(seen.me) {
        (id, given) if member(id) && !member(seen.me) => (id, given),
        _ => (seen.me, None),
    };
    let mark = seen.mark.filter(|_| seen.declared.is_none());
    let member = seen.channel.members.get(me).and_then(|member| member.session.as_deref());
    let learned = mark.zip(given).zip(member).and_then(|((mark, given), session)| {
        learned(seen.callers, mark, session, seen.secret, given)
    });
    let known = || {
        let news = learned.as_deref().and_then(|line| session_of(line, mark?));
        news.or_else(|| session_of(seen.callers, mark?))
    };
    let session = seen.declared.map(str::to_owned).or_else(known);
    Recognised { me: me.to_owned(), session, learned }
}

/// Takes the code off `me` and names the caller's session where it is known.
/// Whatever cannot be read or written here only leaves the caller unnamed.
pub fn recognise(store: &ChannelStore, args: &mut Value, ctx: &Context) -> Context {
    let mut ctx = ctx.clone();
    let path = args["topic"].as_str().and_then(|topic| store.topic_path(topic));
    let channel = path.and_then(|path| store.read(&path).ok()).unwrap_or_default();
    // The secret is made on first use, which only a mark can call for.
    let secret = ctx.mark.as_ref().and_then(|_| store.link_secret(&ctx.new_key).ok());
    let result = recognised(&Seen {
        me: args["me"].as_str().unwrap_or_default(),
        declared: ctx.session.as_deref(),
        mark: ctx.mark.as_deref(),
        channel: &channel,
        callers: &store.callers().unwrap_or_default(),
        secret: secret.as_deref().unwrap_or_default(),
    });
    if let Some(line) = &result.learned {
        let _ = store.add_caller(line);
    }
    if args["me"].is_string() {
        args["me"] = Value::from(result.me);
    }
    ctx.session = result.session;
    ctx
}

#[cfg(test)]
mod tests {
    use super::super::channel::fold;
    use super::*;

    #[test]
    fn a_caller_is_recognised_by_its_own_word_then_by_its_mark() {
        let odd = "dot~0123456789abcdef";
        let channel = fold(&format!(
            "{{\"type\":\"join\",\"from\":\"dot\",\"session\":\"session:1\"}}\n{{\"type\":\"join\",\"from\":\"{odd}\"}}\n"
        ));
        let callers = r#"{"mark":"known","session":"session:9"}"#;
        let ask = |me: &str, declared, mark| {
            recognised(&Seen { me, declared, mark, channel: &channel, callers, secret: "s" })
        };
        let coded = format!("dot~{}", code("s", "session:1"));
        let new = ask(&coded, None, Some("new"));
        assert_eq!((new.me.as_str(), new.session.as_deref()), ("dot", Some("session:1")));
        assert!(new.learned.is_some());
        let named = ask(&coded, Some("codex:1"), Some("new"));
        assert_eq!((named.session.as_deref(), named.learned), (Some("codex:1"), None));
        let stale = ask("dot~fedcba9876543210", None, Some("new"));
        assert_eq!((stale.me.as_str(), stale.session, stale.learned), ("dot", None, None));
        assert_eq!(ask("any", None, Some("known")).session.as_deref(), Some("session:9"));
        assert_eq!(ask(odd, None, None).me, odd, "an id that only looks like one with a code");
        assert_eq!(ask(&odd.replace("dot", "new"), None, None).me, odd.replace("dot", "new"));
        assert_eq!(ask("any", None, None).session, None);
    }

    #[test]
    fn only_a_code_is_taken_off_an_id() {
        assert_eq!(split("dot~0123456789abcdef"), ("dot", Some("0123456789abcdef")));
        for plain in ["dot", "dot~x", "~0123456789abcdef", "dot~0123456789abcdeg", ""] {
            assert_eq!(split(plain), (plain, None));
        }
    }

    #[test]
    fn a_code_belongs_to_one_session_however_it_is_written() {
        assert_eq!(code("s", "https://claude.ai/code/session_1"), code("s", "claude-web:session_1"));
        assert_ne!(code("s", "session:1"), code("s", "session:2"));
        assert_ne!(code("s", "session:1"), code("t", "session:1"));
        assert_eq!(split(&format!("a~{}", code("s", "x"))).0, "a");
    }

    #[test]
    fn a_mark_is_learned_only_from_the_right_code_and_once() {
        let right = code("s", "session:1");
        let line = learned("", "m", "session:1", "s", &right).unwrap();
        assert_eq!(session_of(&line, "m").as_deref(), Some("session:1"));
        assert_eq!(session_of(&line, "other"), None);
        assert_eq!(learned(&line, "m", "session:1", "s", &right), None);
        assert_eq!(learned("", "m", "session:2", "s", &right), None);
        assert_eq!(learned("", "m", "", "s", &code("s", "")), None);
        assert_eq!(learned("", "m", "session:1", "", &code("", "session:1")), None, "no secret, no proof");
        let moved = learned(&line, "m", "session:2", "s", &code("s", "session:2")).unwrap();
        assert_eq!(session_of(&format!("{line}\nbroken\n{moved}"), "m").as_deref(), Some("session:2"));
    }
}
