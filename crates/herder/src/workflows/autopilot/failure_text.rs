//! Pure text for a failed chat read, shown in the sweep warnings that ops reads. The detail comes
//! from the bridge, so it is sanitized and capped before it reaches a warning.
use crate::adapters::chatgpt::passive::PassiveError;

const MAX_DETAIL: usize = 160;

/// Pure: the error kind with its sanitized detail, e.g. `Transport: browser_chat_unreachable`.
/// Without a detail, or when the sanitized detail is empty, only the kind is shown.
pub fn describe(error: &PassiveError, detail: Option<&str>) -> String {
    let kind = match error {
        PassiveError::Transport => "Transport".to_owned(),
        PassiveError::NoData => "the page has not loaded the chat".to_owned(),
        PassiveError::Duplicate => "Duplicate".to_owned(),
        PassiveError::AccountChanged => "AccountChanged".to_owned(),
        PassiveError::RateLimited(None) => "RateLimited".to_owned(),
        PassiveError::RateLimited(Some(retry_after_ms)) => cooldown_text(*retry_after_ms),
    };
    match detail.map(sanitize).filter(|text| !text.is_empty()) {
        Some(text) => format!("{kind}: {text}"),
        None => kind,
    }
}

/// Pure: the reason of a read the owner refused for its cooldown.
pub fn cooldown_text(retry_after_ms: u64) -> String {
    format!("cooldown, retry after {} s", retry_seconds(retry_after_ms))
}

/// Pure: a retry in whole seconds, rounded up.
pub fn retry_seconds(retry_after_ms: u64) -> u64 {
    retry_after_ms.div_ceil(1000)
}

/// Pure: the reason of a failed read as one short line for the stored pace: `describe`, capped to
/// the same length as the detail.
pub fn reason(error: &PassiveError, detail: Option<&str>) -> String {
    cap(&describe(error, detail))
}

/// Pure: one line of bridge text without secrets. Runs of whitespace become one space. A secret-like
/// key (`token=`, `password:`, `authorization:`, `bearer`) keeps its name and loses its value. A
/// value that follows its key in the next word (`token= x`, `token = x`) is replaced too. A `:`-style
/// key or `bearer` drops the rest of the line. A URL keeps scheme, host and path but loses userinfo
/// and query. An absolute or home path, quoted or after a `key=`/`key:` prefix, becomes `<path>`.
/// The result is capped.
pub fn sanitize(raw: &str) -> String {
    let tokens: Vec<&str> = raw.split_whitespace().collect();
    cap(&redact_words(&tokens).join(" "))
}

/// What one input word contributes to the sanitized line.
enum Step {
    /// Output words, and how many following input words this step consumes.
    Next { words: Vec<String>, skip: usize },
    /// Output words, after which the rest of the line is dropped.
    Stop(Vec<String>),
}

/// Pure: the output words of a token list, read left to right.
fn redact_words(tokens: &[&str]) -> Vec<String> {
    let mut words = Vec::new();
    let mut rest = tokens;
    while let Some((token, after)) = rest.split_first() {
        match redact_step(token, after) {
            Step::Next { words: emitted, skip } => {
                words.extend(emitted);
                rest = after.get(skip..).unwrap_or_default();
            }
            Step::Stop(emitted) => {
                words.extend(emitted);
                break;
            }
        }
    }
    words
}

/// Pure: the contribution of one word, given the words after it.
fn redact_step(token: &str, after: &[&str]) -> Step {
    if let Some((key, value)) = token.split_once('=').filter(|(key, _)| is_secret_pair_key(key)) {
        if key.to_ascii_lowercase().ends_with("authorization") {
            // A scheme and its value: `Authorization=Basic x`, `Authorization=Digest a, b`.
            return Step::Stop(vec![format!("{key}=<redacted>")]);
        }
        // `key=` with its value in the next word: that word is the value and is dropped.
        let skip = usize::from(value.is_empty() && !after.is_empty());
        return Step::Next { words: vec![format!("{key}=<redacted>")], skip };
    }
    if let Some((key, _)) = token.split_once(':').filter(|(key, value)| is_secret_key(key) && !value.is_empty() && !value.starts_with("//")) {
        return Step::Stop(vec![format!("{key}:<redacted>")]);
    }
    if token.eq_ignore_ascii_case("bearer") || (token.ends_with(':') && is_secret_key(token)) {
        return Step::Stop(vec![token.to_owned(), "<redacted>".into()]);
    }
    if let Some(step) = secret_separator(token, after) {
        return step;
    }
    Step::Next { words: vec![redact_location(token)], skip: 0 }
}

