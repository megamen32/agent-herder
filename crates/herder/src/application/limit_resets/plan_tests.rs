use super::*;
use serde_json::json;

fn reset(id: &str, left: u32, expires: Option<i64>) -> Reset {
    Reset { id: id.into(), window: "weekly".into(), left, expires_at_ms: expires, claim: json!({}) }
}

const END: i64 = 100 * 24 * HOUR;

#[test]
fn resets_burn_one_by_one_and_undated_ones_stay() {
    let resets = [reset("b", 2, Some(END)), reset("far", 1, Some(2 * END)), reset("none", 1, None)];
    let units = units("acc", &resets, HOUR);
    let plan: Vec<_> = units.iter().map(|unit| (unit.key.as_str(), unit.due_ms)).collect();
    assert_eq!(plan, [
        ("acc/b#2", END - HOUR - 24 * HOUR),
        ("acc/b#1", END - HOUR),
        ("acc/far#1", 2 * END - HOUR),
    ]);
}

#[test]
fn a_reset_is_spent_only_inside_its_last_hour_and_once() {
    let unit = &units("acc", &[reset("a", 1, Some(END))], HOUR)[0];
    let claim = |state, last_at_ms| Claim { state, last_at_ms, ..Claim::default() };
    let at = END - HOUR / 2;
    for (claimed, now, expected) in [
        (None, END - HOUR - 1, false),
        (None, END - HOUR, true),
        (None, END - 1, true),
        (None, END, false),
        (Some(claim(State::Done, 0)), at, false),
        (Some(claim(State::Gone, 0)), at, false),
        (Some(claim(State::Refused, at - MINUTE)), at, false),
        (Some(claim(State::Refused, at - 5 * MINUTE)), at, true),
        (Some(claim(State::Unknown, at - 5 * MINUTE)), at, true),
    ] {
        assert_eq!(spend_now(unit, claimed.as_ref(), false, now), expected, "{claimed:?} at {now}");
    }
}

#[test]
fn a_used_up_limit_spends_a_reset_before_its_time() {
    let unit = &units("acc", &[reset("a", 1, Some(END))], HOUR)[0];
    let early = END - 48 * HOUR;
    let refused = |ago| Claim { state: State::Refused, last_at_ms: early - ago, ..Claim::default() };
    assert!(spend_now(unit, None, true, early));
    assert!(!spend_now(unit, None, false, early));
    assert!(!spend_now(unit, Some(&refused(5 * MINUTE)), true, early));
    assert!(spend_now(unit, Some(&refused(HOUR)), true, early));
    assert!(!spend_now(unit, None, true, END));
}

#[test]
fn a_lost_answer_keeps_the_request_id_and_a_refusal_changes_it() {
    let first = started(None, END, 10);
    assert_eq!((first.state, first.tries), (State::Unknown, 1));
    let lost = answered(first.clone(), Outcome::Unknown("no_answer".into()));
    let refused = answered(first, Outcome::Refused("rate_limited".into()));
    let id = |claim: &Claim| request_id("acc/a#1", claim.refusals);
    assert_eq!(id(&lost), request_id("acc/a#1", 0));
    assert_ne!(id(&refused), id(&lost));
    assert_ne!(request_id("acc/a#1", 0), request_id("acc/a#2", 0));
    let shape: Vec<usize> = id(&lost).split('-').map(str::len).collect();
    assert_eq!(shape, [8, 4, 4, 4, 12]);
}

#[test]
fn only_a_lost_answer_is_settled_by_a_reading() {
    for (state, listed, now, expected) in [
        (State::Unknown, false, END - 1, State::Done),
        (State::Unknown, false, END, State::Unknown),
        (State::Unknown, true, END - 1, State::Unknown),
        (State::Refused, false, END - 1, State::Refused),
    ] {
        let mut claim = Claim { state, expires_ms: END, ..Claim::default() };
        settle_missing(&mut claim, listed, now);
        assert_eq!(claim.state, expected);
    }
}

#[test]
fn readings_are_rare_and_respect_the_pause() {
    let now = 50 * HOUR;
    let account = |read_at_ms, retry_at_ms| Account { read_at_ms, retry_at_ms, ..Account::default() };
    assert!(read_now(None, false, now));
    assert!(!read_now(Some(&account(now - HOUR, 0)), false, now));
    assert!(read_now(Some(&account(now - HOUR, 0)), true, now));
    assert!(read_now(Some(&account(now - 7 * HOUR, 0)), false, now));
    assert!(!read_now(Some(&account(0, now + 1)), true, now));
    let busy = Failure { reason: "rate_limited".into(), retry_after_ms: Some(50 * MINUTE) };
    assert_eq!(retry_at(&busy, 3, now), now + 50 * MINUTE);
    assert_eq!(retry_at(&Failure::new("auth"), 0, now), now + 30 * MINUTE);
    assert_eq!(retry_at(&Failure::new("auth"), 30, now), now + 6 * HOUR);
}
