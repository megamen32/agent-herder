//! How each harness names its own session in the metadata of an MCP call.
//! Seen on the wire on 24.12.2026: Codex 0.170 and OpenCode 2.6.7 do, Claude
//! Code 2.1 does not. This is an address the client declares, not a proof.

use serde_json::{Map, Value};

struct Source {
    harness: &'static str,
    /// Its presence alone says which harness is calling.
    key: &'static str,
    /// Where inside the value the id is; empty for the value itself.
    field: &'static str,
    prefix: &'static str,
}

const SOURCES: [Source; 3] = [
    Source { harness: "opencode", key: "ai.opencode/sessionID", field: "", prefix: "ses_" },
    Source { harness: "zcode", key: "com.zcode/request-context", field: "/session_id", prefix: "" },
    Source { harness: "codex", key: "threadId", field: "", prefix: "" },
];

/// `harness:native id` of the calling session. Two harnesses at once, or an id
/// that is not one, name nobody.
pub fn session_address(meta: &Map<String, Value>) -> Option<String> {
    let mut present = SOURCES.iter().filter(|source| meta.contains_key(source.key));
    let (source, None) = (present.next()?, present.next()) else {
        return None;
    };
    let id = meta[source.key].pointer(source.field)?.as_str()?;
    address(source.harness, id).filter(|_| id.starts_with(source.prefix))
}

/// The address form shared with other ways of learning the session.
pub fn address(harness: &str, id: &str) -> Option<String> {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    let ok = !id.is_empty() && id.len() <= 200 && id.chars().all(plain);
    ok.then(|| format!("{harness}:{id}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn seen(meta: Value) -> Option<String> {
        session_address(meta.as_object().unwrap())
    }

    #[test]
    fn each_harness_names_its_own_session() {
        let codex = json!({"callId":"c","threadId":"01a2-7e","sessionId":"01a2-7e","progressToken":1});
        assert_eq!(seen(codex).as_deref(), Some("codex:01a2-7e"));
        let opencode = json!({"ai.opencode/sessionID":"ses_d57d","progressToken":2});
        assert_eq!(seen(opencode).as_deref(), Some("opencode:ses_d57d"));
        let zcode = json!({"com.zcode/request-context":{"session_id":"sess_1"}});
        assert_eq!(seen(zcode).as_deref(), Some("zcode:sess_1"));
    }

    #[test]
    fn anything_unclear_names_nobody() {
        for meta in [
            json!({}),
            json!({"claudecode/toolUseId":"toolu_1","progressToken":2}),
            json!({"openai/session":"v1/abc"}),
            json!({"threadId":"a","ai.opencode/sessionID":"ses_b"}),
            json!({"ai.opencode/sessionID":"other"}),
            json!({"com.zcode/request-context":"sess_1"}),
            json!({"threadId":7}),
            json!({"threadId":""}),
            json!({"threadId":"a b\n"}),
        ] {
            assert_eq!(seen(meta.clone()), None, "{meta}");
        }
    }
}
