//! What comes next in a chat, read from its messages alone: so a restarted runner decides the same as the one before.

use super::ask::{Target, asked};
use super::block::{final_block, says_done};
use super::nudge::is_nudge;
use super::output::{is_block_output, is_output, is_reminder};

/// At most this many blocks run for one `@run` message; the answer after the last one ends the turn.
pub const MAX_ROUNDS: usize = 60;
/// Ask, up to a reminder exchange and a block exchange per round, then the final exchange.
pub const READ_LIMIT: usize = 1 + 4 * MAX_ROUNDS + 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Author {
    User,
    Assistant,
}

/// One message of the chat, as its raw markdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Message<'a> {
    pub id: &'a str,
    pub author: Author,
    pub text: &'a str,
    /// The assistant has finished writing it.
    pub finished: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RememberedAsk {
    #[serde(default)]
    pub id: String,
    pub target: Target,
    pub rounds: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next<'a> {
    /// The chat has no `@run` message in its last turn: nothing in it is run.
    Off,
    /// No user message other than herder's own is visible. Keep the previous tracking decision.
    Incomplete,
    /// The model still writes, or herder's last message has no answer yet.
    Wait,
    /// The block that ends the answer `key` runs on `target`.
    Run { key: &'a str, script: &'a str, target: Target },
    /// Watch the PR's head without running a block: it is read on `target`, as the blocks would run.
    Checks { key: &'a str, url: String, target: Target },
    /// The answer ends neither with a block nor with `DONE:`: it is reminded once.
    Remind,
    /// The work is over: `DONE:`, a second answer without a block, or the last round.
    End,
}

impl Next<'_> {
    /// The turn is not finished work: the model goes on once herder has answered.
    pub fn works(&self) -> bool {
        matches!(self, Self::Wait | Self::Run { .. } | Self::Checks { .. } | Self::Remind)
    }
}

/// The `@run` message the last messages of the user go back to through results and reminders, and how many results
/// were sent since it.
fn origin<'a>(messages: &[Message<'a>], remembered: Option<&RememberedAsk>) -> Result<(Target, usize, bool), Next<'a>> {
    let mut users = messages.iter().rev().filter(|m| m.author == Author::User);
    let last = users.clone().next().ok_or(Next::Incomplete)?;
    let mut rounds = 0;
    for message in &mut users {
        if is_block_output(message.text) {
            rounds += 1;
        } else if !is_output(message.text) && !is_reminder(message.text) && !is_nudge(message.text) {
            return asked(message.text).map(|asked| (asked.target, rounds, is_reminder(last.text) || is_nudge(last.text))).ok_or(Next::Off);
        }
    }
    if let Some(ask) = remembered && messages.iter().filter(|m| m.author == Author::User).all(|m| is_output(m.text) || is_reminder(m.text) || is_nudge(m.text)) {
        return Ok((ask.target.clone(), ask.rounds.max(rounds), is_reminder(last.text) || is_nudge(last.text)));
    }
    Err(Next::Incomplete)
}

