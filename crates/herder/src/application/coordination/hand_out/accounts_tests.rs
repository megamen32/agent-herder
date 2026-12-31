use super::*;
use serde_json::json;

#[test]
fn only_the_current_model_counts_once() {
    let run = json!({"dispatch":{
        "new":{"hand_out_item":["a","one"],"model":"p/b","dispatched_at":9},
        "old":{"hand_out_item":["a","one"],"model":"q/c","dispatched_at":2}
    }});
    let models =
        serde_json::from_value(json!({"byMark":false,"accountParallel":{"shared":1,"second":1}})).unwrap();
    let mut slots = Slots::new(
        &models,
        json!({"p/a":{"accounts":{"shared":{}}},
        "p/b":{"accounts":{"shared":{}}},"p/side/a":{"accounts":{"second":{}}},
        "q/c":{"accounts":{"second":{}}}}),
        0,
    );
    for ask in current(std::iter::once(&run)).into_values() {
        slots.charge(ask.model);
    }
    for (route, wanted) in [
        (vec!["p/a", "p/b"], None),
        (vec!["p/a", "q/c"], Some(vec!["q/c"])),
        (vec!["q/c", "p/a", "unknown"], Some(vec!["q/c", "unknown"])),
        (vec!["p/side/a"], Some(vec!["p/side/a"])),
        (vec!["unknown"], Some(vec!["unknown"])),
        (vec!["@dot"], Some(vec!["@dot"])),
        (vec!["@dot", "p/a"], None),
        (vec!["@dot", "p/a", "q/c"], Some(vec!["@dot", "q/c"])),
    ] {
        assert_eq!(slots.fitting(places(&route), &WorkerModels::default(), false), wanted.map(|w| places(&w)), "{route:?}");
    }
    slots.take(&places(&["@dot", "q/c"]));
    assert_eq!(slots.fitting(places(&["@dot", "q/c"]), &WorkerModels::default(), false), None);
}

#[test]
fn dedicated_accounts_use_separate_slots_and_skip_a_denied_login() {
    let models = serde_json::from_value(json!({"accountParallel":{"one":1,"two":1}})).unwrap();
    let mut slots = Slots::new(&models, json!({
        "dedicated/old/g":{"accountUnavailable":"auth","accounts":{"old":{}}},
        "dedicated/one/g":{"accounts":{"one":{}}},
        "dedicated/two/g":{"accounts":{"two":{}}},
    }), 0);
    let route = || places(&["dedicated/old/g", "dedicated/one/g", "dedicated/two/g"]);
    let first = slots.fitting(route(), &WorkerModels::default(), false).unwrap();
    assert_eq!(first, places(&["dedicated/one/g", "dedicated/two/g"]));
    slots.take(&first);
    assert_eq!(slots.fitting(route(), &WorkerModels::default(), false), Some(places(&["dedicated/two/g"])));
}

#[test]
fn a_place_that_refused_the_sign_in_is_passed_over_for_an_hour() {
    let auth = r#"OpenCode turn reported an error: {"cause":"auth","httpStatus":401}"#;
    let row = |model: &str, instance: Value, error: &str, at: u64, item: &str| {
        json!({"model":model,"instance":instance,"last_error":error,"failed_at":at,"hand_out_item":["t",item]})
    };
    let run = json!({"dispatch":{
        "a":row("p/a", json!("fixture"), auth, 5_000, "late"),
        "b":row("p/a", json!("fixture"), auth, 2_000, "first"),
        "c":row("p/b", json!(null), "invalid_request 400", 4_000, "bad"),
        "d":row("p/c", json!(null), auth, 0, "old"),
        "e":{"model":"p/d","last_error":auth,"hand_out_item":["t","unstamped"]},
    }});
    let now = REFUSED_MS + 1_000;
    let found = refused(std::iter::once(&run), &WorkerModels::default(), now);
    assert_eq!(found, vec![Refused {
        scope: SignInScope::Instance("fixture".into()), topic: Some("t".into()),
        item: Some("first".into()), since_ms: 2_000, last_ms: 5_000,
    }]);
    let slots = Slots { refused: found, ..Slots::default() };
    for route in [vec!["p/a", "p/b"], vec!["p/a"], vec!["@dot", "p/a"], vec!["p/c", "p/d"]] {
        assert!(slots.fitting(places(&route), &WorkerModels::default(), false).is_none(), "{route:?}");
    }
    let other = Place { instance: "elsewhere".into(), model: Some("p/a".into()), members: vec![] };
    assert_eq!(slots.fitting(vec![other.clone()], &WorkerModels::default(), false), Some(vec![other]));
    assert!(refused(std::iter::once(&run), &WorkerModels::default(), 2_000 + REFUSED_MS + 5_000).is_empty());
}

