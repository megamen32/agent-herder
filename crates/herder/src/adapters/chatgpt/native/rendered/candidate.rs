use super::{attachments, native_id};
use serde_json::Value;
#[cfg(test)]
use serde_json::json;

/// A candidate is `clean` when our own navigation witness produced the visible
/// route: no foreign navigation or outside send, and a route unknown before the send.
/// Only a clean candidate may be bound without asking the owner.
pub(super) fn candidate(
    s: &Value,
    scope: &str,
    ticket: &str,
    text: &str,
) -> Option<(String, String, bool)> {
    let route = s["href"].as_str()?.strip_prefix("https://chatgpt.com/c/")?;
    let user = s["user"].as_str()?;
    (native_id(route)
        && native_id(user)
        && s["scope"] == scope
        && s["ticket"] == ticket
        && s["clicked"].as_u64()? > 0
        && s.get("target")?.is_null()
        && attachments::matches(s)
        && if text.is_empty() {
            s["expected"].as_u64()? > 0 && (s["text"].is_null() || s["text"] == "")
        } else {
            s["text"] == text
        })
    .then(|| {
        let clean = s["interrupted"] != true
            && s["outsideSend"] != true
            && s["degraded"] != true
            && s["known"] == false
            && s["route"] == route;
        (route.into(), user.into(), clean)
    })
}

#[test]
fn visible_candidate_is_not_the_navigation_witness() {
    let s = json!({"href":"https://chatgpt.com/c/new","route":"old","user":"input","scope":"a","ticket":"t","clicked":1,"target":null,"text":"prompt"});
    assert_eq!(
        candidate(&s, "a", "t", "prompt"),
        Some(("new".into(), "input".into(), false))
    );
    let mut own = s.clone();
    own["route"] = json!("new");
    own["known"] = json!(false);
    assert_eq!(candidate(&own, "a", "t", "prompt").unwrap().2, true);
    for (key, value) in [
        ("degraded", json!(true)),
        ("interrupted", json!(true)),
        ("outsideSend", json!(true)),
        ("known", json!(true)),
    ] {
        let mut foreign = own.clone();
        foreign[key] = value;
        assert_eq!(
            candidate(&foreign, "a", "t", "prompt").unwrap().2,
            false,
            "{key}"
        );
    }
    assert_eq!(candidate(&s, "a", "other", "prompt"), None);
    assert_eq!(candidate(&s, "a", "t", "other"), None);
    let mut attachment = s;
    attachment["text"] = Value::Null;
    assert!(candidate(&attachment, "a", "t", "").is_none());
    attachment["expected"] = json!(1);
    attachment["wanted"] = json!([{"id":"file-a"}]);
    attachment["shown"] = json!([{"id":"file-b"}]);
    assert!(candidate(&attachment, "a", "t", "").is_none());
    attachment["shown"] = attachment["wanted"].clone();
    assert!(candidate(&attachment, "a", "t", "").is_some());
    assert!(candidate(&attachment, "a", "other", "").is_none());
}

/// Our own send witness is still on the page and saw no foreign navigation or
/// outside send: a missing candidate is just "not rendered yet", so receipt
/// recovery (which follows the same witness) can still bind the attempt.
pub(super) fn witness_intact(s: &Value, scope: &str, ticket: &str) -> bool {
    s["scope"] == scope
        && s["ticket"] == ticket
        && s["clicked"].as_u64().is_some_and(|t| t > 0)
        && s["interrupted"] != true
        && s["outsideSend"] != true
}

#[test]
fn only_an_intact_own_witness_is_left_to_recovery() {
    let own = json!({"scope":"a","ticket":"t","clicked":1});
    assert!(witness_intact(&own, "a", "t"));
    assert!(
        !witness_intact(&own, "a", "other"),
        "lost or replaced witness"
    );
    assert!(!witness_intact(&own, "b", "t"));
    for (key, value) in [
        ("interrupted", json!(true)),
        ("outsideSend", json!(true)),
        ("clicked", json!(0)),
    ] {
        let mut s = own.clone();
        s[key] = value;
        assert!(!witness_intact(&s, "a", "t"), "{key}");
    }
}