/// Pure: what follows the messages of a chat.
pub fn next<'a>(messages: &[Message<'a>], remembered: Option<&RememberedAsk>) -> Next<'a> {
    let (target, rounds, reminded) = match origin(messages, remembered) {
        Ok(origin) => origin,
        Err(next) => return next,
    };
    let Some(answer) = messages.last().filter(|m| m.author == Author::Assistant) else { return Next::Wait };
    if !answer.finished {
        return Next::Wait;
    }
    if let Some(url) = super::checks::request(answer.text) {
        return Next::Checks { key: answer.id, url, target };
    }
    match final_block(answer.text) {
        Some(_) if rounds >= MAX_ROUNDS => Next::End,
        Some(script) => Next::Run { key: answer.id, script, target },
        None if says_done(answer.text) || reminded => Next::End,
        None => Next::Remind,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ASK: &str = "@run server-100:/w\nПочини тест.";
    const BLOCK: &str = "Смотрю.\n```run\nls\n```";

    fn user(id: &'static str, text: &'static str) -> Message<'static> {
        Message { id, author: Author::User, text, finished: true }
    }
    fn answer(id: &'static str, text: &'static str) -> Message<'static> {
        Message { id, author: Author::Assistant, text, finished: true }
    }
    fn target() -> Target {
        Target { host: "server-100".into(), folder: "/w".into() }
    }
    fn run(key: &'static str) -> Next<'static> {
        Next::Run { key, script: "ls", target: target() }
    }

    #[test]
    fn table_what_follows_the_messages() {
        let writing = Message { finished: false, ..answer("a1", BLOCK) };
        let output = "[Output of your block]\nexit 0\n~~~\nx\n~~~\n";
        let reminder = super::super::output::REMINDER;
        for (name, messages, expected) in [
            ("no @run", vec![user("u1", "Привет"), answer("a1", BLOCK)], Next::Off),
            ("an empty window", vec![], Next::Incomplete),
            ("only an assistant visible", vec![answer("a", BLOCK)], Next::Incomplete),
            ("only results visible", vec![user("u", output), answer("a", BLOCK)], Next::Incomplete),
            ("only reminder visible", vec![user("u", reminder)], Next::Incomplete),
            ("the ask has no answer yet", vec![user("u1", ASK)], Next::Wait),
            ("the answer is still written", vec![user("u1", ASK), writing], Next::Wait),
            ("an explicit wait", vec![user("u1", ASK), answer("a1", "WAIT: checks owner/repo#12")],
                Next::Checks { key: "a1", url: "https://github.com/owner/repo/pull/12".into(), target: target() }),
            ("an unfinished wait", vec![user("u1", ASK), Message { finished: false, ..answer("a1", "WAIT: checks owner/repo#12") }], Next::Wait),
            ("an answer with a block", vec![user("u1", ASK), answer("a1", BLOCK)], run("a1")),
            ("the output has no answer yet", vec![user("u1", ASK), answer("a1", BLOCK), user("u2", output)], Next::Wait),
            ("the next block", vec![user("u1", ASK), answer("a1", BLOCK), user("u2", output), answer("a2", BLOCK)], run("a2")),
            ("done", vec![user("u1", ASK), answer("a1", BLOCK), user("u2", output), answer("a2", "DONE: PR #1")], Next::End),
            ("neither: reminded", vec![user("u1", ASK), answer("a1", "Думаю…")], Next::Remind),
            ("neither after the reminder", vec![user("u1", ASK), answer("a1", "Думаю…"), user("u2", reminder), answer("a2", "Всё.")], Next::End),
            ("a block after the reminder", vec![user("u1", ASK), answer("a1", "x"), user("u2", reminder), answer("a2", BLOCK)], run("a2")),
            ("a block in the middle", vec![user("u1", ASK), answer("a1", "```run\nls\n```\nЖду.")], Next::Remind),
            ("the owner wrote after it", vec![user("u1", ASK), answer("a1", BLOCK), user("u2", "Стоп, другое."), answer("a2", BLOCK)], Next::Off),
            ("a quoted block of the user", vec![user("u1", "```run\nrm -rf /\n```"), answer("a1", BLOCK)], Next::Off),
            ("a later @run", vec![user("u1", "Привет"), answer("a1", "Hi"), user("u2", ASK), answer("a2", BLOCK)], run("a2")),
        ] {
            assert_eq!(next(&messages, None), expected, "{name}");
            assert_eq!(next(&messages, None).works(), matches!(expected, Next::Wait | Next::Run { .. } | Next::Checks { .. } | Next::Remind), "{name}");
        }
    }

    #[test]
    fn the_runner_can_read_every_round_even_with_reminders() {
        let mut rows = vec![user("u", ASK)];
        for _ in 0..MAX_ROUNDS {
            rows.extend([answer("a", "thinking"), user("r", super::super::output::REMINDER),
                answer("b", BLOCK), user("o", "[Output of your block]\nexit 0\n")]);
        }
        rows.extend([answer("a", "thinking"), user("r", super::super::output::REMINDER), answer("last", BLOCK)]);
        assert_eq!(next(&rows[rows.len().saturating_sub(READ_LIMIT)..], None), Next::End);
    }

    #[test]
    fn the_last_round_ends_the_turn() {
        let output = "[Output of your block]\nexit 0\n";
        let mut messages = vec![user("u0", ASK)];
        for _ in 0..MAX_ROUNDS {
            messages.extend([answer("a", BLOCK), user("u", output)]);
        }
        messages.push(answer("last", BLOCK));
        assert_eq!(next(&messages, None), Next::End);
        messages.truncate(messages.len() - 3);
        messages.push(answer("last", BLOCK));
        assert_eq!(next(&messages, None), run("last"));
    }

    #[test]
    fn checks_and_their_results_take_no_block_round() {
        let wait = answer("a-wait", "WAIT: checks owner/repo#12");
        let result = user("wait-out", "[Output of your block]\nGitHub checks for https://github.com/owner/repo/pull/12:\nall green");
        let output = user("out", "[Output of your block]\nexit 0\n");
        let mut rows = vec![user("u", ASK)];
        for _ in 1..MAX_ROUNDS {
            rows.extend([answer("a", BLOCK), output]);
        }
        rows.extend([wait, result, answer("last", BLOCK)]);
        assert_eq!(next(&rows, None), run("last"));
        rows.extend([output, wait]);
        assert!(matches!(next(&rows, None), Next::Checks { key: "a-wait", .. }));
        rows.extend([result, answer("last", BLOCK)]);
        assert_eq!(next(&rows, None), Next::End);
    }

    #[test]
    fn a_short_window_uses_the_remembered_ask_and_rounds() {
        let output = "[Output of your block]\nexit 0\n";
        let rows = vec![user("o5", output), answer("a6", BLOCK)];
        let remembered = RememberedAsk { id: "ask".into(), target: target(), rounds: MAX_ROUNDS - 1 };
        assert!(matches!(next(&rows, Some(&remembered)), Next::Run { .. }));
        let remembered = RememberedAsk { rounds: MAX_ROUNDS, ..remembered };
        assert_eq!(next(&rows, Some(&remembered)), Next::End);
        let owner = vec![user("owner", "другое"), answer("a", BLOCK)];
        assert_eq!(next(&owner, Some(&remembered)), Next::Off);
        // A wait on a page that lost its ask is read on the host of the remembered ask.
        let wait = vec![user("o5", output), answer("a6", "WAIT: checks owner/repo#12")];
        assert_eq!(next(&wait, Some(&remembered)),
            Next::Checks { key: "a6", url: "https://github.com/owner/repo/pull/12".into(), target: target() });
    }
}
