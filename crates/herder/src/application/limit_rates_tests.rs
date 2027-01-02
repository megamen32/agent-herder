use super::*;

const NOW: i64 = 1_798_500_000_000;
const WEEK_END: i64 = 1_799_105_050;

fn plans() -> Value {
    json!([
        {"provider":"codex","accounts":[
            {"backend_id":"key-1","windows":[{"window":"primary_window","used_percent":3,"reset_at":WEEK_END}]},
            {"backend_id":"file-p","windows":[{"window":"weekly","used_percent":3,"reset_at":WEEK_END + 151}]},
            {"backend_id":"key-closed","error_class":"auth","windows":[]}]},
        {"provider":"claude","windows":[{"window":"weekly","used_percent":3,"reset_at":WEEK_END}]},
        {"provider":"glm","error_class":"auth","windows":[]}])
}

fn reading(percent: f64, reset_at: i64, day: i64) -> Reading {
    Reading { account: "codex:key-1".into(), provider: "codex".into(), plan: "pro".into(), window: "weekly".into(), period_s: 604_800,
        reset_at, percent, first_ms: NOW - day * DAY_MS, last_ms: NOW - day * DAY_MS + 60_000, prev_last_ms: None }
}

#[test]
fn only_gpt_accounts_are_named_by_the_end_of_their_week() {
    let names = [("maha".to_owned(), WEEK_END - 604_800), ("pro100".to_owned(), WEEK_END + 151)];
    let got: Vec<_> = rows(&plans(), &names).into_iter().map(|r| (r.account(), r.name)).collect();
    assert_eq!(got, [
        ("codex:key-1".to_owned(), Some("maha".to_owned())),
        ("codex:file-p".to_owned(), Some("pro100".to_owned())),
        ("claude:claude".to_owned(), None),
    ]);
}

#[test]
fn a_new_calculation_waits_for_time_and_news() {
    let old = |minutes: i64| StoredFit { account: String::new(), calculated_ms: NOW - minutes * 60_000, from_ms: 0, days: 7, steps: 20, result: Value::Null };
    for (old, change, expected) in [
        (None, 0, true),
        (Some(old(14)), NOW, false),
        (Some(old(16)), NOW - 60_000, true),
        (Some(old(16)), NOW - 17 * 60_000, false),
        (Some(StoredFit { steps: 0, ..old(14) }), 0, false),
        (Some(StoredFit { steps: 0, ..old(16) }), 0, true),
    ] {
        assert_eq!(due(old.as_ref(), change, NOW), expected);
    }
}

#[test]
fn a_longer_period_is_read_only_when_steps_are_few() {
    let step = Step { percent: 1., hours: 1., tokens: BTreeMap::new() };
    for (per_day, expected) in [(3, (7, 21)), (2, (14, 28)), (0, (28, 0))] {
        let (days, steps) = choose(|days| vec![step.clone(); (per_day * days) as usize]);
        assert_eq!((days, steps.len()), expected);
    }
}

#[test]
fn readings_of_a_former_plan_are_left_out() {
    let before = Reading { plan: "plus".into(), ..reading(50., WEEK_END, 3) };
    let unknown = Reading { plan: String::new(), ..reading(1., WEEK_END, 2) };
    let now = reading(2., WEEK_END, 1);
    assert_eq!(one_plan(vec![before, unknown.clone(), now.clone()]), [unknown, now]);
}

#[test]
fn the_line_is_cut_at_a_reset_and_begins_14_days_ago() {
    let readings = [reading(9., WEEK_END, 30), reading(10., WEEK_END, 5), reading(12., WEEK_END, 4), reading(0., WEEK_END, 3), reading(1., WEEK_END, 2)];
    let pieces: Vec<Vec<f64>> = timeline(&readings, &[], NOW).iter().map(|p| p.as_array().unwrap().iter().map(|x| x[1].as_f64().unwrap()).collect()).collect();
    assert_eq!(pieces, [vec![10., 10., 12., 12.], vec![0., 0., 1., 1.]]);
}

