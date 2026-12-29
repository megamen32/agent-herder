//! The whole pass over stores of the shape they have on the owner's server (28.12.2026).
use super::*;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::cell::Cell;

/// 2026-12-28 12:00 UTC.
const NOW: i64 = 1_798_459_200_000;

fn places(home: &Path) -> Places {
    Places { codex: home.join("codex"), opencode: home.join("opencode.db"), zcode: home.join("zcode.db"), cache: home.join("cache") }
}

fn codex(home: &Path) {
    let row = |second: u32, kind: &str, payload: Value| json!({"timestamp": format!("2026-12-28T10:00:{second:02}Z"), "type": kind, "payload": payload}).to_string();
    let call = |second, id: &str, file: &str, exit: u8| {
        let input = format!("await tools.apply_patch(\"*** Begin Patch\\n*** Update File: {file}\\n@@\\n*** End Patch\")");
        [
            row(second, "response_item", json!({"type": "custom_tool_call", "name": "exec", "call_id": id, "input": input})),
            row(second, "response_item", json!({"type": "custom_tool_call_output", "call_id": id, "output": format!("Process exited with code {exit}")})),
        ]
        .join("\n")
    };
    let live = [
        row(0, "turn_context", json!({"cwd": "/repo", "model": "gpt-6-astra"})),
        call(1, "a", "src/a.rs", 0),
        call(21, "b", "/repo/src/a.rs", 0),
        call(30, "c", "src/a.rs", 1),
        row(50, "event_msg", json!({"type": "token_count", "info": {"total_token_usage": {"total_tokens": 1000}}})),
    ]
    .join("\n");
    let packed = [row(0, "turn_context", json!({"cwd": "/repo", "model": "gpt-6-luna"})), call(5, "a", "b.rs", 0)].join("\n");
    let day = home.join("codex/sessions/2026/12/28");
    fs::create_dir_all(&day).unwrap();
    fs::write(day.join("rollout-live.jsonl"), live).unwrap();
    let packed = ruzstd::encoding::compress_to_vec(packed.as_bytes(), ruzstd::encoding::CompressionLevel::Fastest);
    fs::write(day.join("rollout-old.jsonl.zst"), packed).unwrap();
}

