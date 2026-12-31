//! The message that brings the output of a block back to the model, and the reminder for an answer that ends neither
//! with a block nor with `DONE:`.

/// The first line of a result message: such a message of the user is herder's, not the owner's.
pub const HEAD: &str = "[Output of your block]";
/// The reminder; it is sent once per round.
pub const REMINDER: &str =
    "[Reminder] End your message with one ```run block, a WAIT: checks OWNER/REPO#N line to wait, or a DONE: line with the proof.";
/// About how long a result message may be, in characters.
pub const LIMIT: usize = 14_000;
/// The share of the limit stderr may take when stdout needs the room.
const ERR_SHARE: usize = 3_000;

/// What came of a block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome<'a> {
    /// None when it is not known: the reason is in `note`.
    pub exit: Option<i64>,
    pub stdout: &'a str,
    pub stderr: &'a str,
    /// The whole output was longer than what came back.
    pub cut: bool,
    /// Where the whole output is.
    pub full: &'a str,
    pub note: Option<&'a str>,
}

pub fn is_output(text: &str) -> bool {
    text.trim_start().starts_with(HEAD)
}

/// A wait result is internal output too, but only shell output counts toward the block limit.
pub fn is_block_output(text: &str) -> bool {
    is_output(text) && !text.trim_start().lines().nth(1).is_some_and(|line| line.starts_with(super::checks::RESULT_LINE))
}

pub fn is_reminder(text: &str) -> bool {
    text.trim_start().starts_with("[Reminder] End your message with one ```run block")
}

/// The end of `text` in at most `chars` characters, and whether anything was cut.
fn tail(text: &str, chars: usize) -> (&str, bool) {
    let count = text.chars().count();
    if count <= chars {
        return (text, false);
    }
    let start = text.char_indices().nth(count - chars).map_or(text.len(), |(at, _)| at);
    (&text[start..], true)
}

/// A fence of tildes longer than any run of tildes in the text.
fn fence(texts: &[&str]) -> String {
    let longest = texts.iter().flat_map(|t| t.split(|c| c != '~')).map(str::len).max().unwrap_or(0);
    "~".repeat(longest.max(2) + 1)
}

/// The result message: the exit code, stdout and stderr with their ends kept, at most about `LIMIT` characters.
pub fn message(outcome: &Outcome<'_>) -> String {
    let err_room = outcome.stderr.chars().count().min(ERR_SHARE);
    let (stderr, err_cut) = tail(outcome.stderr, err_room);
    let (stdout, out_cut) = tail(outcome.stdout, LIMIT.saturating_sub(err_room + 600));
    let marks = fence(&[stdout, stderr]);
    let exit = outcome.exit.map_or_else(|| "unknown".to_owned(), |code| code.to_string());
    let mut text = format!("{HEAD}\nexit {exit}\n");
    if let Some(note) = outcome.note {
        text += &format!("{note}\n");
    }
    if out_cut || err_cut || outcome.cut {
        text += &format!("The output is longer than shown; only its end is here. The whole of it: {}\n", outcome.full);
    }
    text += &format!("{marks}\n{stdout}\n{marks}\n");
    if !stderr.is_empty() {
        text += &format!("stderr:\n{marks}\n{stderr}\n{marks}\n");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome<'a>(stdout: &'a str, stderr: &'a str) -> Outcome<'a> {
        Outcome { exit: Some(0), stdout, stderr, cut: false, full: "~/.cache/herder-run/k.out", note: None }
    }

    #[test]
    fn a_short_output_comes_whole() {
        let text = message(&Outcome { exit: Some(2), ..outcome("one\ntwo", "bad") });
        assert_eq!(text, "[Output of your block]\nexit 2\n~~~\none\ntwo\n~~~\nstderr:\n~~~\nbad\n~~~\n");
        assert!(is_output(&text) && !is_reminder(&text));
    }

    #[test]
    fn table_a_long_output_keeps_its_end_and_names_the_file() {
        let long_out = format!("START{}END", "я".repeat(30_000));
        let long_err = format!("E{}LAST", "e".repeat(9_000));
        for (name, stdout, stderr, cut) in [
            ("long stdout", long_out.as_str(), "", false),
            ("long stderr", "ok", long_err.as_str(), false),
            ("both long", long_out.as_str(), long_err.as_str(), false),
            ("the host cut it", "ok", "", true),
        ] {
            let text = message(&Outcome { cut, ..outcome(stdout, stderr) });
            assert!(text.chars().count() <= LIMIT, "{name}: {}", text.chars().count());
            assert!(text.contains("The whole of it: ~/.cache/herder-run/k.out"), "{name}");
            assert!(!stdout.ends_with("END") || text.contains("END\n~~~"), "{name}: the end of stdout is kept");
            assert!(!stderr.ends_with("LAST") || text.contains("LAST\n~~~"), "{name}: the end of stderr is kept");
            assert!(!text.contains("START"), "{name}: the beginning is what goes");
        }
    }

    #[test]
    fn table_the_fence_is_longer_than_tildes_in_the_output() {
        for (stdout, expected) in [("plain", "~~~\n"), ("~~~ inside", "~~~~\n"), ("~~~~~", "~~~~~~\n")] {
            assert!(message(&outcome(stdout, "")).contains(&format!("exit 0\n{expected}")), "{stdout}");
        }
    }

    #[test]
    fn an_unknown_exit_says_why() {
        let text = message(&Outcome { exit: None, note: Some("The host did not answer."), ..outcome("", "") });
        assert!(text.starts_with("[Output of your block]\nexit unknown\nThe host did not answer.\n"), "{text}");
    }

    #[test]
    fn table_the_reminder_and_the_owners_text_are_told_apart() {
        for (text, output, block, reminder) in [
            (REMINDER, false, false, true),
            ("[Output of your block]\nexit 0", true, true, false),
            ("[Output of your block]\nGitHub checks for https://github.com/o/r/pull/1:\nall green", true, false, false),
            ("Привет", false, false, false),
        ] {
            assert_eq!((is_output(text), is_block_output(text), is_reminder(text)), (output, block, reminder), "{text}");
        }
    }
}
