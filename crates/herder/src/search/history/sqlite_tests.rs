//! The databases below have the columns and the JSON of the live ones on server-100, 25.12.2026.
use super::*;
use rusqlite::{Connection, params};

const NEW: &str = "
CREATE TABLE session_v2(id TEXT PRIMARY KEY, directory TEXT NOT NULL, title TEXT, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL);
CREATE TABLE session_message(id TEXT PRIMARY KEY, session_id TEXT NOT NULL, type TEXT NOT NULL, seq INTEGER NOT NULL, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL);
CREATE INDEX session_message_time_created_idx ON session_message(time_created);
CREATE TABLE session_part(message_id TEXT NOT NULL, session_id TEXT NOT NULL, ordinal INTEGER NOT NULL, type TEXT NOT NULL, call_id TEXT, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL, PRIMARY KEY(message_id, ordinal));
INSERT INTO session_v2 VALUES('ses_new','/work','Закрыть Webmin',50,900);
INSERT INTO session_message VALUES
 ('m1','ses_new','user',1,100,100,'{\"time\":{\"created\":100},\"text\":\"закрой webmin\",\"files\":[{\"data\":\"AAAA\"}]}'),
 ('m2','ses_new','assistant',2,110,110,'{\"content\":[],\"finish\":\"tool-calls\"}'),
 ('m3','ses_new','assistant',3,120,120,'{\"content\":[{\"type\":\"text\",\"text\":\"закрыл\"}]}'),
 ('m4','ses_new','synthetic',4,130,130,'{\"text\":\"<background-result>\"}'),
 ('m5','ses_new','user',5,500,500,'{\"text\":\"на другой день\"}'),
 ('m6','ses_new','user',6,140,140,'broken');
INSERT INTO session_part VALUES
 ('m2','ses_new',0,'reasoning',NULL,110,110,'{\"type\":\"reasoning\",\"text\":\"думаю\"}'),
 ('m2','ses_new',1,'text',NULL,110,110,'{\"type\":\"text\",\"text\":\"смотрю порт\"}'),
 ('m2','ses_new',2,'tool','c',110,110,'{\"type\":\"tool\",\"name\":\"bash\",\"state\":{\"status\":\"completed\",\"input\":{\"command\":\"ufw deny 10000\"},\"content\":[{\"type\":\"text\",\"text\":\"вывод команды\"}]}}');
";

const OLD: &str = "
CREATE TABLE session(id TEXT PRIMARY KEY, directory TEXT NOT NULL, title TEXT NOT NULL, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL);
CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT NOT NULL, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL);
CREATE TABLE part(id TEXT PRIMARY KEY, message_id TEXT NOT NULL, session_id TEXT NOT NULL, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL);
INSERT INTO session VALUES('ses_old','/old','Старая',90,200);
INSERT INTO message VALUES
 ('o1','ses_old',105,105,'{\"role\":\"user\"}'),
 ('o2','ses_old',106,106,'{\"role\":\"assistant\"}'),
 ('m1','ses_old',107,107,'{\"role\":\"user\"}');
INSERT INTO part VALUES
 ('p1','o1','ses_old',105,105,'{\"type\":\"text\",\"text\":\"проверь диск\"}'),
 ('p2','o1','ses_old',105,105,'{\"type\":\"text\",\"text\":\"напоминание\",\"synthetic\":true}'),
 ('p3','o2','ses_old',106,106,'{\"type\":\"tool\",\"tool\":\"bash\",\"state\":{\"input\":{\"command\":\"df -h\"},\"output\":\"много\"}}'),
 ('p4','o2','ses_old',106,106,'{\"type\":\"step-finish\"}'),
 ('p5','m1','ses_old',107,107,'{\"type\":\"text\",\"text\":\"копия\"}');
";

const SPAN: Window = Window { from_ms: 100, to_ms: 200 };

