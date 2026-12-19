//! Pure text for a failed chat read, shown in the sweep warnings that ops reads. The detail comes
//! from the bridge, so it is sanitized and capped before it reaches a warning.
use crate::adapters::chatgpt::passive::PassiveError;

const MAX_DETAIL: usize = 160;

/// Pure: the error kind with its sanitized detail, e.g. `Transport: browser_chat_unreachable`.
/// Without a detail, or when the sanitized detail is empty, only the kind is shown.
pub fn describe(error: &PassiveError, detail: Option<&str>) -> String {
    let kind = match error {
        PassiveError::Transport => "Transport",
        PassiveError::Duplicate => "Duplicate",
        PassiveError::AccountChanged => "AccountChanged",
        PassiveError::RateLimited => "RateLimited",
    };
    match detail.map(sanitize).filter(|text| !text.is_empty()) {
        Some(text) => format!("{kind}: {text}"),
        None => kind.to_owned(),
    }
}

/// Pure: one line of bridge text without secrets. Runs of whitespace become one space. A secret-like
/// key (`token=`, `password:`, `authorization:`, `bearer`) keeps its name and loses its value, and
/// the rest of the line after a `:`-style key or `bearer` is dropped. A URL keeps scheme, host and
/// path but loses userinfo and query. An absolute or home path becomes `<path>`. The result is capped.
pub fn sanitize(raw: &str) -> String {
    let mut words: Vec<String> = Vec::new();
    for token in raw.split_whitespace() {
        let lowered = token.to_ascii_lowercase();
        let secret_pair = token.split_once('=').filter(|(key, _)| !key.contains("://") && is_secret_key(key));
        if let Some((key, _)) = secret_pair {
            words.push(format!("{key}=<redacted>"));
        } else if lowered == "bearer" || (token.ends_with(':') && is_secret_key(token)) {
            // A value after a secret key may span several words; none of them is shown.
            words.push(token.to_owned());
            words.push("<redacted>".into());
            break;
        } else {
            words.push(redact_location(token));
        }
    }
    cap(&words.join(" "))
}

fn is_secret_key(text: &str) -> bool {
    let lowered = text.to_ascii_lowercase();
    ["token", "secret", "password", "passwd", "authorization", "cookie", "bearer", "api_key", "apikey"]
        .iter()
        .any(|word| lowered.contains(word))
}

/// Pure: a URL without userinfo and query, an absolute or home path as `<path>`, anything else as is.
fn redact_location(token: &str) -> String {
    if let Some((scheme, rest)) = token.split_once("://") {
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = rest[..end].rsplit('@').next().unwrap_or_default();
        let path = rest[end..].split(['?', '#']).next().unwrap_or_default();
        return format!("{scheme}://{authority}{path}");
    }
    if token.starts_with('/') || token.starts_with("~/") {
        return "<path>".into();
    }
    token.to_owned()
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
            (PassiveError::Transport, Some(""), "Transport"),
            (PassiveError::Transport, Some("   "), "Transport"),
            (PassiveError::Transport, Some("browser_chat_unreachable"), "Transport: browser_chat_unreachable"),
            (PassiveError::Transport, Some("token=abc123 failed"), "Transport: token=<redacted> failed"),
            (PassiveError::Duplicate, None, "Duplicate"),
            (PassiveError::Duplicate, Some("two tabs"), "Duplicate: two tabs"),
            (PassiveError::AccountChanged, None, "AccountChanged"),
            (PassiveError::AccountChanged, Some("account pin differs"), "AccountChanged: account pin differs"),
            (PassiveError::RateLimited, None, "RateLimited"),
            (PassiveError::RateLimited, Some("browser_chat_tool_error"), "RateLimited: browser_chat_tool_error"),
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
    fn autopilot_failure_text_sanitize_caps_long_text() {
        let long = "a".repeat(400);
        let capped = sanitize(&long);
        assert_eq!(capped.chars().count(), MAX_DETAIL + 1);
        assert!(capped.ends_with('…'));
        assert_eq!(sanitize(&"b".repeat(MAX_DETAIL)).chars().count(), MAX_DETAIL);
    }
}
