//! Pure decisions of the sign-in from the web page. No files, clocks or
//! processes here: callers pass what they read.
use serde::Serialize;
use serde_json::Value;

/// Whether a Claude profile can work without a person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Standing {
    /// `until` is the hard end of this sign-in (ms), if the CLI knows it.
    SignedIn { until: Option<i64> },
    /// `ended_by_time`: the sign-in reached its hard end, not an error.
    NeedsSignIn { ended_by_time: bool },
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.is_empty())
}

/// The organization required by Claude's API, from either credential location.
pub(crate) fn organization(credentials: &Value) -> Option<&str> {
    [&credentials["organizationUuid"], &credentials["claudeAiOauth"]["organizationUuid"]]
        .into_iter()
        .find_map(Value::as_str)
        .filter(|org| !org.is_empty() && org.chars().all(|c| c.is_ascii_hexdigit() || c == '-'))
}

/// A positive time in ms, or nothing (`0` and absent mean "not known").
fn moment(value: &Value) -> Option<i64> {
    value.as_i64().filter(|at| *at > 0)
}

/// The state of a profile from its `.credentials.json`.
///
/// The access token lives a few hours and the CLI renews it with the refresh
/// token by itself, so its expiry never means "sign in again". Only the end of
/// the refresh token does: the CLI writes it as `refreshTokenExpiresAt` at the
/// sign-in and never moves it on a renewal.
pub fn standing(credentials: Option<&Value>, now_ms: i64) -> Standing {
    let Some(credentials) = credentials else {
        return Standing::NeedsSignIn { ended_by_time: false };
    };
    let Some(oauth) = Some(&credentials["claudeAiOauth"]).filter(|oauth| oauth.is_object()) else {
        return Standing::NeedsSignIn { ended_by_time: false };
    };
    if organization(credentials).is_none() {
        return Standing::NeedsSignIn { ended_by_time: false };
    }
    let ended_by_time = oauth["loginEnded"] == "time_limit";
    if text(&oauth["refreshToken"]).is_some() {
        let until = moment(&oauth["refreshTokenExpiresAt"]);
        return match until {
            Some(at) if at <= now_ms => Standing::NeedsSignIn { ended_by_time: true },
            _ => Standing::SignedIn { until },
        };
    }
    // A long-lived token from `claude setup-token` has no refresh token.
    if text(&oauth["accessToken"]).is_some() {
        let until = moment(&oauth["expiresAt"]);
        return match until {
            Some(at) if at <= now_ms => Standing::NeedsSignIn { ended_by_time: true },
            _ => Standing::SignedIn { until },
        };
    }
    Standing::NeedsSignIn { ended_by_time }
}

/// Signed in, but the short access token ran out (or was cleared): limits cannot
/// be read right now. Claude Code renews the token by itself at its next start;
/// nobody else may, since two holders of one refresh token end the sign-in.
pub fn access_ran_out(credentials: Option<&Value>, now_ms: i64) -> bool {
    let Some(oauth) = credentials.map(|value| &value["claudeAiOauth"]) else { return false };
    let signed_in = matches!(standing(credentials, now_ms), Standing::SignedIn { .. });
    let usable = text(&oauth["accessToken"]).is_some() && !moment(&oauth["expiresAt"]).is_some_and(|at| at <= now_ms);
    signed_in && text(&oauth["refreshToken"]).is_some() && !usable
}

/// Drops terminal colour and cursor sequences (`ESC [ ... letter`, `ESC ] ... BEL`).
fn plain(output: &str) -> String {
    let mut out = String::with_capacity(output.len());
    let mut chars = output.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() || c == '~' {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// The sign-in link the CLI printed, once the whole line has arrived.
pub fn sign_in_link(output: &str) -> Option<String> {
    let plain = plain(output);
    let complete = plain.rfind('\n').map_or("", |end| &plain[..end]);
    complete
        .split_whitespace()
        .filter_map(|word| word.strip_prefix("https://").map(|_| word))
        .map(|word| word.trim_end_matches(|c: char| matches!(c, '.' | ',' | ')' | '"' | '\'')))
        .find(|url| {
            let host = url["https://".len()..].split(['/', '?']).next().unwrap_or("");
            let official = host == "claude.ai" || host.ends_with(".claude.ai") || host == "claude.com"
                || host.ends_with(".claude.com") || host.ends_with(".anthropic.com");
            official && url.contains("oauth")
        })
        .map(str::to_owned)
}

/// A code as the person pasted it, or `None` when it cannot be one. Refuses
/// line breaks and spaces inside, so nothing else can be typed into the CLI.
pub fn clean_code(code: &str) -> Option<&str> {
    let code = code.trim();
    (!code.is_empty() && code.len() <= 1024 && code.chars().all(|c| c.is_ascii_graphic())).then_some(code)
}

/// How a finished attempt ended, in the words the page shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    SignedIn,
    WrongCode,
    TimedOut,
    Failed,
    Cancelled,
}

/// Where an attempt is now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum Phase {
    Starting,
    WaitingForCode { link: String },
    Checking,
    Done { outcome: Outcome },
}

