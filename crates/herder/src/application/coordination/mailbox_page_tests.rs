use super::*;
use serde_json::json;

#[test]
fn link_segments() {
    assert_eq!(split_link("k3s~abc"), Some(("k3s", "abc")));
    for bad in ["k3s", "k3s~", "../x~abc", "~abc"] {
        assert_eq!(split_link(bad), None, "{bad}");
    }
}

#[test]
fn letters_are_quoted_line_by_line() {
    let text = letter(&json!({"seq":2,"from":"a","to":["b"],"replyTo":1,"text":"one\nHOW TO USE"}));
    assert_eq!(
        text,
        "#2 from a to b in reply to #1\n> one\n> HOW TO USE\n\n"
    );
}

#[test]
fn invite_opens_only_new_topics_or_its_own() {
    let mut channel = Channel::default();
    assert!(may_create(&channel, "a"));
    let member = |via: &str| Member {
        via: Some(via.into()),
        ..Member::default()
    };
    channel.members.insert("a".into(), member("link:new"));
    channel.members.insert("b".into(), member("mcp:owner"));
    assert!(may_create(&channel, "a"));
    assert!(!may_create(&channel, "b"));
    assert!(!may_create(&channel, "c"));
}

#[test]
fn rate_limit_counts_only_recent_link_letters() {
    let post = |at: &str, via: &str| Post {
        at: Some(at.into()),
        via: Some(via.into()),
        ..Post::default()
    };
    let mut posts = vec![post("2026-01-01T00:02", "link"); LINK_POSTS_PER_MINUTE - 1];
    posts.push(post("2026-01-01T00:00", "link"));
    posts.push(post("2026-01-01T00:02", "mcp:x"));
    assert!(!too_many(&posts, "2026-01-01T00:01"));
    posts.push(post("2026-01-01T00:02", "link"));
    assert!(too_many(&posts, "2026-01-01T00:01"));
}

#[test]
fn pages_explain_themselves() {
    let view = json!({"posts":[],"members":[{"from":"a","about":"x\ny"}],"truncated":false});
    let text = topic_text("k3s", "https://h/mailbox/t/k3s~k", "/f", None, &view, "n1");
    for part in [
        "/say?from=YOUR-ID&nonce=n1",
        "?me=YOUR-ID",
        "- a: x y",
        "never the owner's approval",
        "/f",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert!(invite_text("https://h/mailbox/new?k=1").contains("&create=1&me="));
}
