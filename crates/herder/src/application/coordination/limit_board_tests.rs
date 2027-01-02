use super::*;

const NOW: i64 = 1_800_000_000;
const DAY: i64 = 86400;

fn plans() -> Value {
    json!([
        {"provider":"glm","state":"unknown","error_class":"auth","windows":[],
         "accounts":[{"backend_id":"key-closed","state":"unknown","error_class":"auth","windows":[]}]},
        {"provider":"minimax","windows":[
            {"window":"interval","used_percent":6,"reset_at":NOW + 3600,"model":"a"},
            {"window":"weekly","used_percent":44,"reset_at":NOW + 3 * DAY,"model":"a"},
            {"window":"weekly","used_percent":51,"reset_at":NOW + 3 * DAY,"model":"b"}]},
        {"provider":"codex","accounts":[
            {"backend_id":"key-main","plan_type":"pro","reset_at":NOW + DAY,"windows":[
                {"window":"secondary_window","limit_window_seconds":604800,"used_percent":20,"reset_at":NOW + DAY},
                {"window":"primary_window","limit_window_seconds":18000,"used_percent":5,"reset_at":NOW + 3600}]},
            {"backend_id":"key-side","state":"unknown","error_class":"timeout","windows":[]}]},
        {"provider":"claude","windows":[{"window":"weekly","used_percent":50,"reset_at":NOW + DAY / 2}]},
        {"provider":"opencodex","windows":[{"window":"weekly","used_percent":1}]}
    ])
}

fn limits() -> Value {
    json!({"zai-coding-plan/glm-5.4":{"accounts":{"key-closed":{"name":null}}},
           "opencodex/gpt-6-luna":{"accounts":{"key-main":{"name":"pro"},"key-side":{"name":null}}}})
}

fn subscriptions(plans: &Value, limits: &Value, account_plans: &BTreeMap<String, String>, names: &[(String, i64)], now: i64) -> Vec<Value> {
    entries(plans, limits, account_plans, names, &Names::default(), now).into_iter().map(|(entry, _)| entry).collect()
}

/// The owner's names, a week apart from the reading and some seconds off.
fn named() -> Vec<(String, i64)> {
    vec![("maha".into(), NOW + DAY - 604_800 + 3), ("pro100".into(), NOW + DAY + 151)]
}

#[test]
fn every_subscription_by_a_name_a_person_understands() {
    let subs = subscriptions(&plans(), &limits(), &BTreeMap::new(), &named(), NOW);
    let rows: Vec<_> = subs
        .iter()
        .map(|s| (s["title"].as_str().unwrap(), s["account"].as_str(), s["known"].as_bool().unwrap()))
        .collect();
    // The closed GLM account without a plan is left out; the unread Codex account stays.
    assert_eq!(rows, [
        ("MiniMax", None, true),
        ("ChatGPT", Some("maha"), true),
        ("ChatGPT", None, false),
        ("Claude", None, true),
    ]);
    assert_eq!((subs[1]["accountId"].as_str(), subs[2]["reason"].as_str()), (Some("codex:maha"), Some("Провайдер сейчас не ответил")));
    let minimax = &subs[0]["windows"];
    assert_eq!(minimax[0]["name"], "Окно 5 ч");
    assert_eq!(minimax[1]["name"], "Неделя");
    assert_eq!(minimax[1]["usedPercent"], 51.);
    let codex = &subs[1];
    assert_eq!(codex["plan"], "pro");
    assert_eq!(codex["windows"][0]["periodSeconds"], 18000);
    assert_eq!(codex["windows"][1]["passedPercent"], 85.7);
    assert_eq!(codex["windows"][1]["caption"], "Сейчас: 7-й день из 7");
    assert!(subs[2]["windows"].as_array().unwrap().is_empty());
}

#[test]
fn a_closed_account_with_a_plan_stays_listed() {
    let subs = subscriptions(&plans(), &limits(), &BTreeMap::from([("key-closed".into(), "max".into())]), &named(), NOW);
    assert_eq!(subs[0]["title"], "GLM");
    assert_eq!(subs[0]["plan"], "max");
    // The route of a model is no name of an account.
    assert!(subs[0]["account"].is_null());
    assert_eq!(subs[0]["known"], false);
}