fn store(schemas: &[&str]) -> (tempfile::TempDir, Store) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("history.db");
    let db = Connection::open(&path).unwrap();
    for schema in schemas {
        db.execute_batch(schema).unwrap();
    }
    (directory, Store::Sqlite(path))
}

fn said(history: &History) -> Vec<(&str, i64, &str, &str)> {
    history.entries.iter().map(|e| (e.session.as_str(), e.at_ms, e.role.as_str(), e.text.as_str())).collect()
}

#[test]
fn the_hours_are_read_from_both_generations_of_tables() {
    let (_directory, store) = store(&[NEW, OLD]);
    let history = store.read(SPAN).unwrap();
    assert_eq!(
        said(&history),
        [
            ("ses_new", 100, "user", "закрой webmin"),
            ("ses_new", 110, "assistant", "смотрю порт"),
            ("ses_new", 110, "tool", r#"bash {"command":"ufw deny 10000"}"#),
            ("ses_new", 120, "assistant", "закрыл"),
            ("ses_old", 105, "user", "проверь диск"),
            ("ses_old", 106, "tool", r#"bash {"command":"df -h"}"#),
        ]
    );
    assert_eq!(history.sessions["ses_new"], Meta { title: Some("Закрыть Webmin".into()), cwd: Some("/work".into()) });
    assert_eq!((history.stopped_at_ms, history.unread), (None, 0));
}

#[test]
fn a_store_answers_only_for_sessions_it_holds() {
    let (_directory, store) = store(&[OLD]);
    assert!(store.knows(&["elsewhere".into(), "ses_old".into()]));
    assert!(!store.knows(&["elsewhere".into()]));
    assert!(!Store::Sqlite("/nonexistent/history.db".into()).knows(&["ses_old".into()]));
}

#[test]
fn a_read_without_time_says_where_it_stopped() {
    let (_directory, store) = store(&[NEW]);
    let Store::Sqlite(path) = &store else { unreachable!() };
    let history = sqlite::read(path, SPAN, Budget::new(Duration::ZERO)).unwrap();
    assert_eq!((history.entries.len(), history.stopped_at_ms), (0, Some(100)));
}

#[test]
fn a_day_among_many_is_found_by_its_time_index() {
    let (_directory, store) = store(&[NEW]);
    let Store::Sqlite(path) = &store else { unreachable!() };
    let db = Connection::open(path).unwrap();
    let plan: String = db
        .query_row("EXPLAIN QUERY PLAN SELECT id FROM session_message WHERE time_created>=?1 AND time_created<?2 AND type IN ('user','assistant') ORDER BY time_created,id LIMIT ?3", params![1, 2, 3], |row| row.get(3))
        .unwrap();
    assert!(plan.contains("session_message_time_created_idx"), "{plan}");
}

#[test]
fn table_what_a_part_says() {
    let part = |kind: &str, text: Option<&str>, name: Option<&str>, input: Option<&str>| sqlite::Part {
        kind: Some(kind.into()),
        text: text.map(Into::into),
        name: name.map(Into::into),
        input: input.map(Into::into),
    };
    for (row, expected) in [
        (part("text", Some("да"), None, None), Some(("user", "да".to_owned()))),
        (part("text", Some("  "), None, None), None),
        (part("text", None, None, None), None),
        (part("reasoning", Some("думаю"), None, None), None),
        (part("tool", None, Some("bash"), Some("ls")), Some((TOOL, "bash ls".to_owned()))),
        (part("tool", None, None, None), Some((TOOL, "tool ".to_owned()))),
    ] {
        assert_eq!(sqlite::spoken("user", row), expected.map(|(role, text)| (role.to_owned(), text)));
    }
    let long = "я".repeat(TOOL_TEXT);
    let (_, text) = sqlite::spoken("user", part("tool", None, Some("bash"), Some(&long))).unwrap();
    assert!(text.len() <= TOOL_TEXT + 5);
}
