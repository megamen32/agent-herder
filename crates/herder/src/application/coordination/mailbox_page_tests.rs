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
fn a_page_shows_tags_and_counts_folded_letters() {
    let view = json!({"members":[],"posts":[{"seq":3,"from":"a","tag":"plan","text":"x"}],
        "folded":{"count":4,"open":{"cursor":7,"tags":["report","log"]}}});
    let text = topic_text("t", "L", "/f", None, &view, "n");
    assert!(text.contains("[plan] #3 from a\n"), "{text}");
    assert!(text.contains("Folded: 4 letters tagged report, log. Open them: L?since=7&tags=report,log"));
}

fn params(pairs: &[(&str, &str)]) -> Params {
    pairs
        .iter()
        .map(|(k, v)| ((*k).into(), (*v).into()))
        .collect()
}

#[test]
fn create_plan_table() {
    let plan = |pairs: &[(&str, &str)]| plan_create(&params(pairs), "t").map(|p| p.topic);
    assert_eq!(
        plan(&[("me", "a"), ("topic", "k3s"), ("cwd", "/x/y")]),
        Ok("k3s".into())
    );
    assert_eq!(
        plan(&[("me", "a"), ("cwd", "/x/Agent-Herder")]),
        Ok("agent-herder".into())
    );
    assert_eq!(plan(&[("me", "a")]), Err("invalid_topic"));
    assert_eq!(plan(&[("me", "a"), ("topic", "A/B")]), Err("invalid_topic"));
    assert_eq!(plan(&[("topic", "k3s")]), Err("invalid_member"));
}

#[test]
fn invite_opens_only_a_new_topic_or_the_one_this_request_made() {
    let member = |nonce: &str| {
        plan_create(
            &params(&[("me", "a"), ("topic", "t"), ("nonce", nonce)]),
            "t",
        )
        .unwrap()
        .member
    };
    let mut channel = Channel::default();
    assert!(may_create(&channel, &member("n1")));
    channel.members.insert("a".into(), member("n1"));
    assert!(may_create(&channel, &member("n1")));
    assert!(
        !may_create(&channel, &member("n2")),
        "knowing the id is not enough"
    );
    channel.members.insert("a".into(), member(""));
    assert!(!may_create(&channel, &member("")), "no nonce, no recovery");
}

#[test]
fn ids_are_encoded_in_links() {
    assert_eq!(encode("agent+one&x#ё"), "agent%2Bone%26x%23%D1%91");
    let view = json!({"posts":[],"members":[]});
    assert!(topic_text("t", "L", "/f", Some("a+b"), &view, "n").contains("L?me=a%2Bb&t=n"));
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
    assert!(invite_text("https://h/mailbox/new?k=1", "n").contains("&create=1&nonce=n&me="));
}
