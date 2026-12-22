//! The text of a reply as the conversation data carries it. ChatGPT wraps a reply that looks like data (a JSON
//! verdict, say) in `<escape>…</escape>` in the conversation, while the page shows it plain. The wrapper is not part
//! of the reply: a reader that takes the text as it is (the leader's strict JSON verdict) would never see the
//! `{` it starts with. Live 22.12 (pro100, a chat asked for the leader's verdict).
use super::Role;

const OPEN: &str = "<escape>";
const CLOSE: &str = "</escape>";

/// Pure: the text of one message, without the `<escape>` wrapper when the whole reply of the assistant is wrapped in
/// exactly one. A user's text, a wrapper that is not the whole text, or tags that do not pair are left as they are.
pub(super) fn unwrap_escape(role: &Role, text: String) -> String {
    if !matches!(role, Role::Assistant) {
        return text;
    }
    strip_escape(&text).map_or(text.clone(), str::to_owned)
}

/// Pure: the inside of a text that is wholly one `<escape>` wrapper (trimmed), else `None`.
pub(super) fn strip_escape(text: &str) -> Option<&str> {
    let inner = text.trim().strip_prefix(OPEN)?.strip_suffix(CLOSE)?;
    (!inner.contains(OPEN) && !inner.contains(CLOSE)).then(|| inner.trim())
}

/// Pure: the text without a code fence that encloses all of it (```json … ```), the way a reply with a block of
/// code shows its payload. Text that is not wholly one fence is returned as it is.
pub(super) fn strip_code_fence(text: &str) -> &str {
    let trimmed = text.trim();
    let Some(rest) = trimmed.strip_prefix("```").and_then(|rest| rest.strip_suffix("```")) else { return text };
    let Some((language, body)) = rest.split_once('\n') else { return text };
    let plain = language.trim().chars().all(|c| c.is_ascii_alphanumeric());
    if plain && !body.contains("```") { body.trim() } else { text }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_only_a_whole_reply_in_one_wrapper_is_unwrapped() {
        // The reply of the live chat, as the conversation data carried it.
        let live = r#"<escape>{"verdict":"continue","next_prompt":"Выполни только шаг 2: назови три реки. Не переходи к шагу 3.","reason":null}</escape>"#;
        let verdict = r#"{"verdict":"continue","next_prompt":"Выполни только шаг 2: назови три реки. Не переходи к шагу 3.","reason":null}"#;
        for (role, text, expected) in [
            (Role::Assistant, live, verdict),
            (Role::Assistant, "<escape>\n  {\"a\":1}\n</escape>", "{\"a\":1}"),
            (Role::Assistant, "plain answer", "plain answer"),
            (Role::Assistant, "see <escape>x</escape> here", "see <escape>x</escape> here"),
            (Role::Assistant, "<escape>one</escape><escape>two</escape>", "<escape>one</escape><escape>two</escape>"),
            (Role::Assistant, "<escape>no close", "<escape>no close"),
            (Role::User, "<escape>the user wrote this</escape>", "<escape>the user wrote this</escape>"),
        ] {
            assert_eq!(unwrap_escape(&role, text.to_owned()), expected, "{text}");
        }
    }

    #[test]
    fn table_a_fence_around_the_whole_text_is_dropped() {
        for (text, expected) in [
            ("```json\n{\"a\":1}\n```", "{\"a\":1}"),
            ("  ```\n{\"a\":1}\n```  ", "{\"a\":1}"),
            ("```json\n{\"a\":1}\n``` and more", "```json\n{\"a\":1}\n``` and more"),
            ("text ```json\n{}\n```", "text ```json\n{}\n```"),
            ("```json\n{}\n```\n```json\n{}\n```", "```json\n{}\n```\n```json\n{}\n```"),
            ("```{\"a\":1}```", "```{\"a\":1}```"),
        ] {
            assert_eq!(strip_code_fence(text), expected, "{text}");
        }
    }

    /// Live 22.12: what is inside the wrapper is not HTML-escaped (`<`, `&`, `>` raw; the JSON's own `\\"` escapes stay), so
    /// the inside is taken as it is.
    #[test]
    fn the_inside_of_the_wrapper_is_not_decoded() {
        use crate::adapters::chatgpt::autopilot_review::{Verdict, parse_verdict};
        let live = r#"<escape>{"verdict":"blocked","next_prompt":null,"reason":"Нужно проверить a < b && c > d, строку \"x\" и путь C:\\tmp"}</escape>"#;
        let verdict = parse_verdict(&unwrap_escape(&Role::Assistant, live.to_owned()));
        assert_eq!(verdict, Ok(Verdict::Blocked(r#"Нужно проверить a < b && c > d, строку "x" и путь C:\tmp"#.into())));
    }

    /// The leader's three verdicts as the conversation data carries them (wrapped), and as a block of code.
    #[test]
    fn every_live_form_of_a_leader_verdict_reaches_the_review() {
        use crate::adapters::chatgpt::autopilot_review::{Verdict, parse_verdict};
        let done = r#"{"verdict":"done","next_prompt":null,"reason":null}"#;
        let go = r#"{"verdict":"continue","next_prompt":"Выполни шаг 2","reason":null}"#;
        let stop = r#"{"verdict":"blocked","next_prompt":null,"reason":"Нужен доступ"}"#;
        for (json, expected) in [
            (done, Verdict::Done),
            (go, Verdict::Continue("Выполни шаг 2".into())),
            (stop, Verdict::Blocked("Нужен доступ".into())),
        ] {
            let wrapped = format!("<escape>{json}</escape>");
            let fenced = format!("```json\n{json}\n```");
            // The review reads the wrapped text itself (a runner that predates the unwrap still sends it) ...
            assert_eq!(parse_verdict(&wrapped), Ok(expected.clone()), "review of wrapped {json}");
            // ... and the unwrapped text is the same verdict.
            assert_eq!(parse_verdict(&unwrap_escape(&Role::Assistant, wrapped)), Ok(expected.clone()), "unwrapped {json}");
            assert_eq!(parse_verdict(&fenced), Ok(expected.clone()), "fenced {json}");
            assert_eq!(parse_verdict(&format!("<escape>{fenced}</escape>")), Ok(expected.clone()), "review of wrapped fence {json}");
            assert_eq!(parse_verdict(&unwrap_escape(&Role::Assistant, format!("<escape>{fenced}</escape>"))), Ok(expected), "wrapped fence {json}");
        }
    }
}
