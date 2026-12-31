//! The message that turns the commands on, and the instruction herder puts in front of its task.

use std::borrow::Cow;

/// The first line of a message that gives the model the shell: `@run <host>:<absolute folder>`.
pub const WORD: &str = "@run";
/// The command of the autopilot may stand on the line before it.
pub const AUTOPILOT: &str = "/autopilot";

/// Where the blocks of a chat run.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Target {
    pub host: String,
    pub folder: String,
}

/// A message that turns the commands on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked<'a> {
    pub target: Target,
    pub autopilot: bool,
    /// What follows the `@run` line; after `with_instruction` it begins with the instruction.
    pub task: &'a str,
}

fn first_line(text: &str) -> (&str, &str) {
    text.split_once('\n').unwrap_or((text, ""))
}

fn host_ok(host: &str) -> bool {
    !host.is_empty() && host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn folder_ok(folder: &str) -> bool {
    folder.starts_with('/') && !folder.chars().any(char::is_control) && !folder.split('/').any(|part| part == "..")
}

/// The target of a `@run` line, or nothing when the line is not one.
pub fn target(line: &str) -> Option<Target> {
    let rest = line.trim().strip_prefix(WORD)?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let (host, folder) = rest.trim().split_once(':')?;
    (host_ok(host) && folder_ok(folder.trim_end())).then(|| Target { host: host.into(), folder: folder.trim_end().into() })
}

/// Whether the message turns the commands on: its first line, or the line after `/autopilot`, is `@run <host>:<folder>`,
/// and a task follows.
pub fn asked(text: &str) -> Option<Asked<'_>> {
    let (line, rest) = first_line(text.trim_start());
    let (autopilot, line, rest) = if line.trim() == AUTOPILOT { (true, first_line(rest).0, first_line(rest).1) } else { (false, line, rest) };
    let target = target(line)?;
    let task = rest.trim();
    (!task.is_empty()).then_some(Asked { target, autopilot, task })
}

/// What herder tells the model before its task.
pub fn instruction(target: &Target) -> String {
    let Target { host, folder } = target;
    format!(
        "You work on {host} through a shell that you use by text. Write what you think first, as long as you need, and then end \
your message with exactly one block:\n\n```run\n<bash, one or several commands>\n```\n\nThe block runs in {folder} as soon \
as your message ends, and its output is the next message you get. Do not use your own tools or apps for this work: the \
block is the only way that works here. Never guess an output; stop after the block. Print at most about 200 lines at a \
time (sed -n, tail).\nA block is stopped after {minutes} minutes: narrow a command, put a long wait in shorter pieces.\nThe AGENTS.md \
of the project is in {folder} or at the root of its git repository: do not search outside that repository.\n\
To wait for GitHub checks, end with a plain line like WAIT: checks megamen32/agent-herder#1931 instead of a block. \
Herder watches the PR head for up to 3 hours and sends the result as your next message, without using a round. Do not \
run sleep or poll GitHub in a block while waiting for checks.\nWhen the whole task is done, end with a line that \
begins with DONE: and the proof, without a block.",
        minutes = super::wrap::LIMIT_S / 60,
    )
}

/// The text as it is sent: a message that turns the commands on keeps its first lines, so the chat can be read again
/// after a restart, and has the instruction in front of its task.
pub fn with_instruction(text: &str) -> Cow<'_, str> {
    match asked(text) {
        Some(asked) => {
            let instruction = instruction(&asked.target);
            if asked.task.starts_with(&instruction) {
                return Cow::Borrowed(text);
            }
            let Target { host, folder } = &asked.target;
            let head = if asked.autopilot { format!("{AUTOPILOT}\n") } else { String::new() };
            Cow::Owned(format!("{head}{WORD} {host}:{folder}\n{instruction}\n\nThe task:\n{}", asked.task))
        }
        _ => Cow::Borrowed(text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_only_a_first_line_with_the_word_turns_it_on() {
        for (text, expected) in [
            ("@run server-100:/home/u/wt\nПочини тест.", Some(("server-100", "/home/u/wt", false, "Почини тест."))),
            ("\n  @run h.local:/srv/a b\n\nЗадача", Some(("h.local", "/srv/a b", false, "Задача"))),
            ("/autopilot\n@run server-100:/w\nЗадача", Some(("server-100", "/w", true, "Задача"))),
            ("Оцени: @run server-100:/w\nЗадача", None),
            ("Задача\n@run server-100:/w", None),
            ("@run server-100:/w", None),
            ("@runx server-100:/w\nЗадача", None),
            ("@run server-100:w\nЗадача", None),
            ("@run server-100:/w/../etc\nЗадача", None),
            ("@run :/w\nЗадача", None),
            ("@run server 100:/w\nЗадача", None),
            ("/autopilot\nЗадача", None),
            ("", None),
        ] {
            let got = asked(text).map(|a| (a.target.host, a.target.folder, a.autopilot, a.task.to_owned()));
            let expected = expected.map(|(h, f, p, t): (&str, &str, bool, &str)| (h.to_owned(), f.to_owned(), p, t.to_owned()));
            assert_eq!(got, expected, "{text:?}");
        }
    }

    #[test]
    fn table_the_instruction_goes_in_front_of_the_task_once() {
        let task = with_instruction("@run h:/w\nYou work on tests.");
        assert!(task.ends_with("The task:\nYou work on tests."));
        assert_eq!(with_instruction(&task), task);
        let sent = with_instruction("@run server-100:/w\nПочини тест.");
        assert!(sent.starts_with("@run server-100:/w\nYou work on server-100 through a shell"), "{sent}");
        assert!(sent.contains("The block runs in /w as soon") && sent.ends_with("The task:\nПочини тест."), "{sent}");
        assert_eq!(with_instruction(&sent), sent, "a text that has it is not given it again");
        assert_eq!(asked(&sent).map(|a| a.target), asked("@run server-100:/w\nx").map(|a| a.target), "the sent text is read again");
        let autopilot = with_instruction("/autopilot\n@run server-100:/w\nЗадача");
        assert!(autopilot.starts_with("/autopilot\n@run server-100:/w\nYou work on"), "{autopilot}");
        for plain in ["Привет", "Оцени: @run server-100:/w\nx", ""] {
            assert_eq!(with_instruction(plain), plain, "{plain:?}");
        }
        assert!(!instruction(&Target { host: "h".into(), folder: "/f".into() }).contains("ChatGPT"), "no adapter is named");
    }

    #[test]
    fn table_the_instruction_tells_the_limit_and_where_agents_md_is_in_one_line_each() {
        let text = instruction(&Target { host: "h".into(), folder: "/w/p".into() });
        for line in [
            "A block is stopped after 20 minutes: narrow a command, put a long wait in shorter pieces.",
            "The AGENTS.md of the project is in /w/p or at the root of its git repository: do not search outside that repository.",
        ] {
            assert!(text.lines().any(|l| l == line), "{line:?} is a line of its own: {text}");
        }
    }
}