#[test]
fn one_line_on_top_in_plain_words() {
    let bar = |used: f64, reset: i64| mark(used, period(Some(NOW + reset), Some(crate::domain::limit_period::WEEK_SECONDS), None, NOW), NOW);
    let sub = |title: &str, bars: Vec<Value>| json!({"title":title,"account":null,"windows":bars});
    for (subs, expected) in [
        (vec![sub("Claude", vec![bar(50., DAY / 2)])], "Claude отстаёт: прошло 93 % недели, потрачено 50 %"),
        (vec![sub("Claude", vec![bar(50., DAY / 2)]), sub("GLM", vec![bar(70., 5 * DAY)])],
            "GLM опережает время: прошло 29 % недели, потрачено 70 %"),
        (vec![sub("GLM", vec![bar(45., 7 * DAY / 2)])], "GLM идёт вровень со временем: прошло 50 % недели, потрачено 45 %"),
        (vec![sub("Claude", vec![bar(96., DAY)])], "Claude: лимит почти исчерпан, потрачено 96 % недели"),
        (vec![sub("Claude", vec![mark(10., None, NOW)])], "Сколько времени прошло, неизвестно: подписки не сообщили дату сброса"),
        (vec![], "Подписки пока не прочитаны"),
    ] {
        assert_eq!(headline(&subs), expected);
    }
}

#[test]
fn accounts_on_the_settings_page_carry_their_weekly_mark() {
    let mut limit = json!({"accounts":{"a":{"weekLeft":50,"weekReset":NOW + DAY / 2},"b":{"name":null}}});
    with_account_marks(&mut limit, NOW);
    assert_eq!(limit["accounts"]["a"]["weekMark"]["passedPercent"], 92.9);
    assert_eq!(limit["accounts"]["a"]["weekMark"]["usedPercent"], 50.);
    assert!(limit["accounts"]["b"]["weekMark"].is_null());
    // A held reset herder spends tomorrow cuts the week of account `c` short of its date: 2 of 3 days, not 2 of 7.
    let mut limit = json!({"accounts":{"c":{"weekLeft":50,"weekReset":NOW + 5 * DAY,"weekSpendAt":NOW + DAY}}});
    with_account_marks(&mut limit, NOW);
    assert_eq!(limit["accounts"]["c"]["weekMark"]["passedPercent"], 66.7);
    assert_eq!(limit["accounts"]["c"]["weekMark"]["endAt"], NOW + DAY);
}

#[test]
fn a_failed_look_keeps_the_last_reading_for_an_hour() {
    let read = |at: i64, reset: i64| json!([{"provider":"minimax","state":"reported",
        "accounts":[{"backend_id":"omni-1","windows":[{"window":"weekly","used_percent":4,"reset_at":reset}]}],
        "windows":[{"window":"weekly","used_percent":4,"reset_at":reset}],"observed_ms":at * 1000}]);
    let failed = json!([{"provider":"minimax","error_class":"auth","windows":[],"accounts":[]}]);
    // A look that fails keeps what the look before it saw, again and again.
    let old = read(NOW - 180, NOW + DAY);
    let kept = with_last_known(failed.clone(), &old, NOW);
    assert_eq!(kept, old);
    assert_eq!(with_last_known(failed.clone(), &kept, NOW + 3000), old);
    for (old, why) in [
        (read(NOW - 3700, NOW + DAY), "too long ago"),
        (read(NOW - 180, NOW - 1), "a new period has begun"),
        (json!(null), "nothing was seen before"),
    ] {
        assert_eq!(with_last_known(failed.clone(), &old, NOW), failed, "{why}");
    }
    // A look that succeeds wins.
    let new = read(NOW, NOW + 2 * DAY);
    assert_eq!(with_last_known(new.clone(), &read(NOW - 180, NOW + DAY), NOW), new);
}

