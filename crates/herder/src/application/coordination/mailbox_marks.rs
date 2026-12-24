//! Chats whose connection shows only an opaque mark (ChatGPT, claude.ai). The
//! notice that wakes a session carries a code nobody else gets; the caller who
//! brings it back is that session, and its mark is remembered for all topics.

use super::{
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
fn split(me: &str) -> (&str, Option<&str>) {
    let is_code = |code: &&str| code.len() == CODE_LEN && code.bytes().all(|b| b.is_ascii_hexdigit());
    match me.trim().rsplit_once('~') {
        Some((id, code)) if !id.is_empty() && is_code(&code) => (id, Some(code)),
        _ => (me, None),
    }
}

fn session_of(callers: &str, mark: &str) -> Option<String> {
    let known = callers.lines().rev().filter_map(|line| serde_json::from_str::<Known>(line).ok());
    known.into_iter().find(|known| known.mark == mark).map(|known| known.session)
}

/// The line to add when the code proves that the mark is the member's session.
fn learned(callers: &str, mark: &str, session: &str, secret: &str, given: &str) -> Option<String> {
    let session = canonical(session);
    let proven = !session.is_empty() && code(secret, &session) == given;
    let news = session_of(callers, mark).as_ref() != Some(&session);
    let known = Known { mark: mark.into(), session };
    (proven && news).then(|| serde_json::to_string(&known).expect("strings serialize"))
}

/// Takes the code off `me` and names the caller's session where it is known.
/// Whatever fails here only leaves the caller unnamed.
pub fn recognise(store: &ChannelStore, args: &mut Value, ctx: &Context) -> Context {
    let mut ctx = ctx.clone();
    let given = args["me"].as_str().map(|me| split(me)).and_then(|(id, code)| Some((id.to_owned(), code?.to_owned())));
    if let Some((id, _)) = &given {
        args["me"] = Value::from(id.as_str());
    }
    if let (None, Some(mark)) = (&ctx.session, &ctx.mark) {
        if let Some((id, given)) = &given {
            let _ = learn(store, args["topic"].as_str().unwrap_or_default(), id, mark, given, &ctx);
        }
        ctx.session = session_of(&store.callers().unwrap_or_default(), mark);
    }
    ctx
}

fn learn(store: &ChannelStore, topic: &str, id: &str, mark: &str, given: &str, ctx: &Context) -> std::io::Result<()> {
    let Some(path) = store.topic_path(topic) else {
        return Ok(());
    };
    let channel = store.read(&path)?;
    let session = channel.members.get(id).and_then(|member| member.session.as_deref());
    let secret = store.link_secret(&ctx.new_key)?;
    let line = learned(&store.callers()?, mark, session.unwrap_or_default(), &secret, given);
    line.map_or(Ok(()), |line| store.add_caller(&line))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let moved = learned(&line, "m", "session:2", "s", &code("s", "session:2")).unwrap();
        assert_eq!(session_of(&format!("{line}\nbroken\n{moved}"), "m").as_deref(), Some("session:2"));
    }
}
