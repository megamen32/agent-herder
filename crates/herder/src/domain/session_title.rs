//! Pure rule for the title a session shows in listings.
//! A provider's generic page title, a bare native id or an empty string never names a chat:
//! the real conversation title wins, then the first user message, then a short id tail.

/// The longest title taken from a first message, in characters, before it is cut on a word.
pub const TITLE_CHARS: usize = 60;

const GENERIC: [&str; 8] = [
    "herder",
    "chatgpt",
    "new chat",
    "untitled",
    "новый чат",
    "новый чат chatgpt",
    "новый чат deepseek",
    "новый чат z.ai",
];

pub fn session_title(
    native_title: Option<&str>,
    first_user_text: Option<&str>,
    id: &str,
) -> String {
    native_title
        .and_then(|text| meaningful(&squash(text), id))
        .or_else(|| {
            first_user_text
                .and_then(|text| meaningful(&cut_on_word(&squash(text), TITLE_CHARS), id))
        })
        .unwrap_or_else(|| fallback(id))
}

fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn meaningful(text: &str, id: &str) -> Option<String> {
    let lower = text.to_lowercase();
    let id_like = text == id
        || lower.contains("::")
        || lower.contains("%3a")
        || lower.starts_with("session:")
        || (!text.contains(' ')
            && text.len() >= 16
            && text
                .chars()
                .all(|c| c.is_ascii_hexdigit() || matches!(c, '-' | ':' | '%')));
    (!text.is_empty() && !id_like && !GENERIC.contains(&lower.as_str())).then(|| text.to_owned())
}

fn cut_on_word(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let head: String = text.chars().take(max).collect();
    let boundary = text.chars().nth(max).is_some_and(char::is_whitespace);
    let kept = match head.rfind(' ') {
        Some(at) if !boundary => head[..at].trim_end().to_owned(),
        _ => head.trim_end().to_owned(),
    };
    format!("{kept}…")
}

fn fallback(id: &str) -> String {
    let tail = id.rsplit("::").next().unwrap_or(id);
    let short: Vec<char> = tail.chars().filter(char::is_ascii_alphanumeric).collect();
    let last: String = short[short.len().saturating_sub(8)..].iter().collect();
    if last.is_empty() {
        "Чат".to_owned()
    } else {
        format!("Чат {last}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_table() {
        let long = "Сравни три варианта миграции базы данных на новый кластер и опиши риски отката для команды эксплуатации";
        let cut = session_title(None, Some(long), "chatgpt::x");
        let cases: &[(Option<&str>, Option<&str>, &str, &str)] = &[
            // The real conversation title wins over the first message.
            (
                Some("Релиз 1.4"),
                Some("другой текст"),
                "chatgpt::6b20",
                "Релиз 1.4",
            ),
            // Generic page titles and empty values fall through to the first message.
            (
                Some("Herder"),
                Some("Проверка связи"),
                "chatgpt::6b20",
                "Проверка связи",
            ),
            (
                Some("ChatGPT"),
                Some("Проверка связи"),
                "chatgpt::6b20",
                "Проверка связи",
            ),
            (
                Some("  "),
                Some("Проверка связи"),
                "chatgpt::6b20",
                "Проверка связи",
            ),
            (
                Some(""),
                Some("Проверка связи"),
                "chatgpt::6b20",
                "Проверка связи",
            ),
            (
                Some("Новый чат ChatGPT"),
                Some("Проверка связи"),
                "chatgpt::6b20",
                "Проверка связи",
            ),
            // A raw id is never a title, neither native nor as the first message.
            (
                Some("chatgpt::6b2043af-ed50-83eb"),
                Some("Проверка связи"),
                "chatgpt::6b20",
                "Проверка связи",
            ),
            (
                Some("6b2043af-ed50-83eb-a252-52a47172dae7"),
                None,
                "chatgpt::6b2043af-ed50-83eb-a252-52a47172dae7",
                "Чат 7172dae7",
            ),
            (
                Some("chatgpt::draft%3A06a3b2b0"),
                None,
                "chatgpt::draft%3A06a3b2b0",
                "Чат 06a3b2b0",
            ),
            // Newlines and repeated spaces collapse to single spaces.
            (
                None,
                Some("Привет\n\n  мир\tделай   это"),
                "chatgpt::x",
                "Привет мир делай это",
            ),
            // Generic first messages do not name the chat either.
            (None, Some("Herder"), "chatgpt::6b20", "Чат 6b20"),
            (None, Some("   "), "chatgpt::6b20", "Чат 6b20"),
            (None, None, "chatgpt::6b2043af", "Чат 6b2043af"),
            (None, None, "", "Чат"),
            (None, Some("chatgpt::6b20"), "chatgpt::6b20", "Чат 6b20"),
        ];
        for (native, first, id, expected) in cases {
            assert_eq!(
                session_title(*native, *first, id),
                *expected,
                "native={native:?} first={first:?} id={id}"
            );
        }
        assert!(cut.chars().count() <= TITLE_CHARS + 1, "{cut}");
        assert!(cut.ends_with('…'), "{cut}");
        assert!(long.starts_with(cut.trim_end_matches('…')), "{cut}");
        assert!(!cut.trim_end_matches('…').ends_with(' '), "{cut}");
        let word_cut = cut.trim_end_matches('…');
        assert!(
            long[word_cut.len()..].starts_with(' '),
            "cut must fall on a word boundary: {cut}"
        );
    }

    #[test]
    fn first_message_is_cut_on_a_word_within_the_limit() {
        for (text, expected) in [
            ("коротко", "коротко"),
            ("один два три", "один два три"),
            (
                "abcdefghij".repeat(8).as_str(),
                "abcdefghijabcdefghijabcdefghijabcdefghijabcdefghijabcdefghij…",
            ),
        ] {
            assert_eq!(
                session_title(None, Some(text), "chatgpt::x"),
                expected,
                "{text}"
            );
        }
    }
}
