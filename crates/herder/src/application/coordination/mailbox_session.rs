//! Which session a mailbox member is, so that herder can wake it. Clients that
//! name their session in every call are bound without asking; the others are
//! asked once, and herder never guesses.

use super::channel::{
    Channel, Post,
    address::{holder_of, role_of},
};
use serde_json::{Value, json};

/// The session to write down for a member, when that changes anything. An empty
/// known session means the member asked for no notices. Writing a letter moves
/// the address to the writer's present session; reading only fills a gap.
pub fn rebind<'a>(known: Option<&str>, caller: Option<&'a str>, writes: bool) -> Option<&'a str> {
    let caller = caller?;
    match known {
        None => Some(caller),
        Some("") => None,
        Some(known) => (writes && known != caller).then_some(caller),
    }
}

pub use super::channel::session::canonical;

/// Whom the letter is meant for but does not wake, and why, for its writer.
pub fn asleep(channel: &Channel, post: &Post) -> Vec<Value> {
    let answered = post.reply_to.filter(|_| post.to.is_empty());
    let author = answered.and_then(|seq| channel.posts.iter().find(|known| known.seq == seq));
    let meant: Vec<String> = post
        .to
        .iter()
        .flat_map(|to| recipient(channel, to))
        .chain(author.map(|known| known.from.clone()))
        .collect();
    meant
        .into_iter()
        .filter(|id| *id != post.from)
        .filter_map(|id| {
            let why = match channel.members.get(&id).map(|member| member.session.as_deref()) {
                Some(Some("")) => "it switched notices off and sees the letter when it reads the mailbox".to_owned(),
                Some(Some(_)) => format!(
                    "its session did not take the last letter ({}); herder tries this one once, count on it only when it reads the mailbox",
                    channel.refused.get(&id)?.why,
                ),
                Some(None) => "herder does not know its session; it sees the letter when it reads the mailbox".to_owned(),
                None => "nobody has used this id in this topic yet; check the spelling".to_owned(),
            };
            Some(json!({"id": id, "why": why}))
        })
        .collect()
}

/// The member a written `to` stands for: a role or alias gives its holder, an
/// address with a project is for another topic, anything else is itself.
fn recipient(channel: &Channel, to: &str) -> Vec<String> {
    if let Some(holder) = holder_of(channel, to) {
        return vec![holder];
    }
    if to.contains('@') || role_of(channel, to).is_some() {
        return vec![];
    }
    vec![to.to_owned()]
}

/// Tells the reader or writer whether a letter will wake it, and asks for the
/// session when the connection does not show it.
pub fn wake_json(channel: &Channel, topic: &str, me: &str) -> Value {
    let known = channel
        .members
        .get(me)
        .and_then(|member| member.session.as_deref());
    match known {
        Some("") => json!({"on": false}),
        Some(session) => json!({"on": true, "session": session}),
        None => json!({"on": false, "ask": format!(
            "Herder cannot see over this connection which session you are, so letters to you wake nobody. \
Tell it once: mailbox_join {{\"topic\":\"{topic}\",\"me\":\"{me}\",\"session\":\"…\"}}. \
In a claude.ai or cloud Claude Code session that is `claude-web:session_…` with your own session id; \
elsewhere your herder session_ref. If you do not know yours (a ChatGPT chat does not), ask the agent that \
started you to make this call for you: it got your session_ref when it created you. Never put another session \
there. \"session\":\"\" stops this reminder.")}),
    }
}

#[cfg(test)]
mod tests {
    use super::super::channel::fold;
    use super::*;

    #[test]
    fn rebinding_never_overrides_a_refusal_or_a_reader() {
        assert_eq!(rebind(None, None, true), None);
        assert_eq!(rebind(Some("s"), None, true), None);
        assert_eq!(rebind(None, Some("s"), false), Some("s"));
        assert_eq!(rebind(Some(""), Some("s"), true), None);
        assert_eq!(rebind(Some("old"), Some("new"), false), None);
        assert_eq!(rebind(Some("old"), Some("new"), true), Some("new"));
        assert_eq!(rebind(Some("s"), Some("s"), true), None);
    }

    #[test]
    fn a_claude_room_is_found_in_whatever_was_written() {
        let page = "https://claude.ai/duet/chan_01A?pane=tasks&task=ue2";
        assert_eq!(canonical(page), "claude-web:chan_01A");
        assert_eq!(canonical("https://claude.ai/code/session_01B"), "claude-web:session_01B");
        assert_eq!(canonical("cse_01B"), "claude-web:session_01B");
        for same in ["", "session:46cb", "codex:01a2-7", "claude-web:session_01B", "https://evil/chan_1", "chan_"] {
            assert_eq!(canonical(same), same);
        }
    }