#[test]
fn every_named_key_is_listed_and_only_its_owner_sees_the_mail() {
    let plans = json!([{"provider":"glm","accounts":[
        {"backend_id":"key-1","name":"big","plan_type":"max","windows":[{"window":"CREDIT_LIMIT","used_percent":7,"reset_at":NOW + DAY}]},
        {"backend_id":"key-2","name":"small","error_class":"auth","windows":[]},
        {"backend_id":"key-3","error_class":"no_active_plan","windows":[]}]}]);
    let own = Names {
        emails: BTreeMap::from([("glm/direct".into(), BTreeMap::from([("glm:key-1".into(), "me@mail.example".into())]))]),
        aliases: BTreeMap::from([("glm:key-1".into(), "Главный".into())]),
    };
    let page = board(&plans, &Value::Null, &BTreeMap::new(), &[], &own, &SwitchedOff::default(), NOW);
    let rows: Vec<_> = page["subscriptions"].as_array().unwrap().iter().map(|s| (s["account"].as_str(), s["reason"].as_str())).collect();
    assert_eq!(rows, [(Some("Главный"), None), (Some("small"), Some("Ключ больше не подходит"))]);
    assert!(!page.to_string().contains('@'));
    assert_eq!(accounts(&plans, &[], &own, NOW)[0], json!({"id":"glm:key-1","title":"GLM","name":"big","alias":"Главный","email":"me@mail.example"}));
}

#[test]
fn a_switched_off_account_leaves_the_bars_and_the_line_on_top() {
    let plans = json!([{"provider":"codex","accounts":[
        {"backend_id":"key-main","plan_type":"pro","windows":[{"window":"weekly","used_percent":96,"reset_at":NOW + DAY}]},
        {"backend_id":"key-side","plan_type":"prolite","windows":[{"window":"weekly","used_percent":10,"reset_at":NOW + DAY}]}]}]);
    let own = Names { aliases: BTreeMap::from([("codex:key-main".into(), "Главный".into())]), ..Names::default() };
    let on = board(&plans, &Value::Null, &BTreeMap::new(), &[], &own, &SwitchedOff::default(), NOW);
    assert_eq!(on["subscriptions"].as_array().unwrap().len(), 2);
    assert!(on["headline"].as_str().unwrap().contains("Главный") && on["off"].as_array().unwrap().is_empty());
    let off = SwitchedOff::read(Some(&json!({ "accounts": ["codex:key-main"] })));
    let page = board(&plans, &Value::Null, &BTreeMap::new(), &[], &own, &off, NOW);
    let rows: Vec<_> = page["subscriptions"].as_array().unwrap().iter().map(|s| s["accountId"].as_str().unwrap()).collect();
    assert_eq!(rows, ["codex:key-side"]);
    assert_eq!(page["off"], json!([{"id":"codex:key-main","title":"ChatGPT","account":"Главный"}]));
    let line = page["headline"].as_str().unwrap();
    assert!(!line.contains("Главный"));
}

#[test]
fn one_account_that_fails_keeps_its_last_reading_beside_the_others() {
    let row = |id: &str, plan: &str, used: i64, reset: i64| json!({"backend_id":id,"plan_type":plan,
        "windows":[{"window":"weekly","used_percent":used,"reset_at":reset}]});
    let plans = |rows: Vec<Value>| json!([{"provider":"codex","accounts":rows}]);
    let side = || row("side", "prolite", 10, NOW + DAY);
    let refused = json!({"backend_id":"main","plan_type":null,"error_class":"auth","windows":[]});
    let old = |at: i64, reset: i64| stamped(plans(vec![row("main", "pro", 3, reset), side()]), at);
    let used = |plans: &Value| -> Vec<(String, Option<i64>)> {
        plans[0]["accounts"].as_array().unwrap().iter()
            .map(|a| (a["backend_id"].as_str().unwrap().to_owned(), a["windows"][0]["used_percent"].as_i64())).collect()
    };
    let main = |used| ("main".to_owned(), used);
    let other = ("side".to_owned(), Some(10));
    for (new, old, expected, why) in [
        (vec![refused.clone(), side()], old(NOW - 180, NOW + DAY), vec![main(Some(3)), other.clone()], "refused"),
        (vec![side()], old(NOW - 180, NOW + DAY), vec![other.clone(), main(Some(3))], "missing"),
        (vec![row("main", "pro", 4, NOW + DAY), side()], old(NOW - 180, NOW + DAY), vec![main(Some(4)), other.clone()], "answered"),
        (vec![refused.clone(), side()], old(NOW - 3700, NOW + DAY), vec![main(None), other.clone()], "too long ago"),
        (vec![refused.clone(), side()], old(NOW - 180, NOW - 1), vec![main(None), other.clone()], "a new period has begun"),
        (vec![row("new", "pro", 5, NOW + DAY), side()], old(NOW - 180, NOW + DAY), vec![("new".into(), Some(5)), other.clone()], "another id of the same plan"),
    ] {
        assert_eq!(used(&with_last_known(stamped(plans(new), NOW), &old, NOW)), expected, "{why}");
    }
    // The age counts from the reading itself, not from the look that kept it.
    let kept = with_last_known(stamped(plans(vec![refused.clone(), side()]), NOW), &old(NOW - 3000, NOW + DAY), NOW);
    let later = with_last_known(stamped(plans(vec![refused, side()]), NOW + 900), &kept, NOW + 900);
    assert_eq!(used(&later), vec![main(None), other]);
    // A window that names its own time keeps it: limit files can be old already.
    let mut filed = row("main", "pro", 3, NOW + DAY);
    filed["windows"][0]["observed_ms"] = json!((NOW - 3000) * 1000);
    let filed = stamped(plans(vec![filed, side()]), NOW);
    assert_eq!(filed[0]["accounts"][0]["observed_ms"], json!((NOW - 3000) * 1000));
    assert_eq!(filed[0]["accounts"][1]["observed_ms"], json!(NOW * 1000));
}

