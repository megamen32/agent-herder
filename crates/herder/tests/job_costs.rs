#![cfg(unix)]
use herder::adapters::worker_usage::jobs::report;
use rusqlite::Connection;
use serde_json::json;
use std::{fs, io::Write};

#[test]
fn session_list_costs_are_scoped_incremental_and_deduplicated() {
    assert!(herder::mcp::catalog::dispatch("session_list", json!({"cost_days":1})).is_ok());
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let oc = home.join(".local/share/opencode");
    fs::create_dir_all(&oc).unwrap();
    let db = Connection::open(oc.join("opencode.db")).unwrap();
    db.execute_batch("CREATE TABLE session_v2(id TEXT,parent_id TEXT,model TEXT); CREATE TABLE session_message(session_id TEXT,seq INTEGER,type TEXT,time_created INTEGER,data TEXT); INSERT INTO session_v2 VALUES('mini',NULL,NULL),('repair','mini',NULL),('hidden',NULL,NULL);").unwrap();
    let at = 1798416000_i64;
    let add = |id: &str, seq: i64| {
        db.execute("INSERT INTO session_message VALUES(?1,?2,'assistant',?3,?4)",rusqlite::params![id,seq,at*1000,json!({"model":{"providerID":"minimax-coding-plan","id":"m"},"tokens":{"input":10},"time":{"completed":1}}).to_string()]).unwrap();
    };
    for id in ["mini", "repair", "hidden"] {
        add(id, 1);
    }
    let day = home.join(".codex/sessions/2026/12/28");
    fs::create_dir_all(&day).unwrap();
    let index = Connection::open(home.join(".codex/state_5.sqlite")).unwrap();
    index
        .execute_batch("CREATE TABLE threads(id TEXT PRIMARY KEY,rollout_path TEXT)")
        .unwrap();
    let path = day.join("rollout-2026-12-28T00-00-00-00000000-0000-0000-0000-000000000001.jsonl");
    index
        .execute(
            "INSERT INTO threads VALUES('00000000-0000-0000-0000-000000000001',?1)",
            [path.to_str().unwrap()],
        )
        .unwrap();
    let mut file = fs::File::create(path).unwrap();
    writeln!(
        file,
        "{}",
        json!({"type":"turn_context","payload":{"model":"gpt"}})
    )
    .unwrap();
    let event = |n: i64| json!({"timestamp":"2026-12-28T00:00:00Z","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":n},"last_token_usage":{"input_tokens":5}}}});
    for n in [5, 5] {
        writeln!(file, "{}", event(n)).unwrap();
    }
    fs::write(home.join("worker-prices.json"),json!({"models":{"minimax/m":{"models_dev":{"model":{"cost":{"input":1,"output":2}}}},"openai/gpt":{"models_dev":{"model":{"cost":{"input":2,"output":1}}}}}}).to_string()).unwrap();
    fs::write(
        home.join("worker-limits.json"),
        json!({"limits":{"opencodex/gpt":{"weekReset":at+60,"percentPerUsd":2}}}).to_string(),
    )
    .unwrap();
    db.execute("INSERT INTO session_message VALUES('repair',2,'assistant',?1,?2)",rusqlite::params![at*1000,json!({"model":{"providerID":"opencodex","id":"gpt"},"tokens":{"input":10},"time":{"completed":1}}).to_string()]).unwrap();
    let rows = [
        json!({"id":"session_root","harness":"claude"}),
        json!({"id":"mini","parentSession":{"nativeSessionId":"session_root"}}),
        json!({"id":"repair"}),
        json!({"id":"repair"}),
        json!({"id":"00000000-0000-0000-0000-000000000001","parent":"session_root"}),
    ];
    let read = || report(home, home, &rows, at + 10, 1);
    file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(at as u64))
        .unwrap();
    let first = read();
    let job = &first["jobs"][0];
    assert_eq!(first["jobs"].as_array().unwrap().len(), 1, "{first}");
    assert_eq!(job["calls"], 4);
    assert_eq!(job["branches"].as_array().unwrap().len(), 4);
    assert_eq!(job["models"]["minimax-coding-plan/m"]["calls"], 2);
    assert!((job["apiUsd"].as_f64().unwrap() - 0.00005).abs() < 1e-12);
    assert!((job["weekPercent"]["codex"].as_f64().unwrap() - 0.00006).abs() < 1e-12);
    assert!(
        job["line"]
            .as_str()
            .unwrap()
            .contains("часть расхода Claude не видна")
    );
    assert_eq!(read()["newRecords"], 0);
    add("mini", 2);
    writeln!(file, "{}", event(10)).unwrap();
    file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(at as u64))
        .unwrap();
    let next = read();
    assert_eq!(next["newRecords"], 2);
    assert_eq!(next["jobs"][0]["calls"], 6);
}

