use super::*;

fn owner_row(id: &str, reference: &str, kind: &str, parent: Value) -> Value {
    json!({
        "id": id, "session_ref": reference, "status": "idle", "lastActivity": 1000,
        "startedBy":{"by":"owner","reason":"project_thread"}, "human_stop":{"held":false},
        "archived":false, "parent":parent,
        "address":{"instance":{"node":"node","instance_id":"instance"},"native_session_id":id},
        "source":"registered_and_native", "workspace_source":"session_declaration",
        "workspace":{"node_ref":"node","path":"/work/shop","project_ref":"shop","purpose":null},
        "native":{"meta":{"kind":kind,"claudeWeb":true}}
    })
}

fn page(rows: Vec<Value>) -> Value {
    json!({"scope":"authorized_registered_sessions","main_session_recent":true,"main_session_recent_coverage":true,"complete":true,"native_coverage_complete":true,
        "next_cursor":null,"sessions":rows})
}

#[test]
fn incomplete_pages_supply_no_candidates() {
    let mut row = owner_row("chan_a", "opaque-parent", "project", Value::Null);
    row["workspace"] = Value::Null;
    row["cwd"] = json!("/work/shop");
    let list = page(vec![row]);
    for (field, value) in [
        ("complete", json!(false)),
        ("main_session_recent_coverage", json!(false)),
        ("next_cursor", json!("more")),
        ("archive_warning", json!("unverified archive state")),
        ("scope", json!("unscoped")),
        ("main_session_recent", json!(false)),
        ("sessions", Value::Null),
    ] {
        let mut partial = list.clone();
        partial[field] = value;
        let observation = page_observation(&partial, "node", "instance", |_| {
            panic!("must not resolve homes from a partial inventory")
        });
        assert_eq!(observation.coverage, Coverage::Partial, "{field}");
        assert!(observation.rows.is_empty(), "{field}");
    }
    let home = |_: &str| Some("shop".to_owned());
    let complete = page_observation(&list, "node", "instance", home);
    assert_eq!(complete.coverage, Coverage::Complete);
    assert_eq!(complete.rows.len(), 1);
    assert!(page_observation(&list, "node", "different", home)
        .rows
        .is_empty());
}

#[test]
fn only_known_project_room_receives_thread_candidate() {
    let mut parent = owner_row("chan_a", "opaque-parent", "project", Value::Null);
    parent["startedBy"] = json!({"by":"unknown","reason":"unknown"});
    let thread = owner_row("thread-a", "opaque-thread", "thread", json!("chan_a"));
    let list = page(vec![parent.clone(), thread.clone()]);
    let rows = page_rows(&list, "node", "instance", |_| None);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].row.session, "opaque-parent");
    assert_eq!(rows[0].row.home.as_deref(), Some("shop"));
    assert!(page_rows(&page(vec![thread]), "node", "instance", |_| None).is_empty());
    parent["workspace"] = Value::Null;
    let thread = owner_row("thread-a", "opaque-thread", "thread", json!("chan_a"));
    assert!(page_rows(&page(vec![parent, thread]), "node", "instance", |_| None).is_empty());
}

#[test]
fn repository_count_selects_the_room_home() {
    let mut row = owner_row("chan_a", "opaque-parent", "project", Value::Null);
    row["title"] = json!("My Project");
    for (repos, want) in [
        (json!([]), None),
        (json!(["team/shop"]), Some("shop")),
        (json!(["team/shop", "team/other"]), Some("My Project")),
    ] {
        row["native"]["meta"]["projectRepositories"] = repos;
        assert_eq!(project_room_home(&row).as_deref(), want);
    }
}

#[test]
fn standalone_notice_requires_a_native_running_turn() {
    for (status, id, expected) in [
        ("idle", json!("turn"), None),
        ("running", Value::Null, None),
        ("running", json!(""), None),
        ("running", json!("turn"), Some("turn")),
    ] {
        let row = json!({"status":status,"native":{"meta":{"activeTurnId":id}}});
        assert_eq!(active_turn(&row), expected);
    }
}