#[test]
fn only_definitive_denials_exclude_an_account() {
    for (reason, denied) in [("auth", true), ("no_active_plan", true), ("insufficient_balance", true), ("timeout", false)] {
        assert_eq!(unavailable_reason(&json!({"error_class":reason})).is_some(), denied);
    }
}

#[test]
fn an_account_refused_now_keeps_its_bars_but_gets_no_work() {
    let main = |class: Value, windows: Value| json!([{"provider":"codex","accounts":[{"backend_id":"main","error_class":class,"windows":windows}]}]);
    let bars = json!([{"window":"weekly","used_percent":3,"reset_at":NOW + DAY}]);
    let mut old = stamped(main(json!(null), bars.clone()), NOW - 180);
    old[0]["windows"] = bars;
    old[0]["observed_ms"] = json!((NOW - 180) * 1000);
    let account = |plans: &Value| plans[0]["accounts"][0].clone();
    let refused = with_last_known(main(json!("auth"), json!([])), &old, NOW);
    assert_eq!(account(&refused)["windows"][0]["used_percent"], 3);
    assert_eq!(unavailable_reason(&account(&refused)), Some("auth"));
    // The refusal is not remembered: a look that only timed out says nothing about access.
    let silent = with_last_known(main(json!("timeout"), json!([])), &refused, NOW + 60);
    assert_eq!(account(&silent)["windows"][0]["used_percent"], 3);
    assert_eq!(unavailable_reason(&account(&silent)), None);
    // The same beside an account that did answer.
    let two = |mut plans: Value| { plans[0]["accounts"].as_array_mut().unwrap().push(json!({"backend_id":"side","plan_type":"prolite","windows":[{"window":"weekly","used_percent":10,"reset_at":NOW + DAY}]})); stamped(plans, NOW) };
    let beside = with_last_known(two(main(json!("auth"), json!([]))), &old, NOW);
    assert_eq!(account(&beside)["windows"][0]["used_percent"], 3);
    assert_eq!(unavailable_reason(&account(&beside)), Some("auth"));
}

fn weekly_tokens_for_display(sub: &Value, rates: &Value, now: i64) -> Option<Value> {
    let (used, _) = weekly_bar(sub["windows"].as_array()?, now)?;
    weekly_tokens(sub, rates, now, used, &Value::Null)
}

fn measured_rate(model: &str, rate: f64) -> Value {
    json!({"model":model,"level":"good","estimated":false,"tokensPerPercent":rate})
}