#[test]
fn the_model_that_takes_least_comes_first_and_measures_the_others() {
    // a: 0.1 % a dollar at $1; b: 0.05 % at $4 a million, so twice as much per token.
    let step = |i: i64| {
        let (a, b) = ((i % 5 + 1) as f64, (i * 7 % 4) as f64);
        limit_fit::Step { percent: a * 0.1 * 10. + b * 0.05 * 40., hours: 0.5,
            tokens: BTreeMap::from([("a".to_owned(), [a * 1e7, 0., 0., 0.]), ("b".to_owned(), [b * 1e7, 0., 0., 0.]), ("free".to_owned(), [1e3, 0., 0., 0.])]) }
    };
    let prices = BTreeMap::from([("a".to_owned(), [1.; 4]), ("b".to_owned(), [4.; 4]), ("free".to_owned(), [1.; 4])]);
    let fit = limit_fit::fit(&(0..40).map(step).collect::<Vec<_>>(), &prices, 1);
    let view = view(&fit);
    let row = |model: &str| view.iter().find(|r| r["model"] == model).unwrap();
    assert_eq!(view[0]["ratioTo"], Value::Null);
    assert_eq!(row("a")["accuracy"], "точно, ±0 %");
    assert_eq!(row("b")["ratioTo"], "a");
    assert!((row("b")["ratio"].as_f64().unwrap() - 2.).abs() < 0.05, "{view:?}");
    // Too little of it to measure: the common rate, and never a yardstick.
    assert_eq!((&row("free")["estimated"], &row("free")["ratioTo"]), (&json!(true), &Value::Null));
}

#[test]
fn a_provider_that_cannot_be_read_keeps_its_rates() {
    let row = |id: &str| json!({"accountId": id, "rateReadingPolicy": READING_POLICY});
    let before = json!([row("codex:maha"), row("codex:gone"), row("claude:claude"), json!({"accountId":"minimax:legacy","models":[{"ratio":1.07}]})]);
    let plans = json!([{"provider":"codex","windows":[{"window":"weekly"}]}, {"provider":"claude","windows":[]}]);
    assert_eq!(with_unread(vec![row("codex:maha")], &before, &plans), [row("codex:maha"), row("claude:claude")]);
    assert!(with_unread(vec![], &Value::Null, &plans).is_empty());
}

#[test]
fn a_link_to_the_account_does_not_prove_the_historical_plan() {
    let row = Row { provider: "codex".into(), id: "file-p".into(), name: Some("example".into()), plan: Some("prolite".into()) };
    let confirmed = Reading { account: row.account(), plan: "ProLite".into(), ..reading(5., WEEK_END, 2) };
    let old_week = format!("codex@{}", WEEK_END - 604_800);
    let unknown = Reading { account: old_week.clone(), plan: String::new(), ..reading(15., WEEK_END - 604_800, 4) };
    let different = Reading { account: old_week, plan: "pro".into(), ..reading(16., WEEK_END - 604_800, 1) };
    let supported_old = Reading { plan: "prolite".into(), ..unknown.clone() };
    let input = vec![unknown, different, confirmed.clone(), supported_old.clone()];
    let fitted = fit_readings(&row, input.clone());
    assert_eq!((fitted.readings, fitted.excluded), (vec![confirmed, supported_old], 2));
    let fitted = fit_readings(&Row { plan: None, ..row }, input);
    assert_eq!((fitted.readings, fitted.excluded), (vec![], 4));
}

#[test]
fn old_fit_cannot_be_reused_even_if_nothing_changed() {
    let mut old = StoredFit { account: "codex:file-p".into(), calculated_ms: NOW - 1000, from_ms: 0, days: 7, steps: 53,
        result: json!({"models":[{"ratio":1.07}]}) };
    let row = Row { provider: "codex".into(), id: "file-p".into(), name: Some("example".into()), plan: Some("prolite".into()) };
    assert!(!usable_fit(&old, &row));
    old.result["rateReadingPolicy"] = json!(READING_POLICY);
    old.result["fitPlan"] = json!("prolite");
    old.result["name"] = json!("example");
    assert!(usable_fit(&old, &row));
    assert!(!usable_fit(&old, &Row { name: Some("other".into()), ..row.clone() }));
    assert!(!usable_fit(&old, &Row { name: None, ..row.clone() }));
    assert!(!usable_fit(&old, &Row { plan: Some("pro".into()), ..row }));
}