fn opencode(home: &Path) -> Connection {
    let db = Connection::open(home.join("opencode.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE session(id TEXT PRIMARY KEY);
         CREATE TABLE session_v2(id TEXT PRIMARY KEY, directory TEXT, model TEXT, time_created INTEGER, time_updated INTEGER,
            tokens_input INTEGER DEFAULT 0, tokens_output INTEGER DEFAULT 0, tokens_reasoning INTEGER DEFAULT 0,
            tokens_cache_read INTEGER DEFAULT 0, tokens_cache_write INTEGER DEFAULT 0);
         CREATE TABLE session_message(id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER, time_created INTEGER, data TEXT);
         CREATE TABLE session_part(message_id TEXT, session_id TEXT, ordinal INTEGER, type TEXT, time_created INTEGER, data TEXT);",
    )
    .unwrap();
    db.execute(
        "INSERT INTO session_v2(id,directory,model,time_created,time_updated,tokens_input,tokens_cache_read) VALUES('ses_1','/repo',?1,?2,?3,100,900)",
        params![r#"{"id":"gpt-6-luna","providerID":"opencodex"}"#, NOW - 600_000, NOW - 60_000],
    )
    .unwrap();
    // The older sessions keep their tools inside the message, the newer ones beside it.
    let tool = |at: i64, status: &str| {
        json!({"type": "tool", "name": "patch", "executed": false, "time": {"created": at, "completed": at},
            "state": {"status": status, "input": {"patchText": "*** Begin Patch\n*** Update File: src/a.rs\n@@\n*** End Patch"}, "content": [{"type": "text", "text": "ok"}]}})
    };
    let message = json!({"model": {"id": "gpt-6-luna"}, "content": [tool(NOW - 500_000, "completed")]});
    db.execute("INSERT INTO session_message VALUES('m1','ses_1','assistant',1,?1,?2)", params![NOW - 500_000, message.to_string()]).unwrap();
    for (ordinal, at, status) in [(0, NOW - 400_000, "completed"), (1, NOW - 390_000, "error")] {
        db.execute("INSERT INTO session_part VALUES('m1','ses_1',?1,'tool',?2,?3)", params![ordinal, at, tool(at, status).to_string()]).unwrap();
    }
    db
}

fn zcode(home: &Path) {
    let db = Connection::open(home.join("zcode.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE session(id TEXT PRIMARY KEY, directory TEXT, time_created INTEGER, time_updated INTEGER);
         CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
         CREATE TABLE part(id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, data TEXT);",
    )
    .unwrap();
    db.execute("INSERT INTO session VALUES('z','/repo',?1,?1)", [NOW - 20 * DAY_MS]).unwrap();
    let answer = json!({"role": "assistant", "modelId": "GLM-5.4", "tokens": {"input": 40, "output": 2, "cache": {"read": 0}}});
    db.execute("INSERT INTO message VALUES('m','z',?1,?2)", params![NOW - 20 * DAY_MS, answer.to_string()]).unwrap();
    let edit = json!({"type": "tool", "tool": "Edit", "state": {"status": "completed", "input": {"file_path": "/repo/c.rs", "new_string": "x"}, "time": {"end": NOW - 20 * DAY_MS}}});
    db.execute("INSERT INTO part VALUES('p','m','z',?1,?2)", params![NOW - 20 * DAY_MS, edit.to_string()]).unwrap();
}

fn counts(report: &Report) -> Vec<(State, usize, usize, usize)> {
    report.by_harness.iter().map(|one| (one.source.state, one.sample.session_files, one.sample.tool_calls, one.sample.path_write_events)).collect()
}

#[test]
fn a_pass_counts_what_the_harnesses_keep_today() {
    let home = tempfile::tempdir().unwrap();
    let places = places(home.path());
    codex(home.path());
    let db = opencode(home.path());
    zcode(home.path());
    for days in [7, 30] {
        refresh(&places, days, NOW, &|_| {}).unwrap();
    }

    let month = snapshot(&places.cache, 30).unwrap();
    assert_eq!(counts(&month), [(State::Ready, 2, 3, 3), (State::Ready, 1, 2, 2), (State::Ready, 1, 1, 1)]);
    assert_eq!(counts(&snapshot(&places.cache, 7).unwrap())[2], (State::Ready, 0, 0, 0), "the ZCode session is 20 days old");
    let models: Vec<_> = month.deep.models.iter().map(|model| (model.name.as_str(), model.count)).collect();
    assert_eq!(models, [("gpt-6-luna", 2), ("GLM-5.4", 1), ("gpt-6-astra", 1)]);
    let tokens = |index: usize| month.by_harness[index].deep.tokens.median;
    assert_eq!((tokens(0), tokens(1), tokens(2)), (1000., 1000., 42.));
    same_as_the_page_expects(&month);

    // The next pass reads the one session that moved, and nothing else.
    db.execute("UPDATE session_v2 SET time_updated=?1", [NOW]).unwrap();
    let mut store = store::Store::open(&places.cache).unwrap();
    let parsed = Cell::new(0);
    let stamped = |store: &mut store::Store, stamp: &str| {
        store.session(Source::Opencode, "ses_1", stamp, || {
            parsed.set(parsed.get() + 1);
            Ok(session::Session::default())
        })
    };
    stamped(&mut store, &format!("{}:1:1:2", NOW - 60_000)).unwrap();
    assert_eq!(parsed.get(), 0, "an unchanged session comes from the store");
    stamped(&mut store, &format!("{NOW}:1:1:2")).unwrap();
    assert_eq!(parsed.get(), 1);
}

/// The page is tested on this very answer (tests/native/web_ui_jobs_statistics.mjs).
/// After a change of the shape: HERDER_WRITE_FIXTURES=1.
fn same_as_the_page_expects(report: &Report) {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/activity-statistics.json");
    let text = serde_json::to_string_pretty(report).unwrap() + "\n";
    if std::env::var_os("HERDER_WRITE_FIXTURES").is_some() {
        fs::write(&file, &text).unwrap();
    }
    let expected: Report = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(&expected, report);
}

#[test]
fn absent_stores_are_named_and_a_broken_copy_is_counted_anew() {
    let home = tempfile::tempdir().unwrap();
    let places = places(home.path());
    codex(home.path());
    fs::create_dir_all(&places.cache).unwrap();
    fs::write(places.cache.join("activity-sessions-v1.sqlite"), "not a database, but long enough to look like one".repeat(40)).unwrap();
    refresh(&places, 14, NOW, &|_| {}).unwrap();
    let asked = snapshot(&places.cache, 14).unwrap();
    assert_eq!(counts(&asked), [(State::Ready, 2, 3, 3), (State::Unavailable, 0, 0, 0), (State::Unavailable, 0, 0, 0)]);
}

/// Old rollouts lie on a slow disk behind links made much later (server-100, 28.12.2026):
/// the time of the link made a week read 4047 files instead of 72.
#[cfg(unix)]
#[test]
fn a_new_link_to_an_old_rollout_is_not_read_for_a_week() {
    let home = tempfile::tempdir().unwrap();
    let places = places(home.path());
    codex(home.path());
    let old = home.path().join("old.jsonl");
    fs::write(&old, r#"{"timestamp":"2026-11-01T10:00:00Z","type":"turn_context","payload":{"cwd":"/r","model":"gpt-6"}}"#).unwrap();
    let written = std::time::UNIX_EPOCH + std::time::Duration::from_millis((NOW - 40 * DAY_MS) as u64);
    fs::File::options().write(true).open(&old).unwrap().set_modified(written).unwrap();
    fs::create_dir_all(home.path().join("codex/archived_sessions")).unwrap();
    std::os::unix::fs::symlink(&old, home.path().join("codex/archived_sessions/rollout-linked.jsonl")).unwrap();
    std::os::unix::fs::symlink(home.path().join("gone"), home.path().join("codex/archived_sessions/rollout-gone.jsonl")).unwrap();

    for (days, files) in [(7, 2), (90, 3)] {
        let most = Cell::new(0);
        refresh(&places, days, NOW, &|progress| {
            if progress.harness == Source::Codex {
                most.set(progress.total);
            }
        })
        .unwrap();
        assert_eq!(most.get(), files, "{days} days");
        assert_eq!(counts(&snapshot(&places.cache, days).unwrap())[0].1, files);
    }
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(places.cache.join("activity-sessions-v1.sqlite")).unwrap().permissions().mode();
    assert_eq!(mode & 0o077, 0, "names of files are for the owner only");
}
