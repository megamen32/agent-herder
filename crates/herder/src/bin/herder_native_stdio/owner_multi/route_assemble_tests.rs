use super::route_assemble::{
    WaitItem, classify_wait_status, finish_listing, lift_shared_notes, merge_rows, paged_answer,
    source_complete, wait_status_answer,
};
use serde_json::{Map, Value, json};

fn ok_wait(migration: Value) -> Value {
    json!({"version":1,"configured":true,"complete":true,"blocked":false,"mapped":true,
        "observedAt":"2026-12-18T00:00:00Z","migration":migration})
}

#[test]
fn wait_status_shape_failures_have_their_codes() {
    let base = ok_wait(json!({"configured":false,"required_epoch":null}));
    assert!(classify_wait_status(&base).is_ok());
    for (key, value) in [
        ("version", json!(2)),
        ("configured", json!(false)),
        ("complete", json!(false)),
        ("blocked", json!("no")),
        ("mapped", json!(null)),
        ("observedAt", json!(5)),
    ] {
        let mut bad = base.clone();
        bad[key] = value;
        assert_eq!(
            classify_wait_status(&bad),
            Err("process_wait_unavailable"),
            "{key}"
        );
    }
}

#[test]
fn migration_proof_is_reported_only_when_configured() {
    let mut no_proof = ok_wait(json!(null));
    no_proof.as_object_mut().unwrap().remove("migration");
    assert_eq!(
        classify_wait_status(&no_proof),
        Err("legacy_migration_unavailable")
    );
    let configured = ok_wait(json!({"configured":true,"required_epoch":3}));
    let item = classify_wait_status(&configured).unwrap();
    assert_eq!(
        item.migration,
        Some(json!({"configured":true,"required_epoch":3}))
    );
    let unconfigured = ok_wait(json!({"configured":false,"required_epoch":null}));
    assert_eq!(classify_wait_status(&unconfigured).unwrap().migration, None);
    let pending = ok_wait(json!({"configured":false,"required_epoch":2}));
    assert_eq!(
        classify_wait_status(&pending),
        Err("legacy_migration_unavailable")
    );
}

#[test]
fn mapped_and_blocked_flags_are_read_as_true_only() {
    let mut value = ok_wait(json!({"configured":false,"required_epoch":null}));
    value["mapped"] = json!(false);
    value["blocked"] = json!(true);
    assert_eq!(
        classify_wait_status(&value).unwrap(),
        WaitItem {
            observed: json!("2026-12-18T00:00:00Z"),
            migration: None,
            mapped: false,
            blocked: true,
        }
    );
}

#[test]
fn wait_status_answer_table() {
    let mapped = json!({"mapped":true});
    let blocking = json!({"blocked":true,"mapped":false});
    let cases = [
        (
            0,
            vec![],
            None,
            vec![],
            None,
            Err("harness_authority_not_configured"),
        ),
        (
            1,
            vec![mapped.clone()],
            None,
            vec![],
            Some(json!("t")),
            Ok(json!({"mapped":true,"migration_authorities":[]})),
        ),
        (
            2,
            vec![json!({"mapped":true,"id":1}), json!({"mapped":true,"id":2})],
            None,
            vec![json!({"p":1})],
            Some(json!("t")),
            Ok(
                json!({"version":1,"configured":true,"complete":true,"blocked":true,
                "reason":"ambiguous_native_session","mapped":true,"sessionRefs":[],"ruleRefs":[],
                "observedAt":"t","migration_authorities":[{"p":1}]}),
            ),
        ),
        (
            2,
            vec![mapped.clone()],
            Some(blocking.clone()),
            vec![],
            None,
            Ok(json!({"blocked":true,"mapped":false,"migration_authorities":[]})),
        ),
        (
            1,
            vec![],
            None,
            vec![],
            Some(json!("t")),
            Ok(
                json!({"version":1,"configured":true,"complete":true,"blocked":false,
                "reason":"native_session_not_registered","mapped":false,"sessionRefs":[],
                "ruleRefs":[],"observedAt":"t","migration_authorities":[]}),
            ),
        ),
    ];
    for (count, mapped, blocking_unmapped, migrations, observed, expected) in cases {
        assert_eq!(
            wait_status_answer(count, mapped, blocking_unmapped, migrations, observed),
            expected
        );
    }
}

#[test]
fn merged_rows_skip_duplicates_in_order() {
    let mut rows = vec![json!({"id":1})];
    merge_rows(
        &mut rows,
        &[json!({"id":1}), json!({"id":2}), json!({"id":2})],
    );
    assert_eq!(rows, vec![json!({"id":1}), json!({"id":2})]);
}

#[test]
fn source_completeness_uses_coverage_for_hits_and_complete_otherwise() {
    let coverage = json!({"coverage":"complete","complete":false});
    let flag = json!({"coverage":"partial","complete":true});
    assert!(source_complete(&coverage, true, true));
    assert!(!source_complete(&flag, true, true));
    assert!(source_complete(&flag, true, false));
    assert!(!source_complete(&flag, false, false));
}

