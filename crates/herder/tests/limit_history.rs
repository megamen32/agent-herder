//! One temp home: made-up Codex rollouts, an opencode.db and changing plan
//! readings give the expected steps per account and model; a repeated pass
//! adds nothing twice; a pass that dies before its commit loses nothing.
use herder::application::limit_history::{Sources, Step, pass, steps_for};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, io::Write, path::Path};

const T: i64 = 1_798_452_000_000; // 2026-12-28T10:00:00Z
const MIN: i64 = 60_000;
const WEEK: i64 = T / 1000 + 3 * 86_400;

fn stamp(minute: i64) -> String {
    chrono::DateTime::from_timestamp_millis(T + minute * MIN).unwrap().to_rfc3339()
}

fn count(minute: i64, percent: i64, total: u64, input: u64) -> String {
    json!({"timestamp":stamp(minute),"type":"event_msg","payload":{"type":"token_count",
        "rate_limits":{"primary":{"used_percent":percent,"window_minutes":10080,"resets_at":WEEK},"secondary":null,"plan_type":"pro"},
        "info":{"total_token_usage":{"total_tokens":total},
                "last_token_usage":{"input_tokens":input,"cached_input_tokens":0,"output_tokens":1}}}})
    .to_string()
}

fn append(path: &Path, text: &str) {
    fs::OpenOptions::new().create(true).append(true).open(path).unwrap().write_all(text.as_bytes()).unwrap();
}

fn plans(percent: i64) -> Value {
    json!([{"provider":"codex","accounts":[{"backend_id":"key-a","state":"reported","plan_type":"Pro",
        "windows":[{"window":"secondary_window","used_percent":percent,"reset_at":WEEK + 1,"limit_window_seconds":604800}]}]}])
}

fn message(db: &Connection, id: &str, created_min: f64, completed_min: Option<f64>, model: &str, input: u64) {
    let at = |m: f64| T + (m * MIN as f64) as i64;
    let data = json!({"time":{"created":at(created_min),"completed":completed_min.map(at)},
        "model":{"id":model,"providerID":"opencodex","variant":"default"},"content":"never read",
        "tokens":{"input":input,"output":2,"reasoning":1,"cache":{"read":5,"write":0}}});
    db.execute(
        "INSERT OR REPLACE INTO session_message(id, session_id, type, seq, time_created, time_updated, data) VALUES(?1, 's', 'assistant', ?2, ?3, ?3, ?4)",
        rusqlite::params![id, (created_min * 10.) as i64, at(created_min), data.to_string()],
    )
    .unwrap();
}

#[test]
fn passes_measure_steps_once_and_survive_a_failed_pass() {
    let home = tempfile::tempdir().unwrap();
    let sessions = home.path().join(".codex/sessions/2026/12/28");
    fs::create_dir_all(&sessions).unwrap();
    let rollout = sessions.join("rollout-2026-12-28T10-00-00-a.jsonl");
    let opencode_dir = home.path().join(".local/share/opencode");
    fs::create_dir_all(&opencode_dir).unwrap();
    let opencode = Connection::open(opencode_dir.join("opencode.db")).unwrap();
    opencode
        .execute_batch("CREATE TABLE session_message(id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER, time_created INTEGER, time_updated INTEGER, data TEXT)")
        .unwrap();
    let config = json!({"providers":{"opencodex":{"models":{
        "night":{"modelID":"main/gpt-6.3-astra"},"side":{"modelID":"p4a08eb/gpt-6.3-astra"}}}}});
    let state = home.path().join(".local/state/agent-herder");
    let db = state.join("limit-history.sqlite");
    let sources = Sources::under(home.path());
    let run = |minute: i64, percent: i64| pass(&db, &sources, &plans(percent), Some(&config), T + minute * MIN);

    // First pass: requests up to minute 5, the line of minute 10 is half written.
    let context = json!({"timestamp":stamp(0),"type":"turn_context","payload":{"model":"gpt-6.2-sol","effort":"low"}});
    append(&rollout, &format!("{context}\n{}\n{}\n{}\n", count(1, 1, 101, 100), count(3, 1, 302, 200), count(5, 2, 603, 300)));
    let half = count(10, 2, 1004, 400);
    append(&rollout, &half[..20]);
    message(&opencode, "m7", 6.5, Some(7.), "night", 10);
    message(&opencode, "m8", 7.5, Some(8.), "side", 99);
    assert!(!run(6, 2).unwrap().skipped);

    // The rest of the line arrives, more requests, one OpenCode answer still running.
    append(&rollout, &format!("{}\n{}\n", &half[20..], count(12, 3, 1505, 500)));
    message(&opencode, "m15", 14.5, Some(15.), "night", 20);
    message(&opencode, "m16", 16., None, "night", 30);

    // A pass that cannot commit (another writer holds the file) writes nothing.
    let blocker = Connection::open(&db).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert!(run(14, 3).is_err());
    blocker.execute_batch("ROLLBACK").unwrap();
    drop(blocker);
    // Never two passes at once: a held lock skips the pass.
    let held = fs::File::create(db.with_extension("lock")).unwrap();
    held.try_lock().unwrap();
    assert!(run(14, 3).unwrap().skipped);
    drop(held);
    run(14, 3).unwrap();

    append(&rollout, &format!("{}\n{}\n", count(20, 4, 2106, 600), count(23, 5, 2807, 700)));
    message(&opencode, "m16", 16., Some(18.), "night", 30);
    run(24, 5).unwrap();

    let links = BTreeMap::from([("opencode:opencodex:main".to_owned(), "codex:key-a".to_owned())]);
    let expected: Vec<Step> = serde_json::from_value(json!([
        {"percent":1.0,"hours":0.1167,"tokens":{"gpt-6.2-sol":[700,2,0,0],"gpt-6.3-astra":[10,3,5,0]}},
        {"percent":2.0,"hours":0.1833,"tokens":{"gpt-6.2-sol":[1100,2,0,0],"gpt-6.3-astra":[50,6,10,0]}}
    ]))
    .unwrap();
    assert_eq!(steps_for(&db, "codex:key-a", T, &links).unwrap(), expected);

    // Nothing new: the next passes add nothing twice.
    run(26, 5).unwrap();
    run(28, 5).unwrap();
    assert_eq!(steps_for(&db, "codex:key-a", T, &links).unwrap(), expected);
    let store = Connection::open(&db).unwrap();
    let sums: (i64, i64) = store.query_row("SELECT sum(input), count(*) FROM spent", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!(sums.0, 100 + 200 + 300 + 400 + 500 + 600 + 700 + 10 + 99 + 20 + 30);
    let other: i64 = store.query_row("SELECT sum(input) FROM spent WHERE account='opencode:opencodex:p4a08eb'", [], |r| r.get(0)).unwrap();
    assert_eq!(other, 99);
    let version: i64 = store.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
    assert_eq!(version, 2);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(fs::metadata(&db).unwrap().permissions().mode() & 0o777, 0o600);
}
