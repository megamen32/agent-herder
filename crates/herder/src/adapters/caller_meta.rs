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
    if let Some(value) = meta.get(CLAUDE_WEB) {
        let alone = !SOURCES.iter().any(|source| meta.contains_key(source.key));
        return claude_web(value).filter(|_| alone);
    }
    let mut present = SOURCES.iter().filter(|source| meta.contains_key(source.key));
    let (source, None) = (present.next()?, present.next()) else {
        return None;
    };
    let id = meta[source.key].pointer(source.field)?.as_str()?;
    address(source.harness, id).filter(|_| id.starts_with(source.prefix))
}

/// Sent by claude.ai with the calls of its connectors since at least 24.12.2026.
const CLAUDE_WEB: &str = "com.anthropic/session";

/// The id is taken wherever it is, but only in the form of a cloud session.
fn claude_web(value: &Value) -> Option<String> {
    let places = ["", "/id", "/session_id", "/sessionId"];
    let id = places.iter().find_map(|place| value.pointer(place)?.as_str())?;
    let bare = id.strip_prefix("session_").or_else(|| id.strip_prefix("cse_"))?;
    let plain = !bare.is_empty() && bare.bytes().all(|b| b.is_ascii_alphanumeric());
    address("claude-web", &format!("session_{bare}")).filter(|_| plain)
}

/// What an unrecognised value looks like, for the journal: never the value.
pub fn unread_shape(meta: &Map<String, Value>) -> Option<String> {
    Some(match meta.get(CLAUDE_WEB)? {
        Value::Object(fields) => format!("object{:?}", fields.keys().take(8).collect::<Vec<_>>()),
        Value::String(text) => {
            let prefix = text.split_once('_').map(|(prefix, _)| prefix);
            let word = |p: &&str| p.len() <= 10 && p.bytes().all(|b| b.is_ascii_lowercase());
            format!("string prefix={:?} len={}", prefix.filter(word), text.len())
        }
        Value::Null => "null".into(),
        _ => "other".into(),
    })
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
    fn a_cloud_session_is_named_in_any_of_its_forms() {
        for value in [json!("session_01Mk"), json!("cse_01Mk"), json!({"id":"session_01Mk","x":1})] {
            let meta = json!({"claudecode/toolUseId":"t", "com.anthropic/session": value});
            assert_eq!(seen(meta).as_deref(), Some("claude-web:session_01Mk"));
        }
        for value in [json!("v1/abc"), json!("session_"), json!("session_a b"), json!(7), json!({"x":"session_1"})] {
            assert_eq!(seen(json!({"com.anthropic/session": value})), None);
        }
        assert_eq!(seen(json!({"com.anthropic/session":"session_1","threadId":"t"})), None);
    }

    #[test]
    fn the_journal_never_gets_the_value() {
        let shape = |value: Value| unread_shape(json!({"com.anthropic/session":value}).as_object().unwrap());
        assert_eq!(shape(json!("chat_SECRET")).unwrap(), "string prefix=Some(\"chat\") len=11");
        assert_eq!(shape(json!("SECRET_x")).unwrap(), "string prefix=None len=8");
        assert_eq!(shape(json!({"kind":"SECRET"})).unwrap(), "object[\"kind\"]");
        assert_eq!(unread_shape(&Map::new()), None);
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
