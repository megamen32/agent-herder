//! The one name a session goes by, however it was written down. Pure.

/// Digits of the code in `id~code`.
pub const CODE_LEN: usize = 16;

/// `id~code` as the notice writes it. Anything else is a plain id.
pub fn split(me: &str) -> (&str, Option<&str>) {
    let is_code = |code: &&str| code.len() == CODE_LEN && code.bytes().all(|b| b.is_ascii_hexdigit());
    match me.trim().rsplit_once('~') {
        Some((id, code)) if !id.is_empty() && is_code(&code) => (id, Some(code)),
        _ => (me, None),
    }
}

/// The address of a claude.ai room or session however it was written down: a
/// page link, a bare id or the address itself. Anything else stays as it is.
pub fn canonical(session: &str) -> String {
    let from_page = session.starts_with("https://claude.ai/");
    let mut parts = session.split(['/', '?', '#', '&']).filter(|_| from_page);
    let id = parts.find_map(cloud_id).or_else(|| cloud_id(session));
    id.unwrap_or_else(|| session.to_owned())
}

fn cloud_id(text: &str) -> Option<String> {
    let known = ["chan_", "session_", "cse_"];
    let rest = known.iter().find_map(|prefix| text.strip_prefix(prefix))?;
    let plain = !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphanumeric());
    let room = text.starts_with("chan_");
    plain.then(|| format!("claude-web:{}_{rest}", if room { "chan" } else { "session" }))
}
