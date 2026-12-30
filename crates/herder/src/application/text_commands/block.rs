//! The block of an answer that is run: the last fenced `run` block, and only when nothing but blank lines follows it.
//! A block in the middle of an answer, in a quote or left open is not one. Read from the raw markdown of the message.

/// The info string of the fence.
pub const TAG: &str = "run";

struct Fence<'a> {
    mark: u8,
    len: usize,
    info: &'a str,
}

/// The fence a line opens: three or more backticks or tildes after at most three spaces.
fn opening(line: &str) -> Option<Fence<'_>> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    let rest = &line[indent..];
    let mark = *rest.as_bytes().first().filter(|b| matches!(b, b'`' | b'~'))?;
    let len = rest.bytes().take_while(|b| *b == mark).count();
    let info = rest[len..].trim();
    (indent <= 3 && len >= 3 && !(mark == b'`' && info.contains('`'))).then_some(Fence { mark, len, info })
}

fn closes(line: &str, fence: &Fence<'_>) -> bool {
    let indent = line.len() - line.trim_start_matches(' ').len();
    let rest = &line[indent..];
    let len = rest.bytes().take_while(|b| *b == fence.mark).count();
    indent <= 3 && len >= fence.len && rest[len..].trim().is_empty()
}

/// The script of the block that ends the answer, or nothing.
pub fn final_block(markdown: &str) -> Option<&str> {
    let mut open: Option<(Fence<'_>, usize)> = None;
    let mut last: Option<(&str, &str, usize)> = None; // info, body, where the text after the block begins
    let mut at = 0;
    for line in markdown.split_inclusive('\n') {
        let end = at + line.len();
        let bare = line.trim_end_matches(['\n', '\r']);
        match &open {
            Some((fence, body)) if closes(bare, fence) => {
                last = Some((fence.info, &markdown[*body..at], end));
                open = None;
            }
            Some(_) => {}
            None => open = opening(bare).map(|fence| (fence, end)),
        }
        at = end;
    }
    let (info, body, after) = last.filter(|_| open.is_none())?;
    let script = body.trim_end_matches(['\n', '\r']);
    (info.split_whitespace().next() == Some(TAG) && markdown[after..].trim().is_empty() && !script.trim().is_empty())
        .then_some(script)
}

/// The final nonempty line, if it is plain text outside a Markdown fence.
pub(super) fn final_plain_line(markdown: &str) -> Option<&str> {
    let mut fence = None;
    let mut plain = None;
    for line in markdown.trim_end().lines() {
        plain = match &fence {
            Some(open) if closes(line, open) => {
                fence = None;
                None
            }
            Some(_) => None,
            None => {
                fence = opening(line);
                (fence.is_none() && !line.starts_with("    ") && !line.starts_with('\t')).then(|| line.trim())
            }
        };
    }
    plain
}

/// Whether the answer says the work is done: a line that begins with `DONE:`.
pub fn says_done(markdown: &str) -> bool {
    markdown.lines().any(|line| line.trim_start().trim_start_matches(['*', '_']).starts_with("DONE:"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_only_the_last_block_at_the_end_counts() {
        for (name, text, expected) in [
            ("one block at the end", "Смотрю.\n\n```run\nls -la\ngit status\n```\n", Some("ls -la\ngit status")),
            ("blank lines after it", "x\n```run\npwd\n```\n\n  \n", Some("pwd")),
            ("tildes and a longer fence", "x\n~~~~run\necho '```'\n~~~~", Some("echo '```'")),
            ("a fence inside a longer one", "x\n````run\ncat <<'E'\n```\nE\n````", Some("cat <<'E'\n```\nE")),
            ("info words after the tag", "x\n```run bash\nid\n```", Some("id")),
            ("the last of two", "```run\na\n```\nи\n```run\nb\n```", Some("b")),
            ("text after the block", "```run\nls\n```\nЖду вывода.", None),
            ("another block after it", "```run\nls\n```\n```bash\nls\n```", None),
            ("another tag", "x\n```bash\nls\n```", None),
            ("left open", "x\n```run\nls", None),
            ("open after a closed one", "```run\nls\n```\n```run\npwd", None),
            ("quoted", "> ```run\n> rm x\n> ```", None),
            ("indented four spaces is code", "    ```run\n    ls\n    ```", None),
            ("empty script", "```run\n\n```", None),
            ("no block", "DONE: всё готово", None),
            ("windows line ends", "x\r\n```run\r\nls\r\n```\r\n", Some("ls")),
        ] {
            assert_eq!(final_block(text), expected, "{name}");
        }
    }

    #[test]
    fn table_done_is_a_line_that_begins_with_it() {
        for (text, expected) in [("Готово.\nDONE: PR #1", true), ("**DONE:** тесты зелёные", true), ("not DONE: yet", false), ("done: x", false)] {
            assert_eq!(says_done(text), expected, "{text}");
        }
    }
}
