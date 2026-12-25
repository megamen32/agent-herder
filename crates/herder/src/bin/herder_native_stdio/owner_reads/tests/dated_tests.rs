use super::*;
use herder::search::messages::IndexedMessage;

fn dated(query: &str, from: &str, to: &str) -> catalog::Request {
    catalog::Request::Search(catalog::Search::Indexed(catalog::IndexedSearch {
        query: query.into(),
        project: None,
        harnesses: None,
        from: Some(from.into()),
        to: Some(to.into()),
        limit: None,
        mode: catalog::SearchMode::Exact,
    }))
}

fn at(time: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(time).unwrap().timestamp_millis()
}

/// A web harness: herder knows only the messages it has read, and the page is never opened.
fn web(chats: &[(&str, &str, &str)]) -> Fixture {
    let mut f = Fixture::new();
    f.policy.harness = "chatgpt".into();
    for (id, _, _) in chats {
        f.create("alice", id, &f.policy.instance, &format!("native-{id}"));
    }
    let authority = f.index_v5();
    for (id, time, text) in chats {
        let session = SessionRef((*id).into());
        let grant = session_read_grant(&identity("alice"), &f.policy, &f.policy.instance, &session).unwrap();
        let message = IndexedMessage {
            message_id: format!("{id}-1"),
            message_no: 1,
            role: "user".into(),
            text: (*text).into(),
            finished_at: None,
            timestamp_ms: Some(at(time)),
            is_final: false,
        };
        authority
            .observe_session_messages(&identity("alice"), &[grant], &session, &f.policy.instance, &[message], true)
            .unwrap();
    }
    f
}

fn found(result: &Value) -> Vec<&str> {
    result["results"].as_array().unwrap_or_else(|| panic!("{result}")).iter().map(|row| row["session_ref"].as_str().unwrap()).collect()
}

#[test]
fn a_search_takes_the_hours_the_owner_names() {
    let f = web(&[
        ("night", "2026-12-13T02:00:00Z", "needle at night"),
        ("day", "2026-12-13T09:00:00Z", "needle by day"),
        ("evening", "2026-12-13T20:00:00Z", "needle in the evening"),
    ]);
    let result = payload(f.invoke(dated("needle", "2026-12-13T09:09:00+03:00", "2026-12-13T18:46:00+03:00"), never));
    assert_eq!(found(&result), ["day"], "{result}");
}

#[test]
fn a_full_day_is_not_hidden_by_better_matches_of_other_days() {
    let names: Vec<_> = (0..14).map(|n| format!("other-{n}")).collect();
    let mut chats: Vec<_> = names.iter().map(|id| (id.as_str(), "2026-12-20T09:00:00Z", "needle needle needle")).collect();
    let long = format!("needle {}", "word ".repeat(400));
    chats.push(("wanted", "2026-12-13T09:00:00Z", &long));
    let result = payload(web(&chats).invoke(dated("needle", "2026-12-13", "2026-12-13"), never));
    assert_eq!(found(&result), ["wanted"], "{result}");
}

#[test]
fn a_day_without_a_query_lists_who_worked() {
    let f = web(&[
        ("late", "2026-12-13T12:00:00Z", "second task"),
        ("early", "2026-12-13T09:00:00Z", "first task"),
        ("other", "2026-12-14T09:00:00Z", "another day"),
    ]);
    let result = payload(f.invoke(dated("", "2026-12-13", "2026-12-13"), never));
    assert_eq!(found(&result), ["early", "late"], "{result}");
}

#[test]
fn a_time_that_cannot_be_read_is_named() {
    let result = payload(web(&[]).invoke(dated("needle", "вчера", "2026-12-13"), never));
    assert_eq!(result["code"], "invalid_time", "{result}");
    assert!(result["correction"].as_str().unwrap().contains("2026-12-13T09:09:00+03:00"), "{result}");
}

/// OpenCode's own database: a session herder knows, one it never opened, and one of another principal.
fn own_history(f: &Fixture) -> herder::search::history::Store {
    let path = f.root.join("opencode.db");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE session_v2(id TEXT PRIMARY KEY, directory TEXT NOT NULL, title TEXT, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL);
         CREATE TABLE session_message(id TEXT PRIMARY KEY, session_id TEXT NOT NULL, type TEXT NOT NULL, seq INTEGER NOT NULL, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL);
         CREATE TABLE session_part(message_id TEXT NOT NULL, session_id TEXT NOT NULL, ordinal INTEGER NOT NULL, type TEXT NOT NULL, call_id TEXT, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL, PRIMARY KEY(message_id, ordinal));",
    )
    .unwrap();
    for (id, directory, hour) in [("native-owned", "/work/site", 9), ("never-opened", "/other", 10), ("native-foreign", "/work", 11)] {
        let time = at(&format!("2026-12-13T{hour:02}:00:00Z"));
        db.execute("INSERT INTO session_v2 VALUES(?1,?2,'Webmin',?3,?3)", params![id, directory, time]).unwrap();
        db.execute(
            "INSERT INTO session_message VALUES('m-'||?1,?1,'user',1,?2,?2,?3)",
            params![id, time, json!({"text":"закрой webmin, пароль token=ghp_abcdefghijklmnopqrstuvwxyz0123456789"}).to_string()],
        )
        .unwrap();
    }
    herder::search::history::Store::Sqlite(path)
}

