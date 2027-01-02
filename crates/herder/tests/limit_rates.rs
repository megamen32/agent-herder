//! The rate per model from a history file: whose tokens they were is known
//! from the log of the proxy, whatever the route says today.
use herder::application::{
    limit_history::{Sources, pass},
    limit_rates::{build_at, stored},
};
use rusqlite::{Connection, params};
use serde_json::json;

const MIN: i64 = 60_000;
const T: i64 = 1_798_500_000_000;
const RESET: i64 = 1_799_000_000;

#[test]
fn an_old_week_and_its_requests_find_their_account_and_give_a_rate() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("limit-history.sqlite");
    pass(&path, &Sources::under(dir.path()), &json!([]), None, T).unwrap();
    let db = Connection::open(&path).unwrap();
    db.execute("INSERT INTO account_name VALUES('maha','main',?1)", [RESET + 90_000]).unwrap();
    // A free reset moved the end of the week since; one Codex request ties the old week to maha.
    let old_week = format!("codex@{RESET}");
    db.execute("INSERT INTO request(source,session,account,model,at_ms,input,output,cache_read,cache_write) VALUES('codex','s',?1,'gpt-6.3-astra',?2,777,0,0,0)", params![old_week, T]).unwrap();
    let proxied = |at: i64, input: i64| {
        db.execute("INSERT INTO proxied(account,client,conversation,model,at_ms,input,output,cache_read,cache_write,refused) VALUES('maha','x','','gpt-6.3-astra',?1,?2,0,0,0,'')", params![at, input]).unwrap();
    };
    proxied(T, 777);
    for i in 0..20 {
        // 1 % for every million, noticed every ten minutes.
        proxied(T + (i * 10 + 5) * MIN, 1_000_000);
        db.execute("INSERT INTO reading(account,provider,plan,window_kind,period_s,reset_at,used_percent,first_seen_ms,last_seen_ms) VALUES(?1,'codex','pro','primary',604800,?2,?3,?4,?5)",
            params![old_week, RESET, i as f64, T + i * 10 * MIN, T + (i * 10 + 9) * MIN]).unwrap();
    }
    // A linked quota series with no plan must not add steps, even if its reset matches.
    for i in 0..20 {
        db.execute("INSERT INTO reading(account,provider,plan,window_kind,period_s,reset_at,used_percent,first_seen_ms,last_seen_ms) VALUES(?1,'codex','','secondary',604800,?2,?3,?4,?4)",
            params![old_week, RESET, 30. + i as f64, T + (i * 10 + 3) * MIN]).unwrap();
    }
    drop(db);
    let plans = json!([{"provider":"codex","accounts":[{"backend_id":"key-1","plan_type":"pro","windows":[{"window":"weekly","used_percent":1,"reset_at":RESET + 90_000}]}]}]);
    let prices = json!({"models":{"openai/gpt-6.3-astra":{"models_dev":{"model":{"cost":{"input":10,"output":10,"cache_read":1}}}}}});
    let out = build_at(&path, dir.path(), &plans, &prices, T + 300 * MIN);
    let row = &out.accounts[0];
    assert_eq!((&row["title"], &row["steps"], &row["days"]), (&json!("ChatGPT · maha"), &json!(18), &json!(7)), "{row:#}");
    let model = &row["models"][0];
    assert!((model["tokensPerPercent"].as_f64().unwrap() - 1e6).abs() < 2e4, "{row:#}");
    let rate = |account: &str| out.rate("codex", account, "gpt-6.3-astra").map(|r| (r.percent_per_dollar * 10.).round());
    assert_eq!((rate("maha"), rate("key-1"), rate("pro100")), (Some(1.), Some(1.), None));
    // Kept: the next look in the same quarter of an hour calculates nothing.
    let again = build_at(&path, dir.path(), &plans, &prices, T + 301 * MIN);
    assert_eq!(again.accounts, out.accounts);
    // The immediate MCP read must not continue publishing a fit after a
    // current provider receipt changes the named account's tariff.
    let current = stored(dir.path(), &plans);
    assert!(!current[0]["models"].as_array().unwrap().is_empty());
    let mut changed = plans;
    changed[0]["accounts"][0]["plan_type"] = json!("prolite");
    let after = stored(dir.path(), &changed);
    assert_eq!(after[0]["models"], json!([]));
    assert!(after[0]["rateNote"].as_str().is_some_and(|note| !note.is_empty()));
}