#[test]
fn paged_answer_rejects_a_foreign_cursor_and_pages_fifty() {
    let args = Map::new();
    let rows: Vec<Value> = (0..120).map(|i| json!({"i":i})).collect();
    let first = paged_answer("sessions", &args, &rows, &[], true, "p").unwrap();
    assert_eq!(first["sessions"].as_array().unwrap().len(), 50);
    assert_eq!(first["has_more"], json!(true));
    let cursor = first["next_cursor"].clone();
    assert!(cursor.is_string());
    let mut with_cursor = Map::new();
    with_cursor.insert("cursor".into(), json!("bogus"));
    assert_eq!(
        paged_answer("sessions", &with_cursor, &rows, &[], true, "p"),
        Err("invalid_cursor")
    );
}

#[test]
fn paged_answer_lifts_shared_notes_and_keeps_its_cursor() {
    let args = Map::new();
    let rows: Vec<Value> = (0..120).map(|i| json!({"i":i})).collect();
    let sources = vec![
        json!({"instance_ref":"a","result":{"limitations":["same"],"searchError":"down","complete":true}}),
        json!({"instance_ref":"b","result":{"limitations":["same"],"searchError":"down","complete":true}}),
    ];
    let first = paged_answer("sessions", &args, &rows, &sources, true, "p").unwrap();
    assert_eq!(first["limitations"], json!(["same"]));
    assert_eq!(first["searchError"], json!("down"));
    assert_eq!(first["sessions"].as_array().unwrap().len(), 50);
    for source in first["sources"].as_array().unwrap() {
        assert!(source["result"].get("limitations").is_none());
        assert!(source["result"].get("searchError").is_none());
    }
    let mut next = Map::new();
    next.insert("cursor".into(), first["next_cursor"].clone());
    let second = paged_answer("sessions", &next, &rows, &sources, true, "p").unwrap();
    assert_eq!(second["limitations"], json!(["same"]));
    assert_eq!(second["searchError"], json!("down"));
    assert_eq!(second["sessions"][0], json!({"i":50}));
}

#[test]
fn plain_listing_totals_only_for_hits_and_indexed() {
    let args = Map::new();
    let rows = vec![json!({"id":1})];
    let sessions = finish_listing("sessions", false, &args, &rows, &[], true, false, 0);
    assert!(sessions.get("total_hits").is_none());
    assert_eq!(sessions["sessions"], json!([{"id":1}]));
    let hits = finish_listing("hits", false, &args, &rows, &[], false, true, 7);
    assert_eq!(hits["total_hits"], json!(7));
    assert_eq!(hits["has_more"], json!(true));
    assert_eq!(hits["coverage"], json!("partial"));
}

#[test]
fn a_dated_answer_joins_the_owners_in_order_and_says_where_it_was_cut() {
    let row = |id: &str, at: &str| json!({"session_id":id,"source":"exact","first_at":at});
    let rows = [row("late", "2026-12-13T12:00:00Z"), row("early", "2026-12-13T07:00:00Z"), row("noon", "2026-12-13T09:00:00Z")];
    let answer = |limit: usize, sources: &[Value]| {
        let args = json!({"query":"","from":"2026-12-13","limit":limit});
        finish_listing("results", true, args.as_object().unwrap(), &rows, sources, true, false, 3)
    };
    let ids = |value: &Value| value["results"].as_array().unwrap().iter().map(|row| row["session_id"].clone()).collect::<Vec<_>>();

    let whole = answer(3, &[]);
    assert_eq!((ids(&whole), &whole["complete"], &whole["hits"]), (vec![json!("early"), json!("noon"), json!("late")], &json!(true), &json!([])));
    assert!(whole.get("continue_from").is_none());

    let cut = answer(2, &[]);
    assert_eq!((ids(&cut).len(), &cut["has_more"], &cut["continue_from"]), (2, &json!(true), &json!("2026-12-13T12:00:00Z")));

    let cut_by_owner = answer(3, &[json!({"result":{"continue_from":"2026-12-13T13:00:00Z"}})]);
    assert_eq!(cut_by_owner["continue_from"], "2026-12-13T13:00:00Z");
}

