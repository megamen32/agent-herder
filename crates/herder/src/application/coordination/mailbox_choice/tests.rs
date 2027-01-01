use super::*;
use serde_json::json;

fn schedule() -> Value {
    json!({"prices":{"opus-5-6":{"write":8,"read":0.2}}})
}

#[test]
fn journal_prices_activity_before_delivery() {
    let start = 10_000_000;
    let cold = start - 7_200_000;
    for (state, times, activity, expected, minutes) in [
        ("running", vec![start + 1, cold], start + 1, "HandOver old=2.4", "120"),
        ("running", vec![cold, start - 60000], start, "Wake old=0.06", "1"),
        ("running", vec![start + 1], cold, "Wake old=unknown", "unknown"),
        ("idle", vec![cold], start, "HandOver old=2.4", "120"),
        ("idle", vec![], cold, "HandOver old=2.4", "120"),
        ("idle", vec![], start + 1, "Wake old=unknown", "unknown"),
    ] {
        let status = json!({"status":state,"model":"opus-5-6","lastActivityAt":activity,
            "meta":{"turnTimes":times,"contextTokens":300000,"cutChars":2900}});
        let line = journal_at("topic", "member", &status, start, &schedule(), &Value::Null);
        assert!(line.contains(&format!("choice={expected} new=0.376 ")), "{line}");
        assert!(line.ends_with(&format!("idle_minutes={minutes}")), "{line}");
    }
}

#[test]
fn cold_and_strictly_cheaper() {
    let rates = prices(&schedule(), &Value::Null, "x-opus-5-6");
    for (context, idle, price, expected) in [
        (Some(300000), Some(3600000), rates, HandOver),
        (Some(300000), Some(3599999), rates, Wake),
        (Some(135000), Some(3600000), rates, Wake),
        (None, Some(3600000), rates, Wake),
        (Some(300000), None, rates, Wake),
        (Some(300000), Some(3600000), None, Wake),
    ] {
        assert_eq!(choice(context, idle, Some(3600000), 0, price, base(&json!({"fresh_base_tokens":75000}))).action, expected);
    }
    let warm = choice(Some(300000), Some(1), Some(3600000), 2900, rates, base(&json!({})));
    assert_eq!((warm.old, warm.new), (Some(0.06), Some(0.376)));
    assert_eq!(
        prices(&json!({"prices":{"x":{"read":1,"write":2}}}), &Value::Null, "X"),
        Some((2., 1.))
    );
}

#[test]
fn keeps_owner_across_summaries_and_only_visible_blocks() {
    let user = |text: &str| json!({"payload":{"type":"user","message":{"content":text}}});
    let owner = "keep  this\n".repeat(400);
    let text = cut(&[
        user(&format!(r#"<cited author="user">{owner}</cited>obsolete"#)),
        user("This session is being continued old"),
        user("This session is being continued latest"),
        user(r#"<message trust="principal" from="human">decision</message>"#),
        json!({"payload":{"type":"user","message":{"content":[{"type":"tool_result","content":"private"}]}}}),
        user("token=hidden"),
    ]);
    assert!(text.contains(&owner) && text.contains("decision") && text.contains("latest"));
    for excluded in ["obsolete", " old", "private", "hidden"] {
        assert!(!text.contains(excluded));
    }
    for (name, count) in [("shell", 160), ("mailbox_post", 1500), ("memory_write", 1500)] {
        let event = json!({"payload":{"type":"assistant","message":{"content":[
            {"type":"tool_use","name":name,"input":{"text":"я".repeat(2000)}},
            {"type":"text","text":"a".repeat(3000)}]}}});
        let text = cut(&[event]);
        assert_eq!(text.matches('я').count(), count);
        assert!(text.contains(&"a".repeat(2500)) && !text.contains(&"a".repeat(2501)));
    }
    assert_eq!(cut(&[user(&"ю".repeat(4000))]).matches('ю').count(), 3000);
}

#[test]
fn a_cut_keeps_the_owner_and_the_newest_words_that_fit() {
    let user = |text: String| json!({"payload":{"type":"user","message":{"content":text}}});
    let mut events = vec![user(r#"<cited author="user">the oldest wish</cited>"#.into())];
    assert!(wants_more(&cut(&events)));
    events.extend((0..100).map(|n| user(format!("letter {n} {}", "я".repeat(2000)))));
    let text = cut(&events);
    assert!(text.starts_with("OWNER:\nthe oldest wish\n") && text.contains("letter 99 "));
    assert!(!text.contains("letter 1 ") && text.chars().count() <= CUT_CHARS, "{}", text.chars().count());
    assert!(!wants_more(&text));
    let summary = cut(&[user("This session is being continued from before".into())]);
    assert!(!wants_more(&summary), "older events are already summed up");
}


#[test]
fn account_price_catalog_is_used_when_no_rate_is_configured() {
    let catalog = json!({"models":{"anthropic/claude-opus-5":{"models_dev":{"model":{"cost":
        {"input":4,"output":20,"cache_write":7,"cache_read":0.4}}}}}});
    assert_eq!(prices(&Value::Null, &catalog, "claude-opus-5"), Some((7., 0.4)));
    assert_eq!(prices(&Value::Null, &catalog, "unknown"), None);
}