#[test]
fn worker_start_401_pauses_the_instance_until_an_authenticated_answer_or_timeout() {
    let auth = r#"Error: {"kind":"auth","message":"sign-in refused: 401"}"#;
    let mut run = json!({"dispatch": {
        "refused": {"instance":"fixture","model":"p/a","last_error":auth,
                    "failed_at":200,"hand_out_item":["t","first"]},
        "other_failure": {"instance":"fixture","model":"p/b","dispatched_at":240,
                          "failed_at":250,"last_error":"quota"},
        "old_answer": {"instance":"fixture","model":"p/b","dispatched_at":100}
    }, "journal": {
        "old_answer":{"ok":true,"value":"done"},
        "other_failure":{"ok":false,"error":"quota"}
    }});
    let models = WorkerModels::default();
    let paused = |run: &Value, now| Slots { refused: refused(std::iter::once(run), &models, now), ..Slots::default() };
    let alternate = Place { instance: "alternate".into(), model: Some("p/a".into()), members: vec![] };
    let mut route = places(&["p/a", "p/b"]);
    route.push(alternate.clone());
    assert_eq!(paused(&run, 300).fitting(route.clone(), &models, false), Some(vec![alternate]));
    assert_eq!(paused(&run, 300).fitting(places(&["p/b"]), &models, false), None);
    assert_eq!(paused(&run, 200 + REFUSED_MS).fitting(route.clone(), &models, false), Some(route.clone()));

    run["dispatch"]["recovered"] = json!({"instance":"fixture","model":"p/b","dispatched_at":260});
    run["journal"]["recovered"] = json!({"ok":true,"value":"done"});
    assert_eq!(paused(&run, 300).fitting(route.clone(), &models, false), Some(route));
}

#[test]
fn only_places_that_share_the_declared_account_are_paused() {
    let models = WorkerModels {
        account_places: BTreeMap::from([
            ("provider/work".into(), vec!["first/work".into(), "second/work".into()]),
            ("provider/other".into(), vec!["first/other".into()]),
        ]),
        ..WorkerModels::default()
    };
    let row = |model: &str, at: u64| json!({"instance":"first","model":model,
        "failure_kind":"sign_in","failed_at":at,"hand_out_item":["project","item"]});
    let run = json!({"dispatch": {
        "first":row("work/one", 200), "repeated":row("work/two", 250),
    }});
    let fault = refused(std::iter::once(&run), &models, 300);
    assert_eq!(fault.len(), 1);
    assert_eq!(fault[0].scope, SignInScope::Account("provider/work".into()));
    assert_eq!(fault[0].since_ms, 200);
    assert!(sign_in_paused(&run, &models, "second", Some("work/three"), 300));
    assert!(!sign_in_paused(&run, &models, "first", Some("other/three"), 300));
    assert!(!sign_in_paused(&run, &models, "second", Some("work/three"), 250 + REFUSED_MS));
}