#[test]
fn tokens_left_uses_only_week_and_exact_account_and_keeps_model_versions() {
    let source = plans();
    let reading = read_weekly(&source, NOW);
    let rates = json!([
        {"accountId":"codex:another","models":[measured_rate("gpt-6.2-sol",999999.)]},
        {"accountId":"codex:maha","models":[
            measured_rate("gpt-6.2-sol",12345.),
            measured_rate("gpt-6.3-astra",6137.),
            {"model":"thin","level":"none","estimated":false,"tokensPerPercent":100},
            {"model":"by-price","level":"rough","estimated":true,"tokensPerPercent":100},
        ]}
    ]);
    let result = board_with_rates(&source, &limits(), &BTreeMap::new(), &named(),
        &Names::default(), NOW, WeeklyEstimates { rates: &rates, read: &reading, medium_costs: &Value::Null });
    let subs = result["subscriptions"].as_array().unwrap();
    let account = subs.iter().find(|s| s["accountId"] == "codex:maha").unwrap();
    assert_eq!(account["left"], json!([
        {"model":"gpt-6.2-sol","tokens":990000.},
        {"model":"gpt-6.3-astra","tokens":490000.},
    ]));
    assert!(subs.iter().filter(|s| s["accountId"] != "codex:maha")
        .all(|s| s.get("left").is_none()));
}

#[test]
fn switched_off_accounts_leave_weekly_estimates_and_targets_of_other_accounts_intact() {
    let source = plans();
    let reading = read_weekly(&source, NOW);
    let weeks = target_weeks(&source, NOW);
    let targets = Targets::default();
    let rates = json!([{"accountId":"codex:maha","models":[measured_rate("fixture-model",100.)]}]);
    let weekly = WeeklyBoard {
        estimates: WeeklyEstimates { rates: &rates, read: &reading, medium_costs: &Value::Null },
        targets: Some((&targets, &weeks)),
    };
    let page = |off: &SwitchedOff| board_with_targets(&source, &limits(), &BTreeMap::new(),
        &named(), &Names::default(), NOW, weekly, off);
    let on = page(&SwitchedOff::default());
    let rows = on["subscriptions"].as_array().unwrap();
    let codex = rows.iter().find(|row| row["accountId"] == "codex:maha").unwrap();
    assert_eq!(codex["left"], json!([{"model":"fixture-model","tokens":8000.}]));
    assert_eq!(codex["windows"][1]["targetControl"]["canSet"], true);
    let minimax = rows.iter().find(|row| row["title"] == "MiniMax").unwrap();
    assert_eq!(minimax["windows"][1]["targetControl"]["canSet"], true);

    let switched = page(&SwitchedOff::read(Some(&json!({"accounts":["codex:maha"]}))));
    let expected: Vec<_> = rows.iter().filter(|row| row["accountId"] != "codex:maha").cloned().collect();
    assert_eq!(switched["subscriptions"], json!(expected));
    assert_eq!(switched["off"], json!([{"id":"codex:maha","title":"ChatGPT","account":"maha"}]));
    assert_eq!(switched["headline"], headline(&expected));
    assert_eq!(page(&SwitchedOff::default()), on);
}

#[test]
fn items_left_use_the_exact_week_and_only_the_same_models_finished_cost() {
    let source = plans();
    let mut sol = measured_rate("gpt-6.2-sol", 12345.);
    sol["dollarsPerPercent"] = json!(2.5);
    let mut astra = measured_rate("gpt-6.3-astra", 6137.);
    astra["dollarsPerPercent"] = json!(1.);
    let rates = json!([{"accountId":"codex:maha","models":[
        sol, astra, measured_rate("no-dollar-rate", 200.)
    ]}]);
    let costs = json!({"gpt-6.2-sol": 8., "gpt-6.1-terra": 1., "no-dollar-rate": 1.});
    let result = board_with_rates(&source, &limits(), &BTreeMap::new(), &named(),
        &Names::default(), NOW, WeeklyEstimates {
            rates: &rates, read: &read_weekly(&source, NOW), medium_costs: &costs
        });
    let account = result["subscriptions"].as_array().unwrap().iter()
        .find(|sub| sub["accountId"] == "codex:maha").unwrap();
    assert_eq!(account["left"], json!([
        {"model":"gpt-6.2-sol","tokens":990000.,"items":25},
        {"model":"gpt-6.3-astra","tokens":490000.},
        {"model":"no-dollar-rate","tokens":16000.}
    ]));
}