/// Pure: a secret key written as its own word, followed by a separator word (`token = x`), or a
/// separator glued to the value (`token =x`). None when the word is not such a key.
fn secret_separator(token: &str, after: &[&str]) -> Option<Step> {
    let separator = after.first().filter(|word| word.starts_with(['=', ':']))?;
    if !is_secret_key(token) {
        return None;
    }
    let (mark, glued) = separator.split_at(1);
    let key = redact_location(token);
    Some(match (mark, glued.is_empty()) {
        ("=", true) => Step::Next {
            words: vec![key, "=".into(), "<redacted>".into()],
            skip: 1 + usize::from(after.len() > 1),
        },
        ("=", false) => Step::Next { words: vec![key, "=<redacted>".into()], skip: 1 },
        (_, true) => Step::Stop(vec![key, ":".into(), "<redacted>".into()]),
        (_, false) => Step::Stop(vec![key, ":<redacted>".into()]),
    })
}

fn is_secret_pair_key(key: &str) -> bool {
    !key.contains("://") && is_secret_key(key)
}

fn is_secret_key(text: &str) -> bool {
    let lowered = text.to_ascii_lowercase();
    ["token", "secret", "password", "passwd", "authorization", "cookie", "bearer", "api_key", "apikey", "credential"]
        .iter()
        .any(|word| lowered.contains(word))
}

/// Pure: a URL without userinfo and query, an absolute or home path as `<path>`, anything else as is.
/// Quotes around the word are not part of the path, and a `key=` or `key:` prefix in front of a
/// path is hidden with it.
fn redact_location(token: &str) -> String {
    let unquoted = token.trim_matches(is_quote);
    if let Some((scheme, rest)) = unquoted.split_once("://") {
        if scheme.eq_ignore_ascii_case("file") {
            return "<path>".into();
        }
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = rest[..end].rsplit('@').next().unwrap_or_default();
        let path = rest[end..].split(['?', '#']).next().unwrap_or_default();
        return format!("{scheme}://{authority}{path}");
    }
    let value = unquoted.split_once(['=', ':']).map_or(unquoted, |(_, value)| value.trim_matches(is_quote));
    if is_path(unquoted) || is_path(value) {
        return "<path>".into();
    }
    token.to_owned()
}

/// Marks around a word that are not part of a path: quotes, brackets, the punctuation of a sentence.
fn is_quote(c: char) -> bool {
    matches!(c, '\'' | '"' | '`' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | ',' | ';' | '.')
}

/// Pure: an absolute or home path, a Windows one (`C:\x`, `C:/x`, `\\host\x`) included.
fn is_path(text: &str) -> bool {
    let drive = matches!(text.as_bytes(), [letter, b':', b'\\' | b'/', ..] if letter.is_ascii_alphabetic());
    drive || text.starts_with('/') || text.starts_with("~/") || text.starts_with("\\\\")
}

