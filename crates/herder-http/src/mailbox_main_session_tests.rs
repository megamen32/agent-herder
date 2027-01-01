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
fn incomplete_or_cross_instance_page_cannot_supply_a_new_holder() {
    let mut list = page(vec![owner_row(
        "chan_a",
        "opaque-parent",
        "project",
        Value::Null,
    )]);
    list["complete"] = json!(false);
    assert!(page_rows(&list, "node", "instance", false, |_| None).is_empty());
    list["complete"] = json!(true);
    assert!(page_rows(&list, "node", "different", false, |_| None).is_empty());
}

#[test]
fn only_known_project_room_receives_thread_candidate() {
    let mut parent = owner_row("chan_a", "opaque-parent", "project", Value::Null);
    parent["startedBy"] = json!({"by":"unknown","reason":"unknown"});
    let thread = owner_row("thread-a", "opaque-thread", "thread", json!("chan_a"));
    let list = page(vec![parent.clone(), thread.clone()]);
    let rows = page_rows(&list, "node", "instance", false, |_| None);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].session, "opaque-parent");
    assert_eq!(rows[0].home.as_deref(), Some("shop"));
    assert!(page_rows(&page(vec![thread]), "node", "instance", false, |_| None).is_empty());
    parent["workspace"] = Value::Null;
    let thread = owner_row("thread-a", "opaque-thread", "thread", json!("chan_a"));
    assert!(page_rows(
        &page(vec![parent, thread]),
        "node",
        "instance",
        false,
        |_| None
    )
    .is_empty());
}

#[test]
fn default_disabled_and_project_exclusion() {
    let settings = main_session::Settings::from_document(&json!({}));
    assert!(!settings.enabled("shop"));
    let settings = main_session::Settings::from_document(
        &json!({"mail":{"main_session":{"on":true,"off":["shop"]}}}),
    );
    assert!(!settings.enabled("shop"));
    assert!(settings.enabled("other"));
    assert!(!main_session::Settings::from_document(
        &json!({"mail":{"main_session":{"on":"true"}}})
    )
    .enabled("other"));
}

#[test]
fn notice_intent_is_only_for_assignment_never_a_turn() {
    let none = notice(
        "shop",
        &main_session::Decision::Renew {
            member: "member".into(),
        },
    );
    assert!(none.is_none());
    let yes = notice(
        "shop",
        &main_session::Decision::Assign {
            member: "member".into(),
            session: "opaque-parent".into(),
            explicit: false,
            reason: "fixture",
        },
    )
    .unwrap();
    assert_eq!(yes.session, "opaque-parent");
    assert_eq!(yes.member, "member");
    assert!(!yes.starts_turn);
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
            page_rows(&page(vec![row]), "node", "instance", false, |_| None).is_empty(),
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
fn two_same_owner_sources_require_known_empty_competitor_before_automatic_assignment() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let ctx = Context::now("test".into()).unwrap();
    let mut row = owner_row("fixture-session", "opaque-fixture", "project", Value::Null);
    row["lastActivity"] = json!(ctx.now_ms - 1);
    let known = page_observation(&page(vec![row]), "node", "instance", false, |_| None);
    assert!(known.complete);
    assert_eq!(known.rows.len(), 1);
    let mut cross = page(vec![owner_row(
        "foreign",
        "foreign-ref",
        "project",
        Value::Null,
    )]);
    cross["sessions"][0]["address"]["instance"]["instance_id"] = json!("foreign-instance");
    assert!(!page_observation(&cross, "node", "instance", false, |_| None).complete);
    let failed = page_observation(
        &Value::Null,
        "second-node",
        "second-instance",
        false,
        |_| None,
    );
    assert!(!failed.complete && failed.rows.is_empty());
    let mut overflow = page(vec![]);
    overflow["complete"] = json!(false);
    assert!(
        !page_observation(&overflow, "second-node", "second-instance", false, |_| None).complete
    );
    let empty = page_observation(
        &page(vec![]),
        "second-node",
        "second-instance",
        false,
        |_| None,
    );
    assert!(empty.complete && empty.rows.is_empty());

    let topics = vec![("shop".into(), Channel::default())];
    let candidates = main_session::candidates(&known.rows, &topics, ctx.now_ms);
    let complete = coverage([&known, &failed]);
    assert!(!complete);
    assert_eq!(
        main_session::apply_with_coverage(
            &store,
            "shop",
            &candidates,
            ctx.now_ms,
            &ctx.at,
            &ctx.new_id,
            complete
        )
        .unwrap(),
        main_session::Decision::Keep
    );
    assert!(store
        .read(&store.topic_path("shop").unwrap())
        .unwrap()
        .addresses
        .is_empty());
    let complete = coverage([&known, &empty]);
    assert!(complete);
    assert!(matches!(
        main_session::apply_with_coverage(
            &store,
            "shop",
            &candidates,
            ctx.now_ms,
            &ctx.at,
            &ctx.new_id,
            complete
        )
        .unwrap(),
        main_session::Decision::Assign {
            explicit: false,
            ..
        }
    ));
}