#[test]
fn token_estimate_omits_missing_expired_thin_and_overflow_but_keeps_real_zero() {
    let rates = json!([{"accountId":"fixture:one","models":[
        measured_rate("valid-1",1034.),
        {"model":"rough-2","level":"rough","estimated":false,"tokensPerPercent":100.},
        measured_rate("zero-rate",0.),
        measured_rate("overflows",1e308),
        {"model":"unknown","level":"good","estimated":false,"tokensPerPercent":null},
        {"model":"no-evidence","level":"good","tokensPerPercent":100},
    ]}]);
    let account = |used: Value, reset: Value| json!({"accountId":"fixture:one","known":true,
        "windows":[{"periodSeconds":18000,"usedPercent":1,"resetAt":NOW+1},
                   {"periodSeconds":604800,"usedPercent":used,"resetAt":reset}]});
    assert_eq!(weekly_tokens_for_display(&account(json!(0),json!(NOW+DAY)), &rates, NOW).unwrap(),
        json!([{"model":"valid-1","tokens":100000.},{"model":"rough-2","tokens":10000.}]));
    assert_eq!(weekly_tokens_for_display(&account(json!(100),json!(NOW+DAY)), &rates, NOW).unwrap(),
        json!([{"model":"valid-1","tokens":0.},{"model":"rough-2","tokens":0.},
               {"model":"overflows","tokens":0.}]));
    for sub in [account(json!(0),json!(NOW)), account(json!(0),Value::Null),
                account(Value::Null,json!(NOW+DAY)), account(json!(-1),json!(NOW+DAY)),
                json!({"accountId":"fixture:one","known":true,"windows":[{"periodSeconds":18000,"usedPercent":1,"resetAt":NOW+1}]}),
                json!({"accountId":"fixture:two","known":true,"windows":[{"periodSeconds":604800,"usedPercent":1,"resetAt":NOW+1}]})] {
        assert!(weekly_tokens_for_display(&sub, &rates, NOW).is_none());
    }
    assert!(weekly_tokens_for_display(&account(json!(0),json!(NOW+DAY)),
        &json!([rates[0].clone(),rates[0].clone()]), NOW).is_none());
    assert_eq!(round_two_significant(0.012345), Some(0.012));
    assert_eq!(round_two_significant(999.), Some(1000.));
    assert_eq!(round_two_significant(f64::INFINITY), None);
}

#[test]
fn unread_or_mismatched_week_never_inherits_a_stale_estimate() {
    let source = plans();
    let rates = json!([{"accountId":"codex:maha","models":[measured_rate("gpt-6.2-sol",100.)]}]);
    let common = |reading: &Value| board_with_rates(&source, &limits(), &BTreeMap::new(),
        &named(), &Names::default(), NOW, WeeklyEstimates { rates: &rates, read: reading, medium_costs: &Value::Null });
    let unread = json!([]);
    assert!(common(&unread)["subscriptions"].as_array().unwrap().iter().all(|s| s.get("left").is_none()));
    let mut reading = read_weekly(&source, NOW);
    for row in reading.as_array_mut().unwrap() {
        if row["provider"] == "codex" { row["usedPercent"] = json!(21); }
    }
    assert!(common(&reading)["subscriptions"].as_array().unwrap().iter().all(|s| s.get("left").is_none()));
    // A cached pre-feature snapshot has no read evidence.
    assert!(common(&Value::Null)["subscriptions"].as_array().unwrap().iter().all(|s| s.get("left").is_none()));

    // Another account answered, so existing last-known behavior carries the
    // missing account's old bar. Only the raw read_now proves a fresh week.
    let mut failed = source.clone();
    failed[2]["accounts"][0]["windows"] = json!([]);
    failed[2]["accounts"][0]["error_class"] = json!("timeout");
    failed[2]["accounts"][1]["windows"] = json!([{
        "window":"weekly","used_percent":10,"reset_at":NOW+2*DAY
    }]);
    let read = read_weekly(&failed, NOW);
    let carried = with_last_known(stamped(failed, NOW), &stamped(source.clone(), NOW-180), NOW);
    let page = board_with_rates(&carried, &limits(), &BTreeMap::new(),
        &named(), &Names::default(), NOW, WeeklyEstimates { rates: &rates, read: &read, medium_costs: &Value::Null });
    let account = page["subscriptions"].as_array().unwrap().iter()
        .find(|s| s["accountId"]=="codex:maha").unwrap();
    assert_eq!(account["known"], true);
    assert_eq!(account["windows"][1]["usedPercent"],20.);
    assert!(account.get("left").is_none());
}

