//! Read a historic bookmark as input, but never render it as a bare URL.
use herder::session_link::{
    named_session_link, opaque_reference, session_link, SessionLink, SessionRoute,
};

pub(super) enum Target {
    Opaque(String),
    Native(SessionLink),
}

fn decode(encoded: &str) -> Option<String> {
    let mut bytes = encoded.bytes();
    let mut decoded = Vec::new();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hi = (bytes.next()? as char).to_digit(16)?;
            let lo = (bytes.next()? as char).to_digit(16)?;
            decoded.push((16 * hi + lo) as u8);
        } else {
            decoded.push(b);
        }
    }
    String::from_utf8(decoded).ok()
}

pub(super) fn target(base: &str, session: &str, bookmark: &str) -> Option<Target> {
    let base_url = reqwest::Url::parse(base).ok()?;
    // Prefer the qualified route, which can distinguish two machines with the same native ID.
    if let Ok(url) = base_url.join(bookmark)
        && url.origin() == base_url.origin()
        && url.path() == base_url.path()
        && let Some(route) = url.fragment().and_then(|f| f.strip_prefix("/session/"))
    {
        let (key, query) = route.split_once('?').unwrap_or((route, ""));
        let key = decode(key)?;
        if let Some(reference) = opaque_reference(&key) {
            return Some(Target::Opaque(reference));
        }
        let host = query
            .split('&')
            .find_map(|p| p.strip_prefix("hostId="))
            .map(decode)
            .unwrap_or_default();
        let link = named_session_link(base, &key)?;
        if let Some(host) = host {
            let (harness, id) = link.label.split_once('/')?;
            return session_link(
                base,
                harness,
                id,
                SessionRoute::Native {
                    id,
                    host: Some(&host),
                },
            )
            .map(Target::Native);
        }
        return Some(Target::Native(link));
    }
    opaque_reference(session)
        .map(Target::Opaque)
        .or_else(|| named_session_link(base, session).map(Target::Native))
}

#[cfg(test)]
mod tests {
    use super::*;
    const BASE: &str = "https://herder.example";
    #[test]
    fn legacy_links_are_parsed_as_data_and_keep_the_exact_address() {
        assert!(
            matches!(target(BASE, "", "/#/session/session%3Asession%3Aabc"),
            Some(Target::Opaque(r)) if r == "session:abc")
        );
        assert!(
            matches!(target(BASE, "codex:thread", "/#/session/codex%3Athread?hostId=host%2B1"),
            Some(Target::Native(l)) if l.label == "codex/thread" && l.url.ends_with("?hostId=host%2B1"))
        );
        assert!(target(BASE, "", "https://other.example/#/session/codex%3Athread").is_none());
        assert!(target(BASE, "", "/#/session/codex%3A%zz").is_none());
        assert!(
            matches!(target(BASE, "fast_agent:thread", ""), Some(Target::Native(l)) if l.label == "fast_agent/thread")
        );
    }
}
