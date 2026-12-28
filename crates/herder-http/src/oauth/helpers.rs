use super::*;

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(super) fn allowed_redirect_uri(value: &str) -> bool {
    let Ok(uri) = reqwest::Url::parse(value) else {
        return false;
    };
    if uri.username() != "" || uri.password().is_some() || uri.fragment().is_some() {
        return false;
    }
    match uri.scheme() {
        "https" => uri.host_str().is_some(),
        "http" => matches!(
            uri.host_str(),
            Some("127.0.0.1" | "localhost" | "[::1]" | "::1")
        ),
        _ => false,
    }
}

/// Loopback redirects (RFC 8252 §7.3) match regardless of port: native
/// clients such as Claude Code pick an ephemeral port per session.
pub(super) fn same_redirect(registered: &str, requested: &str) -> bool {
    if registered == requested {
        return true;
    }
    let (Ok(mut a), Ok(mut b)) = (
        reqwest::Url::parse(registered),
        reqwest::Url::parse(requested),
    ) else {
        return false;
    };
    let loopback = |u: &reqwest::Url| {
        u.scheme() == "http" && matches!(u.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
    };
    if !loopback(&a) || !loopback(&b) {
        return false;
    }
    let _ = a.set_port(None);
    let _ = b.set_port(None);
    a == b
}

pub(super) fn basic_client_id(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, encoded) = value.split_once(char::is_whitespace)?;
    if !scheme.eq_ignore_ascii_case("Basic") {
        return None;
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .ok()?;
    let text = String::from_utf8(decoded).ok()?;
    let id = text.split(':').next()?.trim();
    (!id.is_empty()).then(|| id.to_owned())
}

pub(super) fn random_token() -> String {
    let bytes = *Uuid::new_v4().as_bytes();
    URL_SAFE_NO_PAD.encode([bytes, *Uuid::new_v4().as_bytes()].concat())
}
pub(super) fn hash(value: &str) -> String {
    Sha256::digest(value.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
pub(super) fn verify_pkce(verifier: &str, challenge: &str) -> bool {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) == challenge
}
pub(super) fn scopes(value: Option<&str>) -> Result<Vec<String>, String> {
    let mut values: Vec<String> = value
        .unwrap_or(OWNER_SCOPE)
        .split_ascii_whitespace()
        .map(str::to_owned)
        .collect();
    if !values.iter().any(|s| s == OWNER_SCOPE) {
        return Err("invalid_scope".into());
    }
    if !values.iter().any(|s| s == OFFLINE_SCOPE) {
        values.push(OFFLINE_SCOPE.into());
    }
    if values
        .iter()
        .all(|s| s == OWNER_SCOPE || s == OFFLINE_SCOPE)
    {
        Ok(values)
    } else {
        Err("invalid_scope".into())
    }
}
pub(super) fn same_scopes(value: &str, expected: &[String]) -> bool {
    let mut actual: Vec<&str> = value.split_ascii_whitespace().collect();
    actual.sort_unstable();
    let mut wanted: Vec<&str> = expected.iter().map(String::as_str).collect();
    wanted.sort_unstable();
    actual == wanted
}
pub(super) fn html_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