#[test]
fn a_named_rate_cannot_survive_an_unverified_current_tariff() {
    let previous = json!({"accountId":"codex:example", "rateReadingPolicy": READING_POLICY,
        "verifiedPlanRequired":true, "steps":53, "outsideUse":0.1, "models":[{"ratio":1.07}]});
    let unread = json!([{"provider":"codex","accounts":[{"backend_id":"fixture","windows":[]}]}]);
    let shown = with_unread(vec![], &json!([previous.clone()]), &unread);
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0]["models"], json!([]));
    assert!(shown[0]["rateNote"].as_str().is_some_and(|note| !note.is_empty()));
    let fresh = json!([{"provider":"codex","accounts":[{"backend_id":"fixture",
        "plan_type":"another-plan","windows":[{"window":"weekly","used_percent":1}]}]}]);
    assert!(with_unread(vec![], &json!([previous]), &fresh).is_empty());
}


#[test]
fn stored_rates_use_the_current_verified_account_and_tariff() {
    let row = Row { provider:"codex".into(), id:"fixture".into(), name:Some("example".into()), plan:Some("prolite".into()) };
    let fit = StoredFit {
        account: row.account(), calculated_ms:NOW, from_ms:0, days:7, steps:53,
        result:json!({"name":"example","rateReadingPolicy":READING_POLICY,"fitPlan":"prolite","models":[{"ratio":1.07}]})
    };
    assert!(usable_stored_fit(&fit, std::slice::from_ref(&row)));
    assert!(!usable_stored_fit(&fit, &[]));
    assert!(!usable_stored_fit(&fit, &[Row { plan:Some("another-plan".into()), ..row.clone() }]));
    assert!(!usable_stored_fit(&fit, &[Row { plan:None, ..row.clone() }]));
    assert!(!usable_stored_fit(&fit, &[Row { name:None, ..row.clone() }]));
    assert!(!usable_stored_fit(&fit, &[Row { name:Some("other".into()), ..row.clone() }]));
    assert!(!usable_stored_fit(&fit, &[row.clone(), row]));
}

#[test]
fn named_accounts_never_fall_back_to_aggregate_steps() {
    let own = Spent {
        account: "example".into(), model: "model".into(), effort: String::new(),
        minute_ms: NOW, tokens: [100, 0, 0, 0],
    };
    let spent = BTreeMap::from([("example".into(), vec![own])]);
    let row = Row {
        provider: "codex".into(), id: "fixture".into(),
        name: Some("example".into()), plan: Some("prolite".into()),
    };
    assert_eq!(step_source(&row, &spent), StepSource::Account(&spent["example"]));
    assert_eq!(step_source(&row, &BTreeMap::new()), StepSource::Unavailable);
    assert_eq!(step_source(&Row { plan: None, ..row.clone() }, &spent), StepSource::Unavailable);
    assert_eq!(step_source(&Row { name: None, ..row }, &spent), StepSource::History);
}

#[test]
fn empty_named_fits_explain_the_missing_measurement() {
    let named = Row {
        provider: "codex".into(), id: "fixture".into(),
        name: Some("example".into()), plan: Some("prolite".into()),
    };
    let unnamed = Row { name: None, ..named.clone() };
    let unverified = Row { plan: None, ..named.clone() };
    let fit = |row, excluded| finish_fit(row, 7, vec![], excluded, &Value::Null, NOW);
    assert!(fit(&unnamed, 0).is_none());
    for (row, excluded, reason) in [
        (&named, 0, "Пока нет подтверждённых изменений"),
        (&named, 2, "Показания с неизвестным или другим тарифом исключены"),
        (&unverified, 2, "Текущий тариф не подтверждён"),
    ] {
        let fit = fit(row, excluded).unwrap();
        assert_eq!(fit.steps, 0);
        assert_eq!(fit.result["models"], json!([]));
        assert!(fit.result["rateNote"].as_str().unwrap().starts_with(reason));
    }
}

/// Public build_at input only: a synthetic receipt, proxy request stream and
/// real temporary history. No owner account, token or provider is involved.
fn tariff_fixture() -> (tempfile::TempDir, std::path::PathBuf, Value, Value, String) {
    use limit_history::{Sources, pass};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("limit-history.sqlite");
    let start = NOW - DAY_MS;
    pass(&path, &Sources::under(dir.path()), &json!([]), None, start).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    let name = "fixture-user";
    let reset = WEEK_END;
    let week = format!("codex@{reset}");
    db.execute("INSERT INTO account_name VALUES(?1,'fixture',?2)", rusqlite::params![name, reset]).unwrap();
    db.execute(
        "INSERT INTO request(source,session,account,model,at_ms,input,output,cache_read,cache_write) VALUES('codex','s',?1,'fixture-model',?2,777,0,0,0)",
        rusqlite::params![week, start],
    ).unwrap();
    for i in 0..12 {
        db.execute(
            "INSERT INTO proxied(account,client,conversation,model,at_ms,input,output,cache_read,cache_write,refused) VALUES(?1,'fixture','','fixture-model',?2,?3,0,0,0,'')",
            rusqlite::params![name, start + i * 60_000, if i == 0 { 777 } else { 100_000 }],
        ).unwrap();
    }
    drop(db);
    let plans = json!([{"provider":"codex","accounts":[{"backend_id":"fixture","plan_type":"pro","windows":[{"window":"weekly","used_percent":15,"reset_at":reset}]}]}]);
    let prices = json!({"models":{"openai/fixture-model":{"models_dev":{"model":{"cost":{"input":10,"output":10,"cache_read":1}}}}}});
    (dir, path, plans, prices, week)
}