/// What happened in the process since the last look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen<'a> {
    /// All output so far. Kept in memory only.
    pub output: &'a str,
    /// Output after the code was sent; `None` before.
    pub after_code: Option<&'a str>,
    /// `Some(success)` once the process has ended.
    pub exited: Option<bool>,
    /// The credentials file now holds a new working sign-in.
    pub signed_in: bool,
    pub out_of_time: bool,
}

/// The next phase. A phase that is `Done` stays done.
pub fn next_phase(now: &Phase, seen: Seen) -> Phase {
    if let Phase::Done { .. } = now {
        return now.clone();
    }
    let done = |outcome| Phase::Done { outcome };
    if seen.signed_in && seen.after_code.is_some() {
        return done(Outcome::SignedIn);
    }
    if let Some(after) = seen.after_code {
        // The CLI asks again or names an error: the code was not taken.
        let lower = after.to_lowercase();
        let refused = ["paste code", "doesn't look like", "invalid", "error", "failed", "expired"]
            .iter()
            .any(|word| lower.contains(word));
        if refused || seen.exited.is_some() {
            return done(Outcome::WrongCode);
        }
        return if seen.out_of_time { done(Outcome::TimedOut) } else { Phase::Checking };
    }
    if seen.out_of_time {
        return done(Outcome::TimedOut);
    }
    if seen.exited.is_some() {
        return done(Outcome::Failed);
    }
    match sign_in_link(seen.output) {
        Some(link) => Phase::WaitingForCode { link },
        None => Phase::Starting,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: i64 = 2_000_000;

    fn oauth(fields: Value) -> Value {
        json!({ "organizationUuid": "abc", "claudeAiOauth": fields })
    }

    #[test]
    fn an_expired_access_token_with_a_live_refresh_token_is_signed_in() {
        let renewing = oauth(json!({"accessToken":"a","refreshToken":"r","expiresAt":NOW - 1,"refreshTokenExpiresAt":NOW + 9}));
        assert_eq!(standing(Some(&renewing), NOW), Standing::SignedIn { until: Some(NOW + 9) });
        let unknown_end = oauth(json!({"accessToken":"a","refreshToken":"r","expiresAt":1}));
        assert_eq!(standing(Some(&unknown_end), NOW), Standing::SignedIn { until: None });
    }

    #[test]
    fn the_end_of_the_refresh_token_needs_a_sign_in() {
        let ended = oauth(json!({"accessToken":"a","refreshToken":"r","refreshTokenExpiresAt":NOW}));
        assert_eq!(standing(Some(&ended), NOW), Standing::NeedsSignIn { ended_by_time: true });
        // What the CLI leaves after the server refused the refresh token.
        let cleared = oauth(json!({"accessToken":"","refreshToken":"","expiresAt":0,"loginEnded":"time_limit"}));
        assert_eq!(standing(Some(&cleared), NOW), Standing::NeedsSignIn { ended_by_time: true });
        let revoked = oauth(json!({"accessToken":"","refreshToken":"","expiresAt":0}));
        assert_eq!(standing(Some(&revoked), NOW), Standing::NeedsSignIn { ended_by_time: false });
    }

    #[test]
    fn limits_are_unknown_only_while_signed_in_with_a_run_out_access_token() {
        for (case, fields, expected) in [
            ("access ran out, refresh good", json!({"accessToken":"a","refreshToken":"r","expiresAt":NOW,"refreshTokenExpiresAt":NOW + 9}), true),
            ("access cleared, refresh good", json!({"accessToken":"","refreshToken":"r"}), true),
            ("both live", json!({"accessToken":"a","refreshToken":"r","expiresAt":NOW + 1}), false),
            ("refresh ran out", json!({"accessToken":"a","refreshToken":"r","expiresAt":NOW - 1,"refreshTokenExpiresAt":NOW}), false),
            ("no refresh, access ran out", json!({"accessToken":"a","expiresAt":NOW - 1}), false),
            ("long-lived token", json!({"accessToken":"a"}), false),
        ] {
            assert_eq!(access_ran_out(Some(&oauth(fields)), NOW), expected, "{case}");
        }
        assert!(!access_ran_out(None, NOW));
    }

    #[test]
    fn a_long_lived_token_counts_until_its_own_end() {
        assert_eq!(standing(Some(&oauth(json!({"accessToken":"a"}))), NOW), Standing::SignedIn { until: None });
        let year = oauth(json!({"accessToken":"a","expiresAt":NOW + 5}));
        assert_eq!(standing(Some(&year), NOW), Standing::SignedIn { until: Some(NOW + 5) });
        let over = oauth(json!({"accessToken":"a","expiresAt":NOW - 5}));
        assert_eq!(standing(Some(&over), NOW), Standing::NeedsSignIn { ended_by_time: true });
    }

    #[test]
    fn no_file_or_no_claude_login_needs_a_sign_in() {
        let fresh = Standing::NeedsSignIn { ended_by_time: false };
        assert_eq!(standing(None, NOW), fresh);
        assert_eq!(standing(Some(&json!({"mcpOAuth":{}})), NOW), fresh);
    }

    #[test]
    fn a_token_without_a_valid_organization_needs_a_sign_in() {
        let missing = json!({"claudeAiOauth": {"accessToken": "a"}});
        let invalid = json!({"organizationUuid": "not an id", "claudeAiOauth": {"accessToken": "a"}});
        assert_eq!(standing(Some(&missing), NOW), Standing::NeedsSignIn { ended_by_time: false });
        assert_eq!(standing(Some(&invalid), NOW), Standing::NeedsSignIn { ended_by_time: false });
    }

    #[test]
    fn the_link_is_read_from_the_cli_output() {
        let printed = "Opening browser to sign in…\nIf the browser didn't open, visit:\n\
            \u{1b}[1mhttps://claude.ai/oauth/authorize?code=true&state=s\u{1b}[0m\nPaste code here if prompted > ";
        assert_eq!(sign_in_link(printed).as_deref(), Some("https://claude.ai/oauth/authorize?code=true&state=s"));
    }

    #[test]
    fn a_half_printed_or_foreign_link_is_not_shown() {
        assert_eq!(sign_in_link("visit:\nhttps://claude.ai/oauth/auth"), None);
        assert_eq!(sign_in_link("https://evil.example/oauth?x=claude.ai\n"), None);
        assert_eq!(sign_in_link("https://claude.ai.evil.example/oauth\n"), None);
        assert_eq!(sign_in_link("see https://docs.anthropic.com/help\n"), None);
        assert_eq!(
            sign_in_link("\u{1b}]8;;x\u{7}https://console.anthropic.com/oauth/authorize?a=b.\n").as_deref(),
            Some("https://console.anthropic.com/oauth/authorize?a=b")
        );
    }

    #[test]
    fn a_code_cannot_carry_a_second_line() {
        assert_eq!(clean_code("  abc#def \n"), Some("abc#def"));
        assert_eq!(clean_code("abc\ndef"), None);
        assert_eq!(clean_code("abc def"), None);
        assert_eq!(clean_code(""), None);
        assert_eq!(clean_code(&"x".repeat(1025)), None);
    }

    fn seen(output: &str) -> Seen<'_> {
        Seen { output, after_code: None, exited: None, signed_in: false, out_of_time: false }
    }

    #[test]
    fn the_attempt_waits_for_the_link_then_for_the_code() {
        assert_eq!(next_phase(&Phase::Starting, seen("Opening")), Phase::Starting);
        let link = "https://claude.ai/oauth/authorize?x=1";
        let waiting = next_phase(&Phase::Starting, seen(&format!("{link}\nPaste code > ")));
        assert_eq!(waiting, Phase::WaitingForCode { link: link.into() });
        let sent = Seen { after_code: Some(""), ..seen("") };
        assert_eq!(next_phase(&waiting, sent), Phase::Checking);
    }

    #[test]
    fn a_taken_code_ends_signed_in() {
        let ok = Seen { after_code: Some("Login successful"), exited: Some(true), signed_in: true, ..seen("") };
        assert_eq!(next_phase(&Phase::Checking, ok), Phase::Done { outcome: Outcome::SignedIn });
    }

    #[test]
    fn a_refused_code_is_a_wrong_code() {
        let asked_again = Seen { after_code: Some("That doesn't look like the full code.\nPaste code here if prompted > "), ..seen("") };
        assert_eq!(next_phase(&Phase::Checking, asked_again), Phase::Done { outcome: Outcome::WrongCode });
        let ended = Seen { after_code: Some(""), exited: Some(false), ..seen("") };
        assert_eq!(next_phase(&Phase::Checking, ended), Phase::Done { outcome: Outcome::WrongCode });
        // The process ended well but no new sign-in landed in the file.
        let empty = Seen { after_code: Some(""), exited: Some(true), ..seen("") };
        assert_eq!(next_phase(&Phase::Checking, empty), Phase::Done { outcome: Outcome::WrongCode });
    }

    #[test]
    fn time_and_a_dead_process_end_the_attempt() {
        let late = Seen { out_of_time: true, ..seen("") };
        assert_eq!(next_phase(&Phase::Starting, late), Phase::Done { outcome: Outcome::TimedOut });
        let late_check = Seen { after_code: Some(""), out_of_time: true, ..seen("") };
        assert_eq!(next_phase(&Phase::Checking, late_check), Phase::Done { outcome: Outcome::TimedOut });
        let died = Seen { exited: Some(false), ..seen("") };
        assert_eq!(next_phase(&Phase::Starting, died), Phase::Done { outcome: Outcome::Failed });
        let done = Phase::Done { outcome: Outcome::Cancelled };
        assert_eq!(next_phase(&done, Seen { signed_in: true, after_code: Some(""), ..seen("") }), done);
    }
}