#[test]
fn unknown_archive_stop_and_child_provenance_never_supply_candidate() {
    let source = owner_row("chan_a", "opaque-parent", "project", Value::Null);
    for (field, value) in [
        ("archived", Value::Null),
        ("human_stop", Value::Null),
        ("parentSession", json!({"native_session_id":"another"})),
        ("startedBy", json!({"by":"unknown","reason":"unknown"})),
        (
            "workspace",
            json!({"node_ref":"node","path":"/tmp/shop","project_ref":"shop"}),
        ),
    ] {
        let mut row = source.clone();
        row[field] = value;
        assert!(
            page_rows(&page(vec![row]), "node", "instance", |_| None).is_empty(),
            "{field}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_main_notice_rides_one_ordinary_wake_and_never_its_own_turn() {
    use herder::application::{
        coordination::{
            main_notice,
            main_session::{self, SessionRow},
        },
        started_by::By,
    };
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let ctx = Context::now("test".into()).unwrap();
    let rows = vec![SessionRow {
        session: "fixture-session".into(),
        by: By::Owner,
        home: Some("shop".into()),
        last_activity: ctx.now_ms,
        archived: false,
        stopped: false,
        excluded: false,
        owner: None,
    }];
    let candidates =
        main_session::candidates(&rows, &[("shop".into(), Default::default())], ctx.now_ms);
    main_session::apply(
        &store,
        "shop",
        &candidates,
        ctx.now_ms,
        &ctx.at,
        &ctx.new_id,
    )
    .unwrap();
    let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
    let callback = sent.clone();
    let deliver: MainNoticeDeliver = Arc::new(move |store, due, mut args| {
        let sent = callback.clone();
        Box::pin(async move {
            // Synthetic owner: accept only the fixture's exact route.
            assert_eq!(args["session_ref"], "fixture-session");
            let claim = main_notice::attach(&store, &due, &mut args).unwrap();
            sent.lock().unwrap().push(args);
            if let Some(claim) = claim {
                main_notice::settle(&store, &due.topic, &claim, true).unwrap();
            }
            Ok(())
        })
    });
    let mut waker = Waker::default().with_main_notice_delivery(deliver.clone());
    waker
        .round(&store, true, |_| std::future::ready(Ok(())))
        .await
        .unwrap();
    while waker.settle(&store).await.unwrap() {}
    assert!(sent.lock().unwrap().is_empty());
    for i in 1..=2 {
        let ctx = Context::now("test".into()).unwrap();
        mailbox::call(&store,"mailbox_post",json!({"topic":"shop","me":"fixture-writer",
            "to":["coordinator"],"tag":"question","text":format!("question {i}"),"nonce":format!("fixture-{i}")}),&ctx).unwrap();
        let mut waker = Waker::default().with_main_notice_delivery(deliver.clone());
        waker
            .round(&store, true, |_| std::future::ready(Ok(())))
            .await
            .unwrap();
        while waker.settle(&store).await.unwrap() {}
    }
    let sent = sent.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert!(sent[0]["message"]
        .as_str()
        .unwrap()
        .contains("main session of project shop"));
    assert!(!sent[1]["message"]
        .as_str()
        .unwrap()
        .contains("main session of project shop"));
    assert!(sent.iter().all(|args| args["mode"] == "current"));
}

#[test]
fn unavailable_source_is_skipped_but_partial_source_defers_automatic_choice() {
    let now = 1001;
    let known = page_observation(
        &page(vec![owner_row(
            "chan_a",
            "opaque-fixture",
            "project",
            Value::Null,
        )]),
        "node",
        "instance",
        |_| None,
    );
    let unavailable = SourceObservation::default();
    let mut fallback = page(vec![json!({"source":"registered"})]);
    fallback["native_list_error"] = json!({"code":"source_unavailable"});
    fallback["complete"] = json!(false);
    fallback["main_session_recent_coverage"] = json!(false);
    let fallback = page_observation(&fallback, "other-node", "dead", |_| None);
    for source in [&unavailable, &fallback] {
        assert_eq!(source.coverage, Coverage::Unavailable);
        assert!(source.rows.is_empty());
    }

    let topics = [("shop".into(), Channel::default())];
    let row = known.rows.into_iter().next().unwrap().row;
    let mut older = row.clone();
    older.session = "opaque-other".into();
    let mut newer = row.clone();
    for (row, at) in [(&mut older, 999), (&mut newer, 1000)] {
        row.owner = main_session::owner_activity(&json!({
            "page": {"messages":[{"role":"user","text":"please continue","timestamp":at}],"complete":true}
        }));
    }
    for (rows, reason) in [
        (vec![row], "only_active_owner_session"),
        (vec![older, newer], "latest_owner_message"),
    ] {
        let candidates = main_session::candidates(&rows, &topics, now);
        for (other, want) in [
            (unavailable.coverage, true),
            (fallback.coverage, true),
            (Coverage::Partial, false),
        ] {
            let complete = competing_coverage([known.coverage, other]);
            assert_eq!(complete, want);
            let decision =
                main_session::decide_with_coverage(&topics[0].1, &candidates, now, complete);
            if want {
                assert!(
                    matches!(
                        decision,
                        main_session::Decision::Assign { ref session, explicit: false, reason: actual, .. }
                            if session == "opaque-fixture" && actual == reason
                    ),
                    "{decision:?}"
                );
            } else {
                assert_eq!(decision, main_session::Decision::Keep);
            }
        }
    }
}