#[test]
fn raw_invalid_week_does_not_invent_an_estimate_from_clamped_bars() {
    for used in [json!(-1), json!(101), Value::Null] {
        let reading = json!([{"provider":"claude","windows":[
            {"window":"weekly","used_percent":used,"reset_at":NOW+DAY},
        ]}]);
        assert_eq!(read_weekly(&reading, NOW), json!([]));
    }
    let valid = json!([{"provider":"claude","windows":[
        {"window":"weekly","used_percent":100,"reset_at":NOW+DAY},
    ]}]);
    assert_eq!(read_weekly(&valid, NOW)[0]["usedPercent"], 100.);
}


#[test]
fn raw_weekly_exhaustion_and_underflow_are_distinct_from_display_rounding() {
    let source = |used: f64| json!([{"provider":"claude","windows":[
        {"window":"weekly","used_percent":used,"reset_at":NOW+DAY},
    ]}]);
    let near = source(99.96);
    let reading = read_weekly(&near, NOW);
    assert_eq!(reading[0]["usedPercent"], 100.);
    assert_eq!(reading[0]["rawUsedPercent"], 99.96);
    let bars = windows(&near[0], NOW);
    assert_eq!(same_read_week(&reading, "claude", "claude", &near[0], &bars, NOW), Some(99.96));

    let account = json!({"accountId":"fixture:one","known":true,"windows":bars});
    let rates = json!([{"accountId":"fixture:one","models":[
        measured_rate("normal",1000.), measured_rate("underflow",f64::from_bits(1)),
    ]}]);
    assert_eq!(weekly_tokens(&account, &rates, NOW, 99.96, &Value::Null),
        Some(json!([{"model":"normal","tokens":40.}])));
    assert_eq!(weekly_tokens(&account, &rates, NOW, 100., &Value::Null),
        Some(json!([{"model":"normal","tokens":0.},{"model":"underflow","tokens":0.}])));
    assert!(same_read_week(&reading, "claude", "claude", &source(100.)[0],
        &windows(&source(100.)[0], NOW), NOW).is_none());
    let mut old_witness=reading.clone();
    old_witness[0].as_object_mut().unwrap().remove("rawUsedPercent");
    assert!(same_read_week(&old_witness, "claude", "claude", &near[0], account["windows"].as_array().unwrap(), NOW).is_none());
    let mut exhausted=near.clone();
    exhausted[0]["windows"][0]["limit_reached"]=json!(true);
    assert_eq!(read_weekly(&exhausted, NOW)[0]["rawUsedPercent"], 100.);
    let mut duplicate=near.clone();
    duplicate[0]["windows"].as_array_mut().unwrap().push(
        json!({"window":"weekly","used_percent":40.,"reset_at":NOW+DAY}));
    assert_eq!(read_weekly(&duplicate, NOW), json!([]));
}

#[test]
fn matching_week_of_two_accounts_never_guesses_a_token_estimate() {
    let source = plans();
    let reading = read_weekly(&source, NOW);
    // Only one measured Codex row answered, but two configured names have the
    // same renewal moment. The ordinary board may pick a name; left must not.
    let names = vec![("first-fixture".into(), NOW + DAY), ("other-fixture".into(), NOW + DAY)];
    let rates = json!([
        {"accountId":"codex:first-fixture","models":[measured_rate("fixture-model",100.)]},
        {"accountId":"codex:other-fixture","models":[measured_rate("fixture-model",999.)]}
    ]);
    let result = board_with_rates(&source, &limits(), &BTreeMap::new(), &names,
        &Names::default(), NOW, WeeklyEstimates { rates: &rates, read: &reading, medium_costs: &Value::Null });
    let subs = result["subscriptions"].as_array().unwrap();
    assert!(subs.iter().any(|s| s["accountId"] == "codex:first-fixture" && s["known"] == true));
    assert!(subs.iter().all(|s| s.get("left").is_none()));
}
