//! One temp home with an OpenCode store, a Codex rollout and the copied log
//! of a proxy: after one pass herder tells what ran on an account.
use herder::application::{
    account_use::{Places, answer_at, week_at},
    limit_history::{Sources, pass},
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::fs;

const T: i64 = 1_798_452_000_000; // 2026-12-28T10:00:00Z
const MIN: i64 = 60_000;
const RESET: i64 = T / 1000 + 3 * 86_400;

#[test]
fn one_question_tells_what_ran_on_an_account() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let stamp = |minute: i64| chrono::DateTime::from_timestamp_millis(T + minute * MIN).unwrap().to_rfc3339();

    // OpenCode through the proxy; its settings of today name another account.
    let store = home.join(".local/share/opencode/opencode.db");
    fs::create_dir_all(store.parent().unwrap()).unwrap();
    let db = Connection::open(&store).unwrap();
    db.execute_batch(
        "CREATE TABLE session_message(id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER, time_created INTEGER, time_updated INTEGER, data TEXT);
         CREATE TABLE session(id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT, title TEXT);",
    )
    .unwrap();
    db.execute("INSERT INTO session VALUES('ses_1', NULL, ?1, 'Import contacts')", [home.join("worktrees/auto-gram/x").to_str().unwrap()]).unwrap();
    let data = json!({"time":{"completed":T + 2 * MIN},"model":{"id":"night","providerID":"opencodex"},
        "tokens":{"input":1_000_000,"output":0,"reasoning":0,"cache":{"read":10,"write":0}}});
    db.execute("INSERT INTO session_message VALUES('m1', 'ses_1', 'assistant', 1, ?1, ?1, ?2)", rusqlite::params![T + MIN, data.to_string()]).unwrap();

    // Codex straight to the provider.
    let rollouts = home.join(".codex/sessions/2026/12/28");
    fs::create_dir_all(&rollouts).unwrap();
    let rows = [
        json!({"timestamp":stamp(3),"type":"session_meta","payload":{"id":"cx-1","cwd":home.join("apps/vpn")}}),
        json!({"timestamp":stamp(3),"type":"turn_context","payload":{"model":"gpt-6.2-sol","effort":"low"}}),
        json!({"timestamp":stamp(4),"type":"event_msg","payload":{"type":"token_count",
            "rate_limits":{"primary":{"used_percent":12,"window_minutes":10080,"resets_at":RESET},"plan_type":"pro"},
            "info":{"total_token_usage":{"total_tokens":500_000},"last_token_usage":{"input_tokens":500_000,"cached_input_tokens":0,"output_tokens":0}}}}),
    ];
    fs::write(rollouts.join("rollout-a.jsonl"), rows.map(|r| format!("{r}\n")).concat()).unwrap();
    fs::write(home.join(".codex/session_index.jsonl"), "{\"id\":\"cx-1\",\"thread_name\":\"Panel\"}\n").unwrap();

    let state = home.join(".local/state/agent-herder");
    let log = state.join("limit-readings/requests");
    fs::create_dir_all(&log).unwrap();
    let line = |tokens: Value, refused: &str| json!({"account":"maha","client":"opencode","conversation":"c1","model":"gpt-6.3-astra","at_ms":T + MIN,"tokens":tokens,"refused":refused});
    let rows = [
        json!({"account":"maha","label":"main","reset_at":RESET + 1}),
        json!({"account":"pro100","label":"p4","reset_at":RESET + 151}),
        line(json!([1_000_000, 0, 10, 0]), ""),
        line(json!([0, 0, 0, 0]), "cyber_policy"),
    ];
    fs::write(log.join("day.jsonl"), rows.map(|r| format!("{r}\n")).concat()).unwrap();

    let prices = state.join("prices.json");
    let price = |usd: f64| json!({"models_dev":{"model":{"cost":{"input":usd,"output":1,"cache_read":0}}}});
    fs::write(&prices, json!({"models":{"openai/gpt-6.3-astra":price(22.1),"openai/gpt-6.2-sol":price(10.3)}}).to_string()).unwrap();

    let history = state.join("limit-history.sqlite");
    let config = json!({"providers":{"opencodex":{"models":{"night":{"modelID":"p4/gpt-6.3-astra"}}}}});
    for minute in [6, 8] {
        // The second pass finds nothing new and doubles nothing.
        pass(&history, &Sources::under(home), &json!([]), Some(&config), T + minute * MIN).unwrap();
    }

    let places = Places { home: home.into(), history, prices, opencode: store };
    let ask = |account: &str, since: Option<&str>| answer_at(&places, account, since, T + 9 * MIN, 0);
    let out = ask("Maha", None);
    assert_eq!(out["limit"]["usedPercent"], 12., "{out:#}");
    assert_eq!(out["counted"], json!({"percentOfWeek":1.5,"apiUsd":27.25,"requests":2}));
    let row = |i: usize| {
        let s = &out["sessions"][i];
        json!([s["project"], s["title"], s["startedWith"][0], s["models"][0], s["percentOfWeek"]])
    };
    assert_eq!(row(0), json!(["auto-gram", "Import contacts", "opencode", "gpt-6.3-astra", 1.0]));
    assert_eq!(row(1), json!(["vpn", "Panel", "codex", "gpt-6.2-sol", 0.5]));
    assert_eq!((&out["refused"][0]["code"], &out["refused"][0]["title"]), (&json!("cyber_policy"), &json!("Import contacts")));

    let week = week_at(&places, T + 9 * MIN);
    assert_eq!(week["maha"]["projects"], out["projects"], "in brief, without naming the account");
    assert_eq!(week["maha"]["sessions"][0]["title"], "Import contacts");
    assert_eq!(week["pro100"]["counted"]["requests"], 0);
    assert_eq!(ask("pro100", None)["counted"]["requests"], 0);
    assert_eq!(ask("nobody", None), json!({"error":"unknown_account","accounts":["maha","pro100"]}));
    assert_eq!(ask("maha", Some("lately"))["error"], "invalid_since");
}