fn tariff_reading(db: &rusqlite::Connection, account: &str, plan: &str, percent: f64, minute: i64) {
    let at = NOW - DAY_MS + minute * 60_000;
    db.execute(
        "INSERT INTO reading(account,provider,plan,window_kind,period_s,reset_at,used_percent,first_seen_ms,last_seen_ms) VALUES(?1,'codex',?2,'weekly',604800,?3,?4,?5,?5)",
        rusqlite::params![account, plan, WEEK_END, percent, at],
    ).unwrap();
}

#[test]
fn an_unverified_reading_can_break_a_step_but_not_supply_its_percent() {
    for same_source in [true, false] {
        let (dir, path, plans, prices, week) = tariff_fixture();
        let db = rusqlite::Connection::open(&path).unwrap();
        for (minute, percent) in [(0, 10.), (1, 11.), (4, 12.), (5, 13.), (6, 14.)] {
            tariff_reading(&db, &week, "pro", percent, minute);
        }
        let unverified_source = if same_source { week.as_str() } else { "codex:fixture" };
        tariff_reading(&db, unverified_source, "", 0., 2);
        tariff_reading(&db, unverified_source, "", 10., 3);
        drop(db);
        let out = build_at(&path, dir.path(), &plans, &prices, NOW);
        let row = &out.accounts[0];
        // In the same-source case only the 13→14 step is sharp on both ends
        // after the free reset. A separate source's monotone values neither
        // create a reset nor become measured percentages.
        assert_eq!(row["steps"], json!(if same_source { 1 } else { 3 }), "{row:#}");
        assert!(row["timeline"].as_array().unwrap().iter().flat_map(|piece| piece.as_array().unwrap()).all(|point| point[1] != json!(0.)));
    }
}

#[test]
fn a_failed_history_read_is_retried_without_a_new_provider_reading() {
    let (dir, path, plans, prices, week) = tariff_fixture();
    let db = rusqlite::Connection::open(&path).unwrap();
    for (minute, percent) in [(0, 10.), (1, 11.), (2, 12.), (3, 13.)] {
        tariff_reading(&db, &week, "pro", percent, minute);
    }
    db.execute_batch("ALTER TABLE reading RENAME TO held_reading;").unwrap();
    drop(db);
    let first = build_at(&path, dir.path(), &plans, &prices, NOW);
    assert_eq!(first.accounts[0]["steps"], json!(0));
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("ALTER TABLE held_reading RENAME TO reading;").unwrap();
    drop(db);
    let recovered = build_at(&path, dir.path(), &plans, &prices, NOW + REFIT_MS + 1);
    assert_eq!(recovered.accounts[0]["steps"], json!(2), "{:?}", recovered.accounts);
}

#[test]
fn tariff_breaks_compare_only_the_same_source_and_keep_discontinuities() {
    let same = |percent, minute: i64| Reading {
        first_ms: NOW + minute * 60_000,
        last_ms: NOW + minute * 60_000,
        ..reading(percent, WEEK_END, 0)
    };
    let left = same(11., 1);
    let hidden = Reading { plan: String::new(), ..same(0., 2) };
    let other = Reading { account: "codex:other".into(), ..hidden.clone() };
    let different = Reading { plan: "other-plan".into(), ..same(12., 3) };
    assert_eq!(tariff_breaks(&[left.clone(), hidden], 604_800, Some("pro")), [NOW + 2 * 60_000]);
    assert!(tariff_breaks(&[left.clone(), other], 604_800, Some("pro")).is_empty());
    assert_eq!(tariff_breaks(&[left, different], 604_800, Some("pro")), [NOW + 3 * 60_000]);
}