fn ask(f: &Fixture, project: Option<&str>, store: Option<herder::search::history::Store>) -> Value {
    let catalog::Request::Search(catalog::Search::Indexed(mut input)) = dated("webmin", "2026-12-13", "2026-12-13") else { unreachable!() };
    input.project = project.map(str::to_owned);
    let window = herder::search::history::Window::parse(input.from.as_deref(), input.to.as_deref()).unwrap().unwrap();
    super::dated::answer(&identity("alice"), &f.policy, &f.policy.instance, &input, window, store, &never).unwrap()
}

#[test]
fn a_session_herder_never_opened_is_found_in_the_harness_history() {
    let f = Fixture::new();
    f.own();
    f.create("bob", "foreign", &f.policy.instance, "native-foreign");
    let store = own_history(&f);
    let result = ask(&f, None, Some(store.clone()));
    let rows: Vec<_> = result["results"].as_array().unwrap().iter().map(|row| (row["session_id"].clone(), row["session_ref"].clone())).collect();
    assert_eq!(rows, [(json!("native-owned"), json!("owned")), (json!("never-opened"), Value::Null)], "{result}");
    assert_eq!((&result["source"], &result["complete"]), (&json!("harness_history"), &json!(true)), "{result}");
    assert_eq!(result["results"][0]["first_at"], "2026-12-13T09:00:00Z");
    assert!(!result.to_string().contains("ghp_abcdef"), "{result}");

    let result = ask(&f, Some("/work"), Some(store));
    assert_eq!(found(&result), ["owned"], "{result}");
}

#[test]
fn a_store_of_another_machine_does_not_answer() {
    let f = Fixture::new();
    f.create("alice", "elsewhere", &f.policy.instance, "native-elsewhere");
    let store = own_history(&f);
    f.index_v5();
    let result = ask(&f, None, Some(store));
    assert_eq!((&result["source"], &result["total_hits"]), (&json!("herder_index"), &json!(0)), "{result}");
    assert_eq!((&result["complete"], &result["unread_sessions"]), (&json!(false), &json!(1)), "{result}");
}

/// The account's list tells when each session lived, so only those that could have worked then stay unknown.
#[test]
fn a_session_that_lived_at_another_time_is_not_unknown() {
    let mut f = web(&[("read", "2026-12-13T09:00:00Z", "needle by day")]);
    f.policy.harness = "claude".into();
    for id in ["ended", "began-later", "alive", "unlisted"] {
        f.create("alice", id, &f.policy.instance, &format!("native-{id}"));
    }
    let native = |method: &str, _: Value| -> Result<Value, ReadError> {
        assert_eq!(method, "listSessions", "no session is opened");
        Ok(json!([
            {"id":"native-ended","lastActivity":"2026-12-12T20:00:00Z"},
            {"id":"native-began-later","lastActivity":"2026-12-20T20:00:00Z","meta":{"createdAt":"2026-12-14T00:00:00Z"}},
            {"id":"native-alive","lastActivity":"2026-12-20T20:00:00Z","meta":{"createdAt":"2026-12-10T00:00:00Z"}},
            // What herder has read counts, whatever the list says.
            {"id":"native-read","title":"Close webmin","lastActivity":"2026-12-01T00:00:00Z"}]))
    };
    let result = payload(f.invoke(dated("needle", "2026-12-13", "2026-12-13"), native));
    assert_eq!(found(&result), ["read"], "{result}");
    assert_eq!(result["results"][0]["title"], "Close webmin", "{result}");
    assert_eq!((&result["unread_sessions"], &result["coverage"]), (&json!(2), &json!("partial")), "{result}");

    let gone = |_: &str, _: Value| -> Result<Value, ReadError> { Err(ReadError("offline".into())) };
    let result = payload(f.invoke(dated("needle", "2026-12-13", "2026-12-13"), gone));
    assert_eq!((found(&result), &result["unread_sessions"]), (vec!["read"], &json!(4)), "{result}");
}
