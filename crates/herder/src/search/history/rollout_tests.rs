use super::*;
use rusqlite::{Connection, params};
use serde_json::{Value, json};

const SPAN: Window = Window { from_ms: 1_797_141_600_000, to_ms: 1_797_177_600_000 };

fn line(time: &str, payload: Value) -> String {
    json!({"timestamp":time,"type":"response_item","payload":payload}).to_string() + "\n"
}

fn talk() -> String {
    [
        json!({"timestamp":"2026-12-13T05:00:00Z","type":"session_meta","payload":{"id":"t"}}).to_string() + "\n",
        line("2026-12-13T05:59:59Z", json!({"type":"message","role":"user","content":[{"type":"input_text","text":"раньше"}]})),
        line("2026-12-13T07:00:00Z", json!({"type":"message","role":"user","content":[{"type":"input_text","text":"закрой webmin"}]})),
        line("2026-12-13T07:00:01Z", json!({"type":"message","role":"developer","content":[{"type":"input_text","text":"правила"}]})),
        line("2026-12-13T07:01:00Z", json!({"type":"function_call","name":"shell","arguments":"{\"command\":\"ufw deny 10000\"}"})),
        line("2026-12-13T07:01:01Z", json!({"type":"function_call_output","output":"response_item вывод"})),
        line("2026-12-13T07:02:00Z", json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"закрыл"}]})),
        "оборванная строка \"response_item\"".into(),
    ]
    .concat()
}

/// One raw block: enough of the format to prove that a packed file is unpacked.
fn packed(data: &[u8]) -> Vec<u8> {
    let size = data.len() as u32;
    assert!(size < 128 * 1024);
    let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0xa0];
    frame.extend(size.to_le_bytes());
    frame.extend(&((size << 3) | 1).to_le_bytes()[..3]);
    frame.extend(data);
    frame
}

fn home() -> (tempfile::TempDir, Store) {
    let home = tempfile::tempdir().unwrap();
    let db = Connection::open(home.path().join("state_5.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE threads(id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, title TEXT NOT NULL, cwd TEXT NOT NULL)").unwrap();
    let (day, before) = (SPAN.from_ms / 1000, SPAN.from_ms / 1000 - 9999);
    for (id, created, updated) in [("plain", before, day + 9), ("packed", before * 1000, (day + 9) * 1000), ("gone", day, day), ("earlier", before, day - 1)] {
        let file = home.path().join(format!("{id}.jsonl"));
        db.execute("INSERT INTO threads VALUES(?1,?2,?3,?4,'Закрыть Webmin','/work')", params![id, file.to_str().unwrap(), created, updated]).unwrap();
        match id {
            "plain" | "earlier" => std::fs::write(file, talk()).unwrap(),
            "packed" => std::fs::write(home.path().join("packed.jsonl.zst"), packed(talk().as_bytes())).unwrap(),
            _ => {}
        }
    }
    let store = Store::Rollouts(home.path().into());
    (home, store)
}

#[test]
fn the_hours_are_read_from_plain_and_packed_rollouts() {
    let (_home, store) = home();
    let history = store.read(SPAN).unwrap();
    let said = |id: &str| history.entries.iter().filter(|e| e.session == id).map(|e| (e.role.as_str(), e.text.as_str())).collect::<Vec<_>>();
    let expected = [("user", "закрой webmin"), ("tool", r#"shell {"command":"ufw deny 10000"}"#), ("assistant", "закрыл")];
    assert_eq!(said("plain"), expected);
    assert_eq!(said("packed"), expected);
    assert_eq!(history.sessions.keys().collect::<Vec<_>>(), ["packed", "plain"]);
    assert_eq!(history.unread, 1, "a rollout that is gone is counted");
    assert!(store.knows(&["plain".into()]) && !store.knows(&["elsewhere".into()]));
}

#[test]
fn table_the_thread_list_mixes_seconds_and_milliseconds() {
    for (stamp, expected) in [(1_797_141_600, SPAN.from_ms), (SPAN.from_ms, SPAN.from_ms), (0, 0)] {
        assert_eq!(rollout::milliseconds(stamp), expected);
    }
}

#[test]
fn a_long_rollout_is_left_in_the_middle_when_the_space_ends() {
    let (_home, store) = home();
    let Store::Rollouts(home) = &store else { unreachable!() };
    let budget = Budget { entries: MAX_ENTRIES - 1, ..Budget::new(READ_TIME) };
    let history = rollout::read(home, SPAN, budget).unwrap();
    assert_eq!((history.entries.len(), history.stopped_at_ms), (1, Some(SPAN.from_ms)));
}
