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
    if text.starts_with("Mail in herder (пастух), topic ")
        || text.starts_with("Mail in herder, topic ")
    {
        return String::new();
    }
    if let Some(claude) = tagged_owner_text(text) { return claude; }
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


/// Extract only explicitly attributed person text from Claude transcript markup.
/// A present attribution wrapper makes the surrounding row untrusted by default.
fn tagged_owner_text(text: &str) -> Option<String> {
    let has_attribution = text.contains("<message ") || text.contains("<cited ");
    if !has_attribution { return None; }
    let mut found = Vec::new();
    for (tag, attribute) in [("message", "from=\"human\""), ("cited", "author=\"user\"")] {
        let open_prefix = format!("<{tag} ");
        let close = format!("</{tag}>");
        let mut rest = text;
        while let Some(start) = rest.find(&open_prefix) {
            let after = &rest[start + open_prefix.len()..];
            let Some(end_open) = after.find('>') else { break };
            let attrs = &after[..end_open];
            if attrs.split_whitespace().any(|part| part.trim_matches('"') == attribute) {
                let body = &after[end_open + 1..];
                let Some(end) = body.find(&close) else { break };
                let content = body[..end].trim();
                if !content.is_empty() { found.push(content); }
                rest = &body[end + close.len()..];
            } else {
                rest = after;
            }
        }
    }
    Some(found.join("\n"))
}
