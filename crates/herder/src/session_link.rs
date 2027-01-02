//! The owner-visible identity of a session, independent of how it is rendered.
use serde::{Deserialize, Serialize};

pub const DEFAULT_PUBLIC_BASE: &str = "https://agent.bezrabotnyi.com";

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct SessionLink {
    pub label: String,
    pub url: String,
}

/// A browser-route ID can differ from the native ID displayed to the owner.
/// Use a host if the address is known, so a link never selects a namesake.
#[derive(Clone, Copy)]
pub enum SessionRoute<'a> {
    Native { id: &'a str, host: Option<&'a str> },
    Reference(&'a str),
}

pub fn session_link(
    base: &str,
    harness: &str,
    native_id: &str,
    route: SessionRoute<'_>,
) -> Option<SessionLink> {
    let (route_id, host) = match route {
        SessionRoute::Native { id, host } => (id, host),
        SessionRoute::Reference(reference) => (reference, None),
    };
    if harness.is_empty()
        || !harness
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        || [native_id, route_id]
            .iter()
            .any(|id| id.trim().is_empty() || id.chars().any(char::is_control))
    {
        return None;
    }
    let encode = |s: &str| {
        let mut out = String::new();
        for b in s.bytes() {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                out.push(b as char);
            } else {
                use std::fmt::Write as _;
                let _ = write!(out, "%{b:02X}");
            }
        }
        out
    };
    let key = match route {
        SessionRoute::Native { .. } => format!("{harness}:{route_id}"),
        SessionRoute::Reference(reference) => reference.to_owned(),
    };
    let mut url = format!("{}/#/session/{}", base.trim_end_matches('/'), encode(&key));
    if let Some(host) = host.filter(|host| !host.is_empty()) {
        url.push_str("?hostId=");
        url.push_str(&encode(host));
    }
    Some(SessionLink {
        label: format!("{harness}/{native_id}"),
        url,
    })
}

/// A session row from the panel inventory.
pub fn inventory_link(row: &serde_json::Value) -> Option<SessionLink> {
    let harness = row["harness"].as_str()?;
    let route = row["id"]
        .as_str()
        .or_else(|| row["nativeSessionId"].as_str())?;
    let native = row
        .pointer("/meta/nativeSessionId")
        .and_then(serde_json::Value::as_str)
        .or_else(|| row["nativeSessionId"].as_str())
        .unwrap_or(route);
    session_link(
        "",
        harness,
        native,
        SessionRoute::Native {
            id: route,
            host: row["hostId"].as_str(),
        },
    )
}

/// Normalize bookmarks emitted by older notifications, never a native ID.
pub fn opaque_reference(raw: &str) -> Option<String> {
    let mut id = raw.strip_prefix("session:")?;
    while let Some(rest) = id.strip_prefix("session:") {
        id = rest;
    }
    (!id.is_empty() && id.len() <= 512 && !id.contains(|c: char| c == ':' || c.is_control()))
        .then(|| format!("session:{id}"))
}

/// Project an authorized session_context result, keeping the opaque route.
pub fn context_link(
    base: &str,
    reference: &str,
    context: &serde_json::Value,
) -> Option<SessionLink> {
    if context["session_ref"].as_str()? != reference {
        return None;
    }
    session_link(
        base,
        context["harness"].as_str()?,
        context.pointer("/address/native_session_id")?.as_str()?,
        SessionRoute::Reference(reference),
    )
}

/// Only identifiers that actually name a session, not a goal member or workflow run.
pub fn named_session_link(base: &str, name: &str) -> Option<SessionLink> {
    // A native identifier is not enough to identify its harness. Callers must
    // provide the qualified `harness:id` form rather than inferring one from
    // an ID prefix that belongs to an adapter implementation.
    let (harness, id) = name.split_once(['/', ':'])?;
    if harness.is_empty()
        || !harness
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    if id.chars().any(char::is_whitespace) {
        return None;
    }
    session_link(base, harness, id, SessionRoute::Native { id, host: None })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn label_and_address_across_harnesses() {
        for (harness, id) in [
            ("opencode", "ses_x"),
            ("codex", "thread"),
            ("fast_agent", "run"),
            ("claude", "cse_x"),
            ("chatgpt", "chat"),
        ] {
            let link =
                session_link("", harness, id, SessionRoute::Native { id, host: None }).unwrap();
            assert_eq!(link.label, format!("{harness}/{id}"));
            assert_eq!(link.url, format!("/#/session/{harness}%3A{id}"));
        }
        assert_eq!(session_link("https://herder.example/", "claude", "cse_x", SessionRoute::Native { id: "claude::x+/?#é", host: Some("host +") })
            .unwrap().url, "https://herder.example/#/session/claude%3Aclaude%3A%3Ax%2B%2F%3F%23%C3%A9?hostId=host%20%2B");
        assert!(session_link("", "", "id", SessionRoute::Reference("session:x")).is_none());
        assert!(session_link("", "codex", "id", SessionRoute::Reference("\nid")).is_none());
    }

    #[test]
    fn member_names_and_job_ids_are_not_session_addresses() {
        for name in [
            "herder-hands-run-7",
            "claude",
        ] {
            assert!(named_session_link("", name).is_none());
        }
        for name in ["opencode:ses_x", "opencode/ses_x", "custom/opaque"] {
            assert_eq!(
                named_session_link("", name).unwrap().label,
                if name == "custom/opaque" { "custom/opaque" } else { "opencode/ses_x" }
            );
        }
    }

    #[test]
    fn an_opaque_reference_routes_without_becoming_the_label() {
        let link = session_link(
            "",
            "fast_agent",
            "native",
            SessionRoute::Reference("session:abc"),
        )
        .unwrap();
        assert_eq!(link.label, "fast_agent/native");
        assert_eq!(link.url, "/#/session/session%3Aabc");
    }

    #[test]
    fn context_preserves_the_authorized_reference() {
        let row = json!({"session_ref":"session:a","harness":"chatgpt","address":{"native_session_id":"native"}});
        assert_eq!(
            context_link("", "session:a", &row).unwrap().label,
            "chatgpt/native"
        );
        assert!(context_link("", "session:b", &row).is_none());
        assert_eq!(
            opaque_reference("session:session:a").as_deref(),
            Some("session:a")
        );
        for bad in ["session:", "native", "session:a:b", "session:a\n"] {
            assert!(opaque_reference(bad).is_none());
        }
    }

    #[test]
    fn inventory_preserves_host_and_route_alias() {
        let row = json!({"harness":"codex","id":"alias","hostId":"remote","meta":{"nativeSessionId":"native"}});
        assert_eq!(
            inventory_link(&row).unwrap(),
            SessionLink {
                label: "codex/native".into(),
                url: "/#/session/codex%3Aalias?hostId=remote".into()
            }
        );
        assert!(inventory_link(&json!({"id":"native"})).is_none());
    }
}
