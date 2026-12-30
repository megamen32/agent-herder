//! What a harness puts into a conversation by itself (instructions, context,
//! reminders, job notices) is not talk: the same text stands in every session
//! and would win every question about its subject. Pure.

/// The tags a harness wraps its own text in. A wrapper that carries a person's
/// words, like `<wake>`, is not one of them.
const BLOCKS: [&str; 6] = [
    "system-reminder",
    "system-note",
    "environment_context",
    "user_instructions",
    "session-context",
    "task-notification",
];
/// The line Codex puts above an instructions block. `<INSTRUCTIONS>` is a name
/// people write too, so only the block under this line is the harness's.
const AGENTS_HEADING: &str = "# AGENTS.md instructions";

/// The message without the harness's own blocks. A block that is not closed
/// stays: better to index too much than to lose what a person wrote.
pub(super) fn own_talk(text: &str) -> String {
    let mut talk = without_agents_block(text);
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
    talk.trim().to_owned()
}

/// The text without the heading and the block right under it.
fn without_agents_block(text: &str) -> String {
    let heading = text
        .starts_with(AGENTS_HEADING)
        .then_some(0)
        .or_else(|| text.find(&format!("\n{AGENTS_HEADING}")).map(|at| at + 1));
    let Some(start) = heading else {
        return text.to_owned();
    };
    let under = text[start..].find('\n').map_or(text.len(), |at| start + at);
    let block = text[under..].trim_start();
    match block
        .starts_with("<INSTRUCTIONS>")
        .then(|| block.find("</INSTRUCTIONS>"))
        .flatten()
    {
        Some(end) => format!(
            "{}{}",
            &text[..start],
            &block[end + "</INSTRUCTIONS>".len()..]
        ),
        None => text.to_owned(),
    }
}

/// Owner text in Claude exports is explicitly attributed. Mail/coordination
/// envelopes are user-role rows too, but are not the owner's utterance.
fn starts_with_envelope(text: &str, marker: &str) -> bool {
    let Some(rest) = text.trim_start().strip_prefix(marker) else {
        return false;
    };
    rest.is_empty()
        || rest
            .chars()
            .next()
            .is_some_and(|ch| ch.is_whitespace() || !ch.is_alphanumeric())
}

pub(super) fn owner_request_talk(text: &str) -> String {
    if starts_with_envelope(text, "Mail in herder (пастух), topic ")
        || starts_with_envelope(text, "Coordinator relay:")
    {
        return String::new();
    }
    let mut picked = Vec::new();
    for (tag, attr) in [("message", "from=\"human\""), ("cited", "author=\"user\"")] {
        let open = format!("<{tag} {attr}>");
        let close = format!("</{tag}>");
        let mut rest = text;
        while let Some(start) = rest.find(&open) {
            let body = &rest[start + open.len()..];
            let Some(end) = body.find(&close) else { break };
            picked.push(body[..end].to_owned());
            rest = &body[end + close.len()..];
        }
    }
    if picked.is_empty() {
        own_talk(text)
    } else {
        picked.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::{own_talk, owner_request_talk};

    #[test]
    fn only_explicit_owner_attribution_and_no_coordination_envelopes() {
        assert_eq!(
            owner_request_talk("<message from=\"human\">owner words</message>"),
            "owner words"
        );
        assert_eq!(
            owner_request_talk("<cited author=\"user\">quoted owner words</cited>"),
            "quoted owner words"
        );
        for (label, text, expected) in [
            ("mail_plain", "Mail in herder (пастух), topic x", ""),
            ("mail_indented", "\n\tMail in herder (пастух), topic x", ""),
            (
                "mail_lowercase_is_owner_text",
                "mail in herder (пастух), owner said x",
                "mail in herder (пастух), owner said x",
            ),
            (
                "mail_mentioned_inside_owner_text",
                "owner said Mail in herder (пастух) was useful",
                "owner said Mail in herder (пастух) was useful",
            ),
            (
                "mail_marker_word_boundary",
                "Mail in herder (пастух)ology, owner said x",
                "Mail in herder (пастух)ology, owner said x",
            ),
            (
                "mail_marker_wrong_suffix",
                "Mail in herder (пастух), owner said x",
                "Mail in herder (пастух), owner said x",
            ),
        ] {
            assert_eq!(owner_request_talk(text), expected, "{label}");
        }
        for (label, text, expected) in [
            ("plain", "Coordinator relay: owner said x", ""),
            ("newline", "\n  Coordinator relay: owner said x", ""),
            ("tab", "\tCoordinator relay: owner said x", ""),
            ("nbsp", "\u{00a0}Coordinator relay: owner said x", ""),
            ("unicode_punctuation", "Coordinator relay:— owner said x", ""),
            ("lookalike_word", "Coordinator relay:ish owner said x", "Coordinator relay:ish owner said x"),
            (
                "case-sensitive",
                "coordinator relay: owner said x",
                "coordinator relay: owner said x",
            ),
        ] {
            assert_eq!(owner_request_talk(text), expected, "{label}");
        }
    }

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
    fn instructions_markup_a_person_wrote_is_kept() {
        let asked = "What does this config mean?\n<INSTRUCTIONS>\nuse port 80\n</INSTRUCTIONS>";
        assert_eq!(own_talk(asked), asked);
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
