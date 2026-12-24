//! How each harness names its own session in the metadata of an MCP call.
//! Seen on the wire on 24.12.2026: Codex 0.170 and OpenCode 2.6.7 do, Claude
//! Code 2.1 does not. This is an address the client declares, not a proof.

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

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

/// The fields whose value is one per chat.
const CHATS: [&str; 2] = ["openai/session", CLAUDE_WEB];

/// What the GPT Admin hub says about the caller of a call it passes on.
const HUB: &str = "io.gptadmin/caller";

/// Tells one chat of a shared connection from another. ChatGPT keeps the value
/// within a chat and never repeats it in another one (seen on 24.12.2026).
/// Only a hash leaves this function. The hash is the hub's, so a chat has one
/// mark whether it calls directly, through the hub with its own fields, or
/// through a hub that kept only the hash.
pub fn caller_mark(meta: &Map<String, Value>) -> Option<String> {
    let own = CHATS.iter().find_map(|key| {
        let text = meta.get(*key)?.as_str().filter(|text| !text.is_empty())?;
        let hash = Sha256::digest(format!("{key}\0{text}"));
        Some(format!("{key}#{}", hex(&hash[..16])))
    });
    own.or_else(|| hub_mark(meta.get(HUB)?))
}

fn hub_mark(caller: &Value) -> Option<String> {
    let source = caller["session_source"].as_str()?;
    let hash = caller["session"].as_str()?;
    let whole = hash.len() == 32 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    (CHATS.contains(&source) && whole).then(|| format!("{source}#{hash}"))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Values that may tell callers of one connection apart, for the journal. An
/// id is shown as it is; anything else only as length and fingerprint, which
/// is enough to see whether it stays the same within a session.
pub fn caller_marks(meta: &Map<String, Value>) -> String {
    let marks = ["sessionId", "windowId", "openai/session", CLAUDE_WEB];
    let seen = marks.iter().filter_map(|key| {
        let text = meta.get(*key)?.as_str()?;
        Some(format!(" {key}={}", if is_uuid(text) { text.to_owned() } else { fingerprint(text) }))
    });
    seen.collect()
}

fn is_uuid(text: &str) -> bool {
    let groups: Vec<&str> = text.split('-').collect();
    let hex = |group: &&str| group.bytes().all(|b| b.is_ascii_hexdigit());
    groups.iter().map(|group| group.len()).eq([8, 4, 4, 4, 12]) && groups.iter().all(hex)
}

fn fingerprint(text: &str) -> String {
    format!("len{}#{}", text.len(), hex(&Sha256::digest(text.as_bytes())[..4]))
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
    fn the_journal_shows_ids_but_no_other_value() {
        let id = "01a2a82d-d34d-7933-8024-a520be815a72";
        let marks = |meta: Value| caller_marks(meta.as_object().unwrap());
        assert_eq!(marks(json!({"sessionId":id,"other":"SECRET"})), format!(" sessionId={id}"));
        let opaque = marks(json!({"openai/session":"v1/SECRET","com.anthropic/session":"SECRET2"}));
        assert!(!opaque.contains("SECRET"), "{opaque}");
        assert!(opaque.contains(" openai/session=len9#"), "{opaque}");
        assert_eq!(fingerprint("a"), fingerprint("a"));
        assert_ne!(fingerprint("a"), fingerprint("b"));
        assert_eq!(marks(json!({"sessionId":7})), "");
    }

    #[test]
    fn a_mark_tells_chats_apart_without_showing_the_value() {
        let mark = |meta: Value| caller_mark(meta.as_object().unwrap());
        let a = mark(json!({"openai/session":"v1/SECRET","openai/subject":"x"})).unwrap();
        assert!(a.starts_with("openai/session#") && !a.contains("SECRET"), "{a}");
        assert_eq!(mark(json!({"openai/session":"v1/SECRET"})), Some(a.clone()));
        assert_ne!(mark(json!({"openai/session":"v1/OTHER"})), Some(a));
        assert!(mark(json!({"com.anthropic/session":"x"})).is_some());
        for none in [json!({}), json!({"openai/session":""}), json!({"openai/session":7}), json!({"openai/subject":"x"})] {
            assert_eq!(mark(none), None);
        }
    }

    #[test]
    fn a_chat_has_the_same_mark_through_the_hub() {
        let mark = |meta: Value| caller_mark(meta.as_object().unwrap());
        // sha256("openai/session\0v1/chat-a"), as the hub's docs define it.
        let hash = "0079f80dcd2eac37852224b0f7356889";
        let hub = |source: &str, session: &str| json!({"io.gptadmin/caller":{"session_source":source,"session":session}});
        let expected = Some(format!("openai/session#{hash}"));
        assert_eq!(mark(json!({"openai/session":"v1/chat-a"})), expected);
        assert_eq!(mark(hub("openai/session", hash)), expected);
        let mut both = hub("openai/session", &"0".repeat(32));
        both["openai/session"] = json!("v1/chat-a");
        assert_eq!(mark(both), expected, "the client's own field is nearer");
        for none in [hub("other", hash), hub("openai/session", "abc"), hub("openai/session", &hash.to_uppercase()), json!({"io.gptadmin/caller":{"client":"unknown"}})] {
            assert_eq!(mark(none), None);
        }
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