#[test]
fn claude_turns_reset_and_share_one_job() {
    use herder::adapters::worker_usage::jobs::report_with_events;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    use sha2::{Digest, Sha256};
    let hash = |id: &str| {
        Sha256::digest(id.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    let edges = home.join("cost-parents");
    fs::create_dir(&edges).unwrap();
    for (child, parent) in [
        ("mini", "session_root"),
        ("item", "mini"),
        ("repair", "mini"),
    ] {
        fs::write(edges.join(hash(child)), json!(hash(parent)).to_string()).unwrap();
    }
    let oc = home.join(".local/share/opencode");
    fs::create_dir_all(&oc).unwrap();
    let db = Connection::open(oc.join("opencode.db")).unwrap();
    db.execute_batch("CREATE TABLE session_v2(id TEXT,parent_id TEXT,model TEXT); CREATE TABLE session_message(session_id TEXT,seq INTEGER,type TEXT,time_created INTEGER,data TEXT); INSERT INTO session_v2 VALUES('mini',NULL,NULL);").unwrap();
    db.execute("INSERT INTO session_message VALUES('mini',1,'assistant',1798416000000,?1)",[json!({"model":{"providerID":"minimax-coding-plan","id":"m"},"tokens":{"input":1000000},"time":{"completed":1}}).to_string()]).unwrap();
    fs::write(
        home.join("worker-prices.json"),
        json!({"models":{"minimax/m":{"models_dev":{"model":{"cost":{"input":1,"output":2}}}}}})
            .to_string(),
    )
    .unwrap();
    let projects = home.join(".claude/projects/p");
    fs::create_dir_all(&projects).unwrap();
    for id in ["item", "repair"] {
        let worker = home.join(".claude/herder-workers").join(id);
        fs::create_dir_all(&worker).unwrap();
        let m = json!({"timestamp":"2026-12-28T00:00:00Z","type":"assistant","message":{"id":id,"model":"opus","usage":{"input_tokens":10}}});
        let result = json!({"timestamp":"2026-12-28T00:00:00Z","type":"result","modelUsage":{"opus":{"inputTokens":10,"costUSD":2}}});
        fs::write(projects.join(format!("{id}.jsonl")), format!("{m}\n")).unwrap();
        fs::write(worker.join("usage.jsonl"), format!("{m}\n{result}\n")).unwrap();
    }
    let rows = ["session_root", "mini", "item", "repair", "repair"].map(|id| json!({"id":id}));
    let mut events = vec![];
    for (id, parent) in [
        ("a", None),
        ("b", Some("x")),
        ("b", Some("x")),
        ("c", Some("y")),
    ] {
        events.push(json!({"type":"assistant","message":{"id":id,"model":"sonnet","usage":{"output_tokens":1}},"parent_tool_use_id":parent}));
    }
    for n in [10, 10, 2] {
        events.push(json!({"type":"result","modelUsage":{"sonnet":{"outputTokens":n,"costUSD":n}},"subagent_stats":{"spawned":2}}));
    }
    for after in [0, 7] {
        let r = report_with_events(home, home, &rows, 1798416010, 1, |_, cursor| {
            assert_eq!(cursor, None);
            Some(
                json!({"data":events.iter().enumerate().rev().map(|(i,p)|json!({"sequence_num":(i+1).to_string(),"created_at":"2026-12-28T00:00:00Z","payload":p})).collect::<Vec<_>>() }),
            )
        });
        assert_eq!(r["jobs"].as_array().unwrap().len(), 1);
        let job = &r["jobs"][0];
        assert_eq!(job["branches"].as_array().unwrap().len(), 4);
        assert_eq!(job["models"]["claude/sonnet"]["subagentCalls"], 2);
        assert_eq!(job["calls"], 6);
        assert_eq!(job["models"]["claude/sonnet"]["tokens"][1], 12.0);
        assert_eq!(job["models"]["claude/sonnet"]["averageOutputTokens"], 4.0);
        assert!(job["models"]["claude/sonnet"]["medianOutputTokens"].is_null());
        assert_eq!(job["models"]["claude/opus"]["apiUsd"], 4.0);
        assert_eq!(job["models"]["minimax-coding-plan/m"]["apiUsd"], 1.0);
        assert_eq!(job["apiUsd"], 17.0);
        if after > 0 {
            assert_eq!(r["newRecords"], 0);
        }
    }
}

#[test]
fn todays_claude_cost_precedes_five_thousand_old_events() {
    use herder::adapters::worker_usage::jobs::report_with_events;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let rows = [json!({"id":"session_long"})];
    let events = (1..=5001).rev().map(|i| {
        let (time,usd) = match i {
            5001 => ("2026-12-28T00:00:00Z", 23),
            4902.. => ("2026-12-27T00:00:00Z", 20),
            _ => ("2026-12-20T00:00:00Z", 10),
        };
        json!({"sequence_num":i,"created_at":time,"payload":{"type":"result","text":"private chat","modelUsage":{"sonnet":{"costUSD":usd}}}})
    }).collect::<Vec<_>>();
    for (days, expected, cost) in [(1, None, 3.), (7, Some("older/+"), 13.)] {
        let mut pages = 0;
        let report = report_with_events(home, home, &rows, 1798416010, days, |_, cursor| {
            pages += 1;
            assert_eq!(cursor, expected);
            let start = if cursor.is_none() { 0 } else { 100 };
            Some(
                json!({"data":&events[start..start+100],"next_cursor":if start==0 {"older/+"} else {"more"}}),
            )
        });
        assert_eq!(pages, 1);
        assert_eq!(report["jobs"][0]["apiUsd"], cost);
        assert!(
            !fs::read_to_string(home.join("job-costs.json"))
                .unwrap()
                .contains("private chat")
        );
    }
}
