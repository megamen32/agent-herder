//! A message herder sent into a chat, until a page of the chat shows it. A page read right after a send may still give the
//! messages from before it (live 29.12: `DONE:` of the last turn was last, and the chat was forgotten while the model
//! answered the new `@run` message with a block). Such a page tells nothing about the chat: it is read again, and after a
//! while the tab is loaded again; only after a few reloads that still lack the message is the page judged as it stands.

use super::ask::asked;
use super::turn::{Author, Message};

/// How long a page may lag behind a send before its tab is loaded again, in seconds; again after each reload.
pub const SHOW_WITHIN_S: u64 = 120;
/// How many reloads of the tab before the page is judged as it stands.
pub const RELOADS: u32 = 2;

/// Kept in the ledger beside the working chat, so a restarted runner waits for the same message.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Awaited {
    /// The id the site gave the sent message.
    #[serde(default)]
    pub message: Option<String>,
    /// The id of the `@run` message the chat answered before the send: a page that shows the send has a newer one.
    #[serde(default)]
    pub replaces: Option<String>,
    /// When it was sent, in Unix seconds.
    pub at_s: u64,
    #[serde(default)]
    pub reloads: u32,
}

/// What a page is good for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    /// It shows the sent message (or nothing is awaited): judge the chat by it.
    Shows,
    /// It is older than the send: read it again later, the chat stays as it was.
    Old,
    /// Old for too long: load the tab again.
    Reload,
    /// Still old after the reloads: judge the chat by it, and say so.
    GiveUp,
}

/// Pure: the page shows the awaited message. Without any id to look for there is nothing to wait for.
pub fn shows(messages: &[Message<'_>], awaited: &Awaited) -> bool {
    let users = messages.iter().filter(|m| m.author == Author::User);
    if let Some(id) = &awaited.message && users.clone().any(|m| m.id == id.as_str()) {
        return true;
    }
    match (&awaited.message, &awaited.replaces) {
        (_, Some(old)) => users.rev().find(|m| asked(m.text).is_some()).is_some_and(|ask| ask.id != old.as_str()),
        (Some(_), None) => false,
        (None, None) => true,
    }
}

/// Pure: what the page of a chat is good for, `now_s` seconds since the epoch.
pub fn page(messages: &[Message<'_>], awaited: Option<&Awaited>, now_s: u64) -> Page {
    let Some(awaited) = awaited else { return Page::Shows };
    if shows(messages, awaited) {
        Page::Shows
    } else if now_s < awaited.at_s + SHOW_WITHIN_S * (u64::from(awaited.reloads) + 1) {
        Page::Old
    } else if awaited.reloads < RELOADS {
        Page::Reload
    } else {
        Page::GiveUp
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ASK: &str = "@run server-100:/w\nПочини тест.";
    const AGAIN: &str = "@run server-100:/w\nЕщё раз.";
    const OUTPUT: &str = "[Output of your block]\nexit 0\n";

    fn user(id: &'static str, text: &'static str) -> Message<'static> {
        Message { id, author: Author::User, text, finished: true }
    }
    fn answer(id: &'static str, text: &'static str) -> Message<'static> {
        Message { id, author: Author::Assistant, text, finished: true }
    }
    fn awaited(message: Option<&str>, replaces: Option<&str>, reloads: u32) -> Awaited {
        Awaited { message: message.map(str::to_owned), replaces: replaces.map(str::to_owned), at_s: 1_000, reloads }
    }

    #[test]
    fn table_a_page_is_judged_only_once_it_shows_the_sent_message() {
        let old = vec![user("u1", ASK), answer("a1", "```run\nls\n```"), user("u2", OUTPUT), answer("a2", "DONE: готово")];
        let mut new = old.clone();
        new.extend([user("u3", AGAIN), answer("a3", "```run\nls\n```")]);
        let short_old = vec![user("u2", OUTPUT), answer("a2", "DONE: готово")];
        let at = 1_000;
        for (name, page_of, waits, now, expected) in [
            ("nothing awaited", &old, None, at, Page::Shows),
            ("the id is on the page", &new, Some(awaited(Some("u3"), None, 0)), at + 2, Page::Shows),
            ("an old page right after the send", &old, Some(awaited(Some("u3"), None, 0)), at + 2, Page::Old),
            ("an old page, a while later", &old, Some(awaited(Some("u3"), None, 0)), at + SHOW_WITHIN_S - 1, Page::Old),
            ("an old page for too long", &old, Some(awaited(Some("u3"), None, 0)), at + SHOW_WITHIN_S, Page::Reload),
            ("old after one reload, not yet due", &old, Some(awaited(Some("u3"), None, 1)), at + SHOW_WITHIN_S + 1, Page::Old),
            ("old after one reload", &old, Some(awaited(Some("u3"), None, 1)), at + 2 * SHOW_WITHIN_S, Page::Reload),
            ("old after every reload", &old, Some(awaited(Some("u3"), None, RELOADS)), at + 3 * SHOW_WITHIN_S, Page::GiveUp),
            ("no id: a newer ask than the one it replaces", &new, Some(awaited(None, Some("u1"), 0)), at + 2, Page::Shows),
            ("no id: the replaced ask is still the last", &old, Some(awaited(None, Some("u1"), 0)), at + 2, Page::Old),
            ("no id: a short page without any ask", &short_old, Some(awaited(None, Some("u1"), 0)), at + 2, Page::Old),
            ("an unknown id, but a newer ask", &new, Some(awaited(Some("x"), Some("u1"), 0)), at + 2, Page::Shows),
            ("nothing to look for", &old, Some(awaited(None, None, 0)), at + 2, Page::Shows),
            ("the id names an answer, not a sent message", &new, Some(awaited(Some("a3"), None, 0)), at + 2, Page::Old),
        ] {
            assert_eq!(page(page_of, waits.as_ref(), now), expected, "{name}");
        }
    }

    #[test]
    fn an_awaited_message_survives_a_restart_and_an_older_ledger() {
        let kept = awaited(Some("u3"), Some("u1"), 1);
        let text = serde_json::to_string(&kept).unwrap();
        assert_eq!(serde_json::from_str::<Awaited>(&text).unwrap(), kept);
        assert_eq!(serde_json::from_str::<Awaited>(r#"{"at_s":5}"#).unwrap(), Awaited { message: None, replaces: None, at_s: 5, reloads: 0 });
    }
}