    #[test]
    fn a_writer_learns_who_sleeps_and_why() {
        let channel = fold(
            "{\"type\":\"join\",\"from\":\"on\",\"session\":\"codex:1\"}\n{\"type\":\"join\",\"from\":\"off\",\"session\":\"\"}\n{\"from\":\"plain\",\"text\":\"x\"}\n",
        );
        let ids = |to: &[&str], reply_to| {
            let post = Post {
                from: "me".into(),
                to: to.iter().map(|id| (*id).into()).collect(),
                reply_to,
                ..Post::default()
            };
            let rows = asleep(&channel, &post);
            rows.iter().map(|row| row["id"].as_str().unwrap().to_owned()).collect::<Vec<_>>()
        };
        assert_eq!(ids(&["on", "off", "plain", "typo", "me"], None), ["off", "plain", "typo"]);
        assert_eq!(ids(&[], Some(1)), ["plain"], "an answer is meant for its author");
        assert_eq!(ids(&["on"], Some(1)), Vec::<String>::new());
        assert_eq!(ids(&[], None), Vec::<String>::new());
    }

    #[test]
    fn a_session_that_refused_the_last_letter_is_asleep_until_one_arrives() {
        let post = Post { from: "me".into(), to: vec!["far".into()], ..Post::default() };
        let join = "{\"type\":\"join\",\"from\":\"far\",\"session\":\"claude-web:session_1\"}\n{\"from\":\"me\",\"text\":\"x\",\"to\":[\"far\"]}\n";
        let refused = "{\"type\":\"wake\",\"from\":\"far\",\"upTo\":1,\"failed\":\"cloud_session_needs_trusted_device\"}\n";
        let took = "{\"type\":\"wake\",\"from\":\"far\",\"upTo\":1,\"given\":[1]}\n";
        let moved = "{\"type\":\"join\",\"from\":\"far\",\"session\":\"codex:2\"}\n";
        for (lines, sleeps) in [
            (join.to_owned(), false),
            (format!("{join}{refused}"), true),
            (format!("{join}{refused}{took}"), false),
            (format!("{join}{refused}{moved}"), false),
        ] {
            let rows = asleep(&fold(&lines), &post);
            assert_eq!(rows.len(), usize::from(sleeps), "{lines}");
            if sleeps {
                let why = rows[0]["why"].as_str().unwrap();
                assert!(why.contains("cloud_session_needs_trusted_device"), "{why}");
            }
        }
    }

    #[test]
    fn a_role_is_not_an_unknown_id_but_its_holder_can_sleep() {
        let channel = fold(
            "{\"type\":\"address\",\"from\":\"o\",\"name\":\"coordinator\",\"kind\":\"role\",\"holder\":\"quiet\",\"untilMs\":9,\"atMs\":1}\n{\"type\":\"join\",\"from\":\"quiet\"}\n",
        );
        let ids = |to: &[&str]| {
            let post = Post { from: "me".into(), to: to.iter().map(|id| (*id).into()).collect(), ..Post::default() };
            asleep(&channel, &post).iter().map(|row| row["id"].as_str().unwrap().to_owned()).collect::<Vec<_>>()
        };
        assert_eq!(ids(&["coordinator@bezhands"]), Vec::<String>::new(), "an address, not an id");
        assert_eq!(ids(&["coordinator"]), ["quiet"], "the holder without a session");
        assert_eq!(ids(&["nobody"]), ["nobody"]);
    }

    #[test]
    fn only_an_unknown_session_is_asked_for() {
        let channel = fold(
            "{\"type\":\"join\",\"from\":\"a\",\"session\":\"codex:1\"}\n{\"type\":\"join\",\"from\":\"b\",\"session\":\"\"}\n{\"type\":\"join\",\"from\":\"c\"}\n",
        );
        assert_eq!(wake_json(&channel, "t", "a"), json!({"on":true,"session":"codex:1"}));
        assert_eq!(wake_json(&channel, "t", "b"), json!({"on":false}));
        for me in ["c", "stranger"] {
            let ask = wake_json(&channel, "t", me);
            assert!(ask["ask"].as_str().unwrap().contains(&format!("\"me\":\"{me}\"")));
        }
    }
}
