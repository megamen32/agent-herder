//! The answers below have the shape the live providers gave on 25.12.2026.
use super::*;
use serde_json::json;

fn answer(status: u16, body: Value) -> Result<Answer, Lost> {
    Ok(Answer { status, retry_after_ms: None, body })
}

#[test]
fn only_an_answer_that_rules_out_a_spent_reset_is_a_refusal() {
    let outcome = |answer| claimed(answer).unwrap_err();
    let refused = |outcome| matches!(outcome, Outcome::Refused(_));
    for status in [401, 403, 404, 429] {
        assert!(refused(outcome(answer(status, json!({})))), "{status}");
    }
    assert!(refused(outcome(Err(Lost::Unsent))));
    for lost in [Err(Lost::Unanswered), answer(502, json!({})), answer(200, Value::Null)] {
        assert!(matches!(outcome(lost), Outcome::Unknown(_)));
    }
}

#[test]
fn a_failed_reading_keeps_the_pause_the_provider_asked_for() {
    let busy = Ok(Answer { status: 429, retry_after_ms: Some(3_191_000), body: Value::Null });
    assert_eq!(listed(busy), Err(Failure { reason: "rate_limited".into(), retry_after_ms: Some(3_191_000) }));
    assert_eq!(listed(answer(401, json!({}))), Err(Failure::new("auth")));
}

#[test]
fn claude_grants() {
    let grant = |left: u32, clears: Value| {
        json!({"cedar_ember": {"eligible": true, "grants": [{"id": "full-reset-2612", "resets_total": 1,
            "resets_left": left, "ends_at": "2026-12-25T07:59:00Z", "clears": clears}]}})
    };
    let read = |body: Value| claude::parse(&body).unwrap().resets;
    let all = read(grant(1, json!(["five_hour", "seven_day", "seven_day_overage_included"])));
    assert_eq!((all[0].window.as_str(), all[0].left), ("full", 1));
    assert_eq!(all[0].expires_at_ms, Some(1_798_185_540_000));
    assert_eq!(read(grant(1, json!(["seven_day_overage_included"])))[0].window, "model");
    assert!(read(grant(0, json!([]))).is_empty(), "a used grant is not offered again");
    assert!(read(json!({"five_hour": {}})).is_empty());
    let old = json!({"cedar_ember": {"eligible": false, "ineligible_reason": "cli_version"}});
    assert_eq!(claude::parse(&old), Err(Failure::new("client_version")));
    for (result, expected) in [
        ("reset", Outcome::Done),
        ("already_used", Outcome::Done),
        ("not_limited", Outcome::Refused("not_limited".into())),
        ("unavailable", Outcome::Unknown("unavailable".into())),
    ] {
        assert_eq!(claude::outcome(&json!({"result": result})), expected);
    }
}

#[test]
fn codex_credits() {
    let body = json!({"available_count": 1, "credits": [
        {"id": "c1", "status": "available", "expires_at": "2026-12-30T00:00:00Z"},
        {"id": "c2", "status": "redeemed", "expires_at": "2026-12-30T00:00:00Z"}]});
    let resets = codex::parse(&body).unwrap().resets;
    assert_eq!((resets.len(), resets[0].id.as_str()), (1, "c1"));
    assert!(codex::parse(&json!({})).is_err());
    assert_eq!(codex::outcome(&json!({"code": "reset"})), Outcome::Done);
    assert_eq!(codex::outcome(&json!({"code": "no_credit"})), Outcome::Gone("no_credit".into()));
    assert!(matches!(codex::outcome(&json!({"code": "nothing_to_reset"})), Outcome::Refused(_)));
}

/// Two credits that expire together: after one is spent the other must stay a
/// use of its own, not take the name of the spent one.
#[test]
fn omniroute_credits_that_expire_together_are_spent_one_by_one() {
    use crate::application::limit_resets::plan::units;
    let read = |tokens: &[&str]| {
        let credits: Vec<_> = tokens
            .iter()
            .map(|token| json!({"selectionToken": token, "expiresAt": "2026-12-30T00:00:00Z"}))
            .collect();
        omniroute::parse(&json!({"ok": true, "credits": credits})).unwrap().resets
    };
    let keys = |tokens: &[&str]| units("a", &read(tokens), 0).into_iter().map(|unit| unit.key).collect::<Vec<_>>();
    let both = keys(&["one", "two"]);
    assert_eq!(both, keys(&["three", "four"]), "a new token is the same credit");
    assert_eq!(keys(&["two"]), both[1..]);
    assert_eq!(read(&["two"])[0].claim, json!({"selection": "two"}));
}

#[test]
fn zai_cards() {
    let body = json!({"code": 200, "success": true, "data": {"customerId": 77, "fiveHourResets": [],
        "weekResets": [{"recordId": 5, "grantType": "GLOBAL", "expireTime": "2026-12-27 23:59:59", "available": true},
                       {"recordId": 6, "expireTime": "2026-12-28 23:59:59", "available": false}]}});
    let reading = zai::parse(&body).unwrap();
    assert_eq!(reading.owner.as_deref(), Some("zai:77"));
    assert_eq!(reading.resets.len(), 1);
    // 27.12 18:59:59 in Moscow.
    assert_eq!(reading.resets[0].expires_at_ms, Some(1_798_387_199_000));
    assert_eq!(reading.resets[0].claim, json!({"resetType": "WEEK", "recordId": 5, "grantType": "GLOBAL"}));
    let dead = json!({"code": 1000, "msg": "身份验证失败。", "success": false});
    assert_eq!(zai::parse(&dead), Err(Failure::new("auth")));
    assert_eq!(zai::outcome(&dead), Outcome::Refused("auth".into()));
    assert_eq!(zai::outcome(&json!({"success": true})), Outcome::Done);
}

#[test]
fn minimax_cards() {
    let body = json!({"cards": [{"card_id": "m1", "expire_time": 1_798_387_199_000_i64, "source_type": 2,
        "out_biz_no": "b1"}], "total": 1, "base_resp": {"status_code": 0}});
    let resets = minimax::parse(&body).unwrap().resets;
    assert_eq!(resets[0].claim, json!({"source_type": 2, "out_biz_no": "b1"}));
    let signed_out = json!({"base_resp": {"status_code": 1004, "status_msg": "not login"}});
    assert_eq!(minimax::parse(&signed_out), Err(Failure::new("login_expired")));
    for (word, expected) in [
        ("REPLAYED", Outcome::Done),
        ("NOT_FOUND", Outcome::Gone("NOT_FOUND".into())),
        ("LOCK_BUSY", Outcome::Refused("LOCK_BUSY".into())),
        ("ODD", Outcome::Unknown("ODD".into())),
    ] {
        assert_eq!(minimax::outcome(&json!({"outcome": word})), expected);
    }
}
