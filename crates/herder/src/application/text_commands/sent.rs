//! A message herder sent into a chat, until a page of the chat shows it. A page read right after a send may still give the
//! messages from before it (live 29.12: `DONE:` of the last turn was last, and the chat was forgotten while the model
//! answered the new `@run` message with a block). Such a page tells nothing about the chat: it is read again, and after a
//! while the tab is loaded again; only after a few reloads that still lack the message is the page judged as it stands.

use super::ask::asked;
use super::turn::{Author, Message, Next};

/// How long a page may lag behind a send before its tab is loaded again, in seconds; again after each reload. `stall_s`:
/// the wait before the first reload of a chat that shows nothing new (`stall::FIRST_S`).
pub fn show_within(stall_s: u64) -> u64 {
    stall_s.max(1).saturating_mul(2)
}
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
    /// When it was sent, or when its page was last to be loaded again, in Unix seconds.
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
        (message, Some(old)) => {
            // Another ask is newer only when the replaced one stands before it; a page without that one may be older still.
            let known = message.is_none() || users.clone().any(|m| m.id == old.as_str());
            known && users.rev().find(|m| asked(m.text).is_some()).is_some_and(|ask| ask.id != old.as_str())
        }
        (Some(_), None) => false,
        (None, None) => true,
    }
}

/// Pure: the page shows the awaited message with a finished answer after it, so nothing older can come for it any more. Until
/// then the message stays awaited: a page loaded again meanwhile may be older than the one before it.
pub fn settled(messages: &[Message<'_>], awaited: &Awaited) -> bool {
    shows(messages, awaited) && messages.last().is_some_and(|m| m.author == Author::Assistant && m.finished)
}

/// Pure: what is awaited after a try to load the page again at `now_s`. Only a page that really was `loaded` counts; the next
/// try is due a whole wait after this one, however late this one came.
pub fn reloaded(awaited: &Awaited, loaded: bool, now_s: u64) -> Awaited {
    Awaited { at_s: now_s, reloads: awaited.reloads + u32::from(loaded), ..awaited.clone() }
}

/// Pure: `messages` are no older than a page that ended with the message `last`, and tell more than to wait.
pub fn moved_on(messages: &[Message<'_>], last: &str, next: &Next<'_>) -> bool {
    *next != Next::Wait && messages.iter().any(|m| m.id == last)
}

/// Pure: what the page of a chat is good for, `now_s` seconds since the epoch. `within_s`: see `show_within`.
pub fn page(messages: &[Message<'_>], awaited: Option<&Awaited>, within_s: u64, now_s: u64) -> Page {
    let Some(awaited) = awaited else { return Page::Shows };
    if shows(messages, awaited) {
        Page::Shows
    } else if now_s < awaited.at_s.saturating_add(within_s) {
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
        let (at, within) = (1_000, show_within(60));
        assert_eq!((within, show_within(0)), (120, 2));
        for (name, page_of, waits, now, expected) in [
            ("nothing awaited", &old, None, at, Page::Shows),
            ("the id is on the page", &new, Some(awaited(Some("u3"), None, 0)), at + 2, Page::Shows),
            ("an old page right after the send", &old, Some(awaited(Some("u3"), None, 0)), at + 2, Page::Old),
            ("an old page, a while later", &old, Some(awaited(Some("u3"), None, 0)), at + within - 1, Page::Old),
            ("an old page for too long", &old, Some(awaited(Some("u3"), None, 0)), at + within, Page::Reload),
            ("old after one reload, not yet due", &old, Some(awaited(Some("u3"), None, 1)), at + within - 1, Page::Old),
            ("old after one reload", &old, Some(awaited(Some("u3"), None, 1)), at + within, Page::Reload),
            ("old after every reload", &old, Some(awaited(Some("u3"), None, RELOADS)), at + within, Page::GiveUp),
            ("no id: a newer ask than the one it replaces", &new, Some(awaited(None, Some("u1"), 0)), at + 2, Page::Shows),
            ("no id: the replaced ask is still the last", &old, Some(awaited(None, Some("u1"), 0)), at + 2, Page::Old),
            ("no id: a short page without any ask", &short_old, Some(awaited(None, Some("u1"), 0)), at + 2, Page::Old),
            ("an unknown id, but a newer ask", &new, Some(awaited(Some("x"), Some("u1"), 0)), at + 2, Page::Shows),
            ("an id, and a page from before even the replaced ask", &old, Some(awaited(Some("u9"), Some("u5"), 0)), at + 2, Page::Old),
            ("nothing to look for", &old, Some(awaited(None, None, 0)), at + 2, Page::Shows),
            ("the id names an answer, not a sent message", &new, Some(awaited(Some("a3"), None, 0)), at + 2, Page::Old),
        ] {
            assert_eq!(page(page_of, waits.as_ref(), within, now), expected, "{name}");
        }
    }

    #[test]
    fn table_only_a_loaded_page_counts_and_a_late_try_does_not_shorten_the_next_wait() {
        for (loaded, reloads) in [(true, 2), (false, 1)] {
            let next = reloaded(&awaited(Some("u3"), Some("u1"), 1), loaded, 90_000);
            assert_eq!(next, Awaited { at_s: 90_000, ..awaited(Some("u3"), Some("u1"), reloads) }, "loaded={loaded}");
            assert_eq!(page(&[], Some(&next), 120, 90_119), Page::Old, "loaded={loaded}");
        }
    }

    #[test]
    fn table_the_message_is_awaited_until_its_answer_is_whole() {
        let old = vec![user("u1", ASK), answer("a1", "DONE: готово")];
        let asked = [old.clone(), vec![user("u2", AGAIN)]].concat();
        let writing = [asked.clone(), vec![Message { finished: false, ..answer("a2", "```run") }]].concat();
        let whole = [asked.clone(), vec![answer("a2", "```run\nls\n```")]].concat();
        for (name, rows, is_settled, moves) in [
            ("a page from before the send", &old, false, false),
            ("only the sent message", &asked, false, false),
            ("the answer is written", &writing, false, false),
            ("the answer is whole", &whole, true, true),
        ] {
            assert_eq!(settled(rows, &awaited(Some("u2"), Some("u1"), 0)), is_settled, "{name}");
            assert_eq!(moved_on(rows, "u2", &super::super::turn::next(rows, None)), moves, "{name}");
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