#[test]
fn shared_notes_lift_once_and_partial_notes_stay() {
    let src = |result: Value| json!({"instance_ref":"i","result":result});
    let cases = [
        (
            "all equal",
            vec![
                src(json!({"limitations":["same"],"searchError":"down","count":1})),
                src(json!({"limitations":["same"],"searchError":"down","count":2})),
            ],
            Some(json!(["same"])),
            Some(json!("down")),
            vec![
                json!({"instance_ref":"i","result":{"count":1}}),
                json!({"instance_ref":"i","result":{"count":2}}),
            ],
        ),
        (
            "one differs",
            vec![
                src(json!({"limitations":["one"],"searchError":"down"})),
                src(json!({"limitations":["two"],"searchError":"down"})),
            ],
            None,
            Some(json!("down")),
            vec![
                json!({"instance_ref":"i","result":{"limitations":["one"]}}),
                json!({"instance_ref":"i","result":{"limitations":["two"]}}),
            ],
        ),
        (
            "one source failed",
            vec![
                src(json!({"limitations":["same"],"searchError":"down"})),
                json!({"instance_ref":"j","error":{"code":"source_unavailable"}}),
            ],
            Some(json!(["same"])),
            Some(json!("down")),
            vec![
                json!({"instance_ref":"i","result":{}}),
                json!({"instance_ref":"j","error":{"code":"source_unavailable"}}),
            ],
        ),
        (
            "single source",
            vec![src(json!({"limitations":["only"],"searchError":"down"}))],
            Some(json!(["only"])),
            Some(json!("down")),
            vec![json!({"instance_ref":"i","result":{}})],
        ),
        (
            "shared lines between differing lists",
            vec![
                src(json!({"limitations":["Only the newest registered sessions were searched.","2 sessions of this span have no readable record left."]})),
                src(json!({"limitations":["Only the newest registered sessions were searched.","5 sessions are being read right now: ask again in half a minute."]})),
            ],
            Some(json!(["Only the newest registered sessions were searched."])),
            None,
            vec![
                json!({"instance_ref":"i","result":{"limitations":["2 sessions of this span have no readable record left."]}}),
                json!({"instance_ref":"i","result":{"limitations":["5 sessions are being read right now: ask again in half a minute."]}}),
            ],
        ),
        (
            "no notes",
            vec![src(json!({"count":1})), src(json!({"count":2}))],
            None,
            None,
            vec![
                json!({"instance_ref":"i","result":{"count":1}}),
                json!({"instance_ref":"i","result":{"count":2}}),
            ],
        ),
    ];
    for (name, sources, limitations, search_error, expected_sources) in cases {
        let mut answer = json!({"complete":true,"sources":sources});
        lift_shared_notes(&mut answer);
        assert_eq!(answer.get("limitations").cloned(), limitations, "{name}");
        assert_eq!(answer.get("searchError").cloned(), search_error, "{name}");
        assert_eq!(answer["sources"], json!(expected_sources), "{name}");
        assert_eq!(answer["complete"], json!(true), "{name}");
    }
}

#[test]
fn finish_listing_lifts_notes_every_source_shares() {
    let args = json!({"query":"x"});
    let rows = vec![json!({"session_ref":"s","session_id":"s","source":"exact",
        "first_at":"2026-12-13T07:00:00Z","score":1,"excerpt":"e"})];
    let sources = vec![
        json!({"instance_ref":"a","result":{"limitations":["same"],"searchError":"down",
            "semantic":"available","complete":true,"continue_from":null}}),
        json!({"instance_ref":"b","result":{"limitations":["same"],"searchError":"down",
            "semantic":"available","complete":true,"continue_from":null}}),
    ];
    let answer = finish_listing(
        "results",
        true,
        args.as_object().unwrap(),
        &rows,
        &sources,
        false,
        false,
        1,
    );
    assert_eq!(answer["limitations"], json!(["same"]));
    assert_eq!(answer["searchError"], json!("down"));
    assert_eq!(answer["complete"], json!(false));
    assert_eq!(answer["coverage"], json!("partial"));
    assert_eq!(answer["semantic"], json!("available"));
    assert_eq!(answer["total_hits"], json!(1));
    assert_eq!(answer["has_more"], json!(false));
    assert_eq!(answer["hits"], json!([{"session_ref":"s","excerpt":"e"}]));
    for source in answer["sources"].as_array().unwrap() {
        assert!(source["result"].get("limitations").is_none());
        assert!(source["result"].get("searchError").is_none());
        assert_eq!(source["result"]["semantic"], json!("available"));
    }
}

#[test]
fn fleet_session_page_shows_recent_starters_before_an_older_first_instance() {
    // The global read used to take 50 Codex rows before looking at any other
    // owner binding, then sort only those 50 rows.
    let mut rows: Vec<_> = (0..50)
        .map(|i| json!({"id":format!("old-{i}"),"lastActivity":1798485147005_i64,
            "startedBy":{"by":"unknown","reason":"unknown"}}))
        .collect();
    rows.extend([
        json!({"id":"worker","lastActivity":"2026-12-31T17:02:43.069Z",
            "startedBy":{"by":"agent","reason":"workflow"}}),
        json!({"id":"thread","lastActivity":"2026-12-31T17:01:16.956383Z",
            "startedBy":{"by":"owner","reason":"project_thread"}}),
    ]);
    let first = paged_answer("sessions", &Map::new(), &rows, &[], true, "p").unwrap();
    assert_eq!(first["sessions"][0], rows[50]);
    assert_eq!(first["sessions"][1], rows[51]);
    let args = Map::from_iter([("cursor".into(), first["next_cursor"].clone())]);
    let next = paged_answer("sessions", &args, &rows, &[], true, "p").unwrap();
    assert_eq!(next["sessions"], json!([rows[48], rows[49]]));
}
