use super::*;

/// Every `session_list` row says who started it: owner, agent or unknown, with a reason.
#[test]
fn session_list_rows_carry_started_by_with_a_reason() {
    let f = Fixture::new();
    for (reference, native) in [
        ("worker", "n-worker"),
        ("child", "n-child"),
        ("thread", "n-thread"),
        ("task", "n-task"),
        ("chat", "n-chat"),
        ("panel", "n-panel"),
        ("script", "n-script"),
    ] {
        f.create("alice", reference, &f.policy.instance, native);
    }
    let store = |session: &str, key: &str, record: AttributionRecord| {
        let db = Connection::open(&f.policy.db).unwrap();
        db.create_scalar_function("herder_writer_version", 0, FunctionFlags::SQLITE_UTF8, |_| Ok(3)).unwrap();
        db.execute(
            "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at) VALUES(?1,?2,?3,1,'now')",
            params![json!(["attribution", session]).to_string(), key, serde_json::to_string(&record).unwrap()],
        )
        .unwrap();
    };
    let lead = DeliveryPeer { host_id: "node".into(), harness: "codex".into(), native_session_id: "lead".into() };
    let label = |text: &str| AttributionRecord { created_by_label: Some(text.into()), ..Default::default() };
    // What a workflow (a hand-out worker, a scheduled run) and the web panel record when they create.
    store("worker", "created_by", label(herder::application::scoped_stop::attribution::LABEL_WORKFLOW));
    store("panel", "created_by", label(herder::application::scoped_stop::attribution::LABEL_WEB_PANEL));
    store("child", "created_by", AttributionRecord { created_by_session: Some(lead.clone()), parent_session: Some(lead), ..Default::default() });
    let request = catalog::Request::Sessions(catalog::Sessions::List {
        project_ref: None, node_ref: None, instance_ref: None, cursor: None, scope: None,
        archived: None, parent: None, limit: None, status: None, panel_snapshot: false, main_session_recent: false, cost_days: None,
    });
    let listed = payload(f.invoke(request, |method: &str, _: Value| {
        assert_eq!(method, "listSessions");
        Ok(json!([
            {"id":"n-worker","title":"hand-out · item"},
            {"id":"n-child"},
            {"id":"n-thread","parentThreadId":"chan_1","meta":{"kind":"thread","startSign":"project_thread"}},
            {"id":"n-task","parentThreadId":"dot_1","meta":{"startSign":"dot_task"}},
            {"id":"n-chat","meta":{"startSign":"client_chat"}},
            {"id":"n-panel"},
            // Opened by a script straight through the harness's API: nothing tells.
            {"id":"n-script","title":"Стенд панели"},
        ]))
    }));
    let by: BTreeMap<_, _> = listed["sessions"].as_array().unwrap().iter()
        .map(|row| (row["session_ref"].as_str().unwrap().to_owned(), row["startedBy"].clone()))
        .collect();
    for (reference, expected) in [
        ("worker", json!({"by":"agent","reason":"workflow"})),
        ("child", json!({"by":"agent","reason":"created_by_session"})),
        ("thread", json!({"by":"owner","reason":"project_thread"})),
        ("task", json!({"by":"agent","reason":"dot_task"})),
        ("chat", json!({"by":"owner","reason":"client_chat"})),
        ("panel", json!({"by":"owner","reason":"web_panel"})),
        ("script", json!({"by":"unknown","reason":"unknown"})),
    ] {
        assert_eq!(by.get(reference), Some(&expected), "{reference}: {listed}");
    }
}