#[test]
fn an_account_with_too_many_requests_is_passed_over_for_five_minutes() {
    let full = r#"OpenCode turn reported an error: {"cause":"other","httpStatus":429,"message":"route_rate_limit_exceeded"}"#;
    let limits = json!({"p/a":{"accounts":{"side":{}}},"p/b":{"accounts":{"side":{}}},"p/main/a":{"accounts":{"main":{}}}});
    let route = || places(&["p/a", "p/b", "p/main/a"]);
    for (error, age, wanted) in [
        (full, 60_000, vec!["p/main/a"]),
        (full, RATE_MS, vec!["p/a", "p/b", "p/main/a"]),
        ("quota exhausted 429", 60_000, vec!["p/a", "p/b", "p/main/a"]),
        ("network timeout", 60_000, vec!["p/a", "p/b", "p/main/a"]),
    ] {
        let now = 10 * RATE_MS;
        let run = json!({"dispatch":{"one":{"model":"p/a","instance":"fixture","last_error":error,"failed_at":now - age}}});
        let slots = Slots { refused: refused(std::iter::once(&run), &WorkerModels::default(), now), limits: limits.clone(), ..Slots::default() };
        assert_eq!(slots.fitting(route(), &WorkerModels::default(), false), Some(places(&wanted)), "{error} {age}");
    }
    // Without known accounts only the place itself is passed over.
    let run = json!({"dispatch":{"one":{"model":"p/a","last_error":full,"failed_at":9}}});
    let slots = Slots { refused: refused(std::iter::once(&run), &WorkerModels::default(), 10), ..Slots::default() };
    assert_eq!(slots.fitting(route(), &WorkerModels::default(), false), Some(places(&["p/b", "p/main/a"])));
}

#[test]
fn a_start_goes_to_the_account_behind_the_mark_and_past_it_the_item_waits() {
    use crate::domain::limit_period::WEEK_SECONDS;
    // Half of the week has passed; an item takes 4 percent.
    let model = |account: &str, used: f64| json!({"weekLeft": 100. - used, "weekSize": 1., "weekReset": WEEK_SECONDS / 2,
        "itemPercent": 4., "accounts": {account: {}}});
    let begun = |a: f64, b: f64, urgent: bool| {
        let models = WorkerModels::default();
        let mut slots = Slots::new(&models, json!({"p/a": model("x", a), "q/b": model("y", b)}), 0);
        let mut first = Vec::new();
        while let Some(route) = slots.fitting(places(&["p/a", "q/b"]), &models, urgent).filter(|_| first.len() < 5) {
            slots.take(&route);
            first.push(route[0].model.clone().unwrap());
        }
        first
    };
    for (a, b, urgent, wanted) in [
        (45., 60., false, vec!["p/a", "p/a"]),
        (60., 45., false, vec!["q/b", "q/b"]),
        (60., 60., false, vec![]),
        (60., 60., true, vec!["p/a"; 5]),
    ] {
        assert_eq!(begun(a, b, urgent), wanted, "{a} {b} {urgent}");
    }
}

#[test]
fn an_answered_ask_is_told_from_one_still_at_work() {
    let ok = json!({"ok": true, "value": {"outcome": "done"}});
    let failed = json!({"ok": false, "error": "quota"});
    for (name, journal, second, wanted) in [
        ("just asked", json!({}), false, false),
        ("answered", json!({"one": ok}), false, true),
        ("the ask failed", json!({"one": failed}), false, false),
        ("a repair runs", json!({"one": ok}), true, false),
        ("the repair is answered", json!({"one": ok, "two": ok}), true, true),
    ] {
        let mut run = json!({"journal": journal, "dispatch": {
            "one": {"hand_out_item": ["a", "One"], "model": "p/a", "dispatched_at": 2, "awaiting_receipt": false}}});
        if second {
            run["dispatch"]["two"] = json!({"hand_out_item": ["a", "One"], "model": "p/a", "started_at": 5});
        }
        let asks = current(std::iter::once(&run));
        assert_eq!(asks[&("a", "One")].answered, wanted, "{name}");
        assert_eq!(answered(&asks).contains(&("a".into(), "one".into())), wanted, "{name}");
    }
}