fn cap(text: &str) -> String {
    if text.chars().count() <= MAX_DETAIL {
        return text.to_owned();
    }
    let kept: String = text.chars().take(MAX_DETAIL).collect();
    format!("{kept}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autopilot_failure_text_describe_names_each_error_kind_with_its_detail() {
        let cases: Vec<(PassiveError, Option<&str>, &str)> = vec![
            (PassiveError::Transport, None, "Transport"),
            (PassiveError::NoData, Some("InvalidResponse"), "the page has not loaded the chat: InvalidResponse"),
            (PassiveError::Transport, Some(""), "Transport"),
            (PassiveError::Transport, Some("   "), "Transport"),
            (PassiveError::Transport, Some("browser_chat_unreachable"), "Transport: browser_chat_unreachable"),
            (PassiveError::Transport, Some("token=abc123 failed"), "Transport: token=<redacted> failed"),
            (PassiveError::Duplicate, None, "Duplicate"),
            (PassiveError::Duplicate, Some("two tabs"), "Duplicate: two tabs"),
            (PassiveError::AccountChanged, None, "AccountChanged"),
            (PassiveError::AccountChanged, Some("account pin differs"), "AccountChanged: account pin differs"),
            (PassiveError::RateLimited(None), None, "RateLimited"),
            (PassiveError::RateLimited(None), Some("browser_chat_tool_error"), "RateLimited: browser_chat_tool_error"),
            (PassiveError::RateLimited(Some(240_000)), None, "cooldown, retry after 240 s"),
            (PassiveError::RateLimited(Some(240_001)), None, "cooldown, retry after 241 s"),
            (PassiveError::RateLimited(Some(0)), None, "cooldown, retry after 0 s"),
            (PassiveError::RateLimited(Some(240_000)), Some("owner_read_cooling_down"), "cooldown, retry after 240 s: owner_read_cooling_down"),
        ];
        for (error, detail, expected) in cases {
            assert_eq!(describe(&error, detail), expected, "error={error:?} detail={detail:?}");
        }
    }

    #[test]
    fn autopilot_failure_text_sanitize_removes_secrets_and_paths() {
        let cases: Vec<(&str, &str)> = vec![
            ("", ""),
            ("a\n  b\t\tc", "a b c"),
            ("browser_chat_unreachable", "browser_chat_unreachable"),
            ("password: hunter2 extra words", "password: <redacted>"),
            ("Authorization: Bearer abc.def", "Authorization: <redacted>"),
            ("bearer abc.def", "bearer <redacted>"),
            ("cookie=sid123 next", "cookie=<redacted> next"),
            ("api_key=k1", "api_key=<redacted>"),
            ("connect https://user:pw@127.0.0.1:9222/devtools/browser/x?token=abc refused", "connect https://127.0.0.1:9222/devtools/browser/x refused"),
            ("open /home/u/.config/bezbrowser.json now", "open <path> now"),
            ("~/secrets/token.json", "<path>"),
        ];
        for (raw, expected) in cases {
            assert_eq!(sanitize(raw), expected, "raw={raw:?}");
        }
    }

    #[test]
    fn autopilot_failure_text_sanitize_redacts_secrets_whatever_the_spacing_around_the_separator() {
        let cases: Vec<(&str, &str)> = vec![
            ("password:hunter2", "password:<redacted>"),
            ("password:hunter2 extra words", "password:<redacted>"),
            ("Authorization:Bearer abc.def", "Authorization:<redacted>"),
            ("password: hunter2 extra words", "password: <redacted>"),
            ("token=abc123 failed", "token=<redacted> failed"),
            ("token= hunter2", "token=<redacted>"),
            ("token= hunter2 failed", "token=<redacted> failed"),
            ("token = hunter2", "token = <redacted>"),
            ("token = hunter2 failed", "token = <redacted> failed"),
            ("token =hunter2", "token =<redacted>"),
            ("token : hunter2 extra", "token : <redacted>"),
            ("invalid token expired", "invalid token expired"),
        ];
        for (raw, expected) in cases {
            assert_eq!(sanitize(raw), expected, "raw={raw:?}");
        }
    }

    #[test]
    fn autopilot_failure_text_sanitize_hides_quoted_and_prefixed_paths() {
        let cases: Vec<(&str, &str)> = vec![
            ("open '/home/alice/private.json'", "open <path>"),
            ("open \"/home/alice/private.json\"", "open <path>"),
            ("'~/private.json'", "<path>"),
            ("path=/home/alice/private.json", "<path>"),
            ("path='/home/alice/private.json'", "<path>"),
            ("file:/home/alice/private.json", "<path>"),
            ("file:///home/alice/private.json", "<path>"),
            ("path=relative/private.json", "path=relative/private.json"),
            ("'relative/private.json'", "'relative/private.json'"),
        ];
        for (raw, expected) in cases {
            assert_eq!(sanitize(raw), expected, "raw={raw:?}");
        }
    }

    #[test]
    fn autopilot_failure_text_reason_is_the_described_failure_capped_to_one_short_line() {
        assert_eq!(reason(&PassiveError::Transport, Some("read timed out after 60 s")), "Transport: read timed out after 60 s");
        assert_eq!(reason(&PassiveError::RateLimited(None), None), "RateLimited");
        let long = reason(&PassiveError::Transport, Some(&"b".repeat(400)));
        assert_eq!(long.chars().count(), MAX_DETAIL + 1);
        assert!(long.starts_with("Transport: bbb") && long.ends_with('…'), "{long}");
    }

    #[test]
    fn autopilot_failure_text_sanitize_caps_long_text() {
        let long = "a".repeat(400);
        let capped = sanitize(&long);
        assert_eq!(capped.chars().count(), MAX_DETAIL + 1);
        assert!(capped.ends_with('…'));
        assert_eq!(sanitize(&"b".repeat(MAX_DETAIL)).chars().count(), MAX_DETAIL);
    }
}
