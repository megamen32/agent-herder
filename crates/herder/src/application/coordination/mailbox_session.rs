//! Which session a mailbox member is, so that herder can wake it. Clients that
//! name their session in every call are bound without asking; the others are
//! asked once, and herder never guesses.

use super::channel::Channel;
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