#[test]
fn an_authenticated_answer_after_the_refusal_clears_the_pause() {
    let auth = r#"OpenCode turn reported an error: {"cause":"auth","httpStatus":401}"#;
    let refusal = |at: u64, item: &str| json!({"model":"p/a","instance":"oc","last_error":auth,"failed_at":at,"hand_out_item":["t",item]});
    let answered = |at: u64| json!({"model":"p/a","instance":"oc","dispatched_at":at - 10,"last_activity_at":at,"hand_out_item":["t","ok"]});
    let other_error = |at: u64| json!({"model":"p/a","instance":"oc","last_error":"invalid_request 400","failed_at":at});
    let elsewhere = |at: u64| json!({"model":"p/a","instance":"other","dispatched_at":at,"last_activity_at":at});
    let first = |at: u64, item: &str| Some((at, item.to_owned()));
    // (dispatches of the place, now, the refusal still standing: its first time and item)
    for (rows, now, wanted) in [
        (vec![refusal(1_000, "a")], 2_000, first(1_000, "a")),
        (vec![refusal(1_000, "a"), answered(1_500)], 2_000, None),
        (vec![answered(500), refusal(1_000, "a")], 2_000, first(1_000, "a")),
        (vec![refusal(1_000, "a"), answered(1_500), refusal(1_800, "b")], 2_000, first(1_800, "b")),
        (vec![refusal(1_000, "a"), refusal(1_800, "b")], 2_000, first(1_000, "a")),
        (vec![refusal(1_000, "a"), other_error(1_500)], 2_000, first(1_000, "a")),
        (vec![refusal(1_000, "a"), elsewhere(1_500)], 2_000, first(1_000, "a")),
        (vec![refusal(1_000, "a"), refusal(1_800, "b")], 1_000 + REFUSED_MS + 1, first(1_000, "a")),
        (vec![refusal(1_000, "a"), refusal(1_800, "b")], 1_800 + REFUSED_MS, None),
    ] {
        let dispatch: serde_json::Map<String, Value> = rows.iter().enumerate().map(|(n, row)| (n.to_string(), row.clone())).collect();
        let journal: serde_json::Map<String, Value> = dispatch.iter().filter(|(_, row)| row["last_activity_at"].is_number())
            .map(|(key, _)| (key.clone(), json!({"ok":true,"value":"done"}))).collect();
        let run = json!({ "dispatch": dispatch, "journal": journal });
        let found: Vec<_> = refused(std::iter::once(&run), &WorkerModels::default(), now)
            .into_iter()
            .filter(|refusal| refusal.scope == SignInScope::Instance("oc".into()))
            .map(|refusal| (refusal.since_ms, refusal.item.unwrap_or_default()))
            .collect();
        assert_eq!(found, wanted.into_iter().collect::<Vec<_>>(), "{rows:?} at {now}");
    }
}

#[test]
fn a_nearly_used_short_window_gives_the_item_to_the_next_place() {
    let now = 1_000_000;
    let session = |used: f64, reset: Option<i64>, seen: Option<i64>| json!({"session": {"used": used, "resetAt": reset, "seenAt": seen}});
    let free = json!({});
    let at = |used| session(used, Some(now + 3600), Some(now - 60));
    let week_full = json!({"weekLeft": 0.0, "session": {"used": 10.0, "resetAt": now + 3600, "seenAt": now - 60}});
    let route = ["p/a", "q/b"];
    for (name, first, second, wanted) in [
        ("under", at(89.), free.clone(), Some(vec!["p/a", "q/b"])),
        ("over", at(91.), free.clone(), Some(vec!["q/b"])),
        ("reset already past", session(99., Some(now - 1), Some(now - 60)), free.clone(), Some(vec!["p/a", "q/b"])),
        ("reset unknown", session(91., None, Some(now - 60)), free.clone(), Some(vec!["q/b"])),
        ("unknown", free.clone(), free.clone(), Some(vec!["p/a", "q/b"])),
        ("never seen", session(99., Some(now + 3600), None), free.clone(), Some(vec!["p/a", "q/b"])),
        ("stale", session(99., Some(now + 3600), Some(now - SHORT_WINDOW_FRESH_S - 1)), free.clone(), Some(vec!["p/a", "q/b"])),
        ("only the week full", week_full, free.clone(), Some(vec!["p/a", "q/b"])),
        ("two accounts over", at(91.), at(95.), None),
        ("two accounts, the second over", at(50.), at(95.), Some(vec!["p/a"])),
    ] {
        let limits = json!({"p/a": {"accounts": {"one": first}}, "q/b": {"accounts": {"two": second}}});
        let slots = Slots { limits, now, ..Slots::default() };
        assert_eq!(slots.fitting(places(&route), &WorkerModels::default(), false), wanted.map(|w| places(&w)), "{name}");
    }
}

fn places(names: &[&str]) -> Vec<Place> {
    let place = |name: &&str| match name.strip_prefix('@') {
        Some(member) => Place { instance: String::new(), model: None, members: vec![member.into()] },
        None => Place { instance: "fixture".into(), model: Some((*name).into()), members: vec![] },
    };
    names.iter().map(place).collect()
}
