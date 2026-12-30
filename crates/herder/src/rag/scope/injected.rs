//! What a harness puts into a conversation by itself (instructions, context,
//! reminders, job notices) is not talk: the same text stands in every session
//! and would win every question about its subject. Pure.

/// The tags a harness wraps its own text in. A wrapper that carries a person's
/// words, like `<wake>`, is not one of them.
const BLOCKS: [&str; 7] = [
    "system-reminder",
    "system-note",
    "environment_context",
    "user_instructions",
    "INSTRUCTIONS",
    "session-context",
    "task-notification",
];
/// The line Codex puts above an instructions block.
const AGENTS_HEADING: &str = "# AGENTS.md instructions";

/// The message without the harness's own blocks. A block that is not closed
/// stays: better to index too much than to lose what a person wrote.
pub(super) fn own_talk(text: &str) -> String {
    let mut talk = text.to_owned();
    for tag in BLOCKS {
        let (open, close) = (format!("<{tag}"), format!("</{tag}"));
        let mut from = 0;
        while let Some(start) = talk[from..].find(&open).map(|at| from + at) {
            from = start + open.len();
            // `<system-note>` or `<session-context nonce="…">`, not `<system-notes>`.
            if !talk[from..].starts_with(|c: char| c == '>' || c.is_whitespace()) {
                continue;
            }
            let Some(end) = talk[from..].find(&close).map(|at| from + at) else {
                break;
            };
            let Some(after) = talk[end..].find('>').map(|at| end + at + 1) else {
                break;
            };
            talk.replace_range(start..after, "");
            from = start;
        }
    }
    let talk: Vec<&str> = talk
        .lines()
        .filter(|line| !line.starts_with(AGENTS_HEADING))
        .collect();
    talk.join("\n").trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::own_talk;

    #[test]
    fn an_instructions_block_and_reminders_are_not_talk() {
        let codex = "# AGENTS.md instructions for /home/x\n\n<INSTRUCTIONS>\nRestart servers like this.\n</INSTRUCTIONS>\n<environment_context>\n<cwd>/home/x</cwd>\n</environment_context>";
        assert_eq!(own_talk(codex), "");
        let claude = "<system-reminder>\nrules\n</system-reminder>Почини сервер<system-reminder>more</system-reminder>";
        assert_eq!(own_talk(claude), "Почини сервер");
        assert_eq!(
            own_talk("<session-context nonce=\"1\">a</session-context nonce=\"1\">go"),
            "go"
        );
    }

    #[test]
    fn a_person_s_words_inside_a_wrapper_stay() {
        let wake = "<wake reason=\"mention\">\n<message from=\"human\">Настройка хранится в файле</message>\n<system-note>internal</system-note>\n</wake>";
        let talk = own_talk(wake);
        assert!(talk.contains("Настройка хранится в файле") && !talk.contains("internal"));
    }

    #[test]
    fn an_unclosed_or_look_alike_tag_is_kept() {
        assert_eq!(
            own_talk("why does <system-reminder show up"),
            "why does <system-reminder show up"
        );
        assert_eq!(
            own_talk("<system-notes>mine</system-notes>"),
            "<system-notes>mine</system-notes>"
        );
    }
}
