use super::*;

#[test]
fn composite_cursor_selects_only_remaining_owners() {
    let token = encode(
        "session_list",
        &[("b".into(), Position(Some("native".into()), 0))].into(),
    );
    let args = json!({"cursor":token});
    assert_eq!(Position::default().request(args.clone()), json!({}));
    assert_eq!(
        Position(Some("native".into()), 1).request(args.clone()),
        json!({"cursor":"native"})
    );
    let plans = plan("session_list", &args, ["a", "b"]).unwrap();
    assert_eq!(plans, vec![(1, Position(Some("native".into()), 0))]);
    assert_eq!(plan("session_list", &args, ["a"]), Err("invalid_cursor"));
    assert_eq!(plan("discover_nodes", &args, ["b"]), Err("invalid_cursor"));
    for bad in [json!("%%%"), json!("e30"), json!(1), json!("")] {
        assert_eq!(
            plan("session_list", &json!({"cursor":bad}), ["a"]),
            Err("invalid_cursor")
        );
    }
}

#[test]
fn an_indivisible_row_does_not_hide_other_owners() {
    let huge = json!({"sessions":["x".repeat(super::super::wire::LIMIT)],"complete":true});
    let small = json!({"sessions":[1],"complete":true});
    let result = bounded(
        "session_list",
        vec![
            ("a", Position::default(), Ok(huge)),
            ("b", Position::default(), Ok(small)),
        ],
    )
    .unwrap();
    assert_eq!(result["sessions"], json!([1]));
    assert_eq!(result["sources"][0]["error"], "owner_row_too_large");
    assert_eq!(result["complete"], false);
}

#[test]
fn bounded_page_replays_trimmed_rows_before_advancing_native_cursor() {
    let rows = ["a".repeat(70000), "b".repeat(70000)];
    let page = json!({"sessions":rows,"next_cursor":"later","complete":false});
    let first = bounded(
        "session_list",
        vec![
            ("a", Position::default(), Ok(page.clone())),
            ("b", Position::default(), Err("owner_deadline")),
        ],
    )
    .unwrap();
    assert_eq!(first["sessions"], json!([rows[0]]));
    assert_eq!(first["sources"][1]["error"], "owner_deadline");
    assert_eq!(first["complete"], false);
    assert!(
        serde_json::to_vec(&json!({"ok":true,"result":first}))
            .unwrap()
            .len()
            <= super::super::wire::LIMIT
    );
    let resume = |data: &Value| {
        plan(
            "session_list",
            &json!({"cursor":data["next_cursor"]}),
            ["a", "b"],
        )
        .unwrap()
        .remove(0)
        .1
    };
    assert_eq!(resume(&first), Position(None, 1));
    let second = bounded("session_list", vec![("a", resume(&first), Ok(page))]).unwrap();
    assert_eq!(second["sessions"], json!([rows[1]]));
    assert_eq!(resume(&second), Position(Some("later".into()), 0));
}

#[test]
fn trimming_mesh_metadata_keeps_only_the_scoped_callback_proof() {
    // Oversized optional metadata may disappear, but an explicitly scoped
    // callback graph must remain verifiably from its named owner.
    for proof in [json!(true), json!(false), json!("not a proof")] {
        let page = json!({
            "scope": "authorized_callback_waits",
            "process_waits_complete": proof,
            "sessions": [{"session_ref": "child"}],
            "external_waits": [{"waiter": "parent", "kind": "timer"}],
            "complete": true,
            "next_cursor": null,
            "unused_metadata": "x".repeat(super::super::wire::LIMIT),
        });
        let result = bounded("session_list", vec![("a", Position::default(), Ok(page))]).unwrap();
        assert_eq!(result["sessions"], json!([{"session_ref":"child"}]));
        assert_eq!(
            result["external_waits"],
            json!([{"waiter":"parent","kind":"timer"}])
        );
        assert_eq!(result["sources"][0]["instance_ref"], "a");
        assert_eq!(result["sources"][0]["ok"], true);
        let mut expected = json!({"scope":"authorized_callback_waits"});
        if proof.is_boolean() {
            expected["process_waits_complete"] = proof;
        }
        assert_eq!(result["sources"][0]["result"], expected);
        assert!(super::super::wire::success_bytes(&result).len() <= super::super::wire::LIMIT);
    }
    let ordinary = bounded(
        "session_list",
        vec![(
            "a",
            Position::default(),
            Ok(json!({"scope":"all","complete":true,"sessions":[1],
            "unused_metadata":"x".repeat(super::super::wire::LIMIT)})),
        )],
    )
    .unwrap();
    assert!(ordinary["sources"][0].get("result").is_none());
}

#[test]
fn only_unaddressed_listings_go_to_all() {
    for tool in [
        "discover_instances",
        "discover_nodes",
        "discover_projects",
        "discover_models",
        "extension_list",
        "session_list",
        "worker_list",
        "search_sessions",
    ] {
        assert_eq!(route(tool, &json!({})), Route::All);
    }
    assert_eq!(route("sessions", &json!({"action":"list"})), Route::All);
    assert_eq!(route("session_create", &json!({})), Route::Primary);
    assert_eq!(
        route("session_create", &json!({"action":"list"})),
        Route::Primary
    );
    assert_eq!(
        route("session_list", &json!({"session_ref":"s"})),
        Route::Session("s")
    );
    assert_eq!(
        route(
            "session_list",
            &json!({"instance_ref":"b","session_ref":"s"})
        ),
        Route::Instance("b")
    );
}

#[test]
fn resolve_only_one_certain_match() {
    assert_eq!(unique([Some(false), Some(true)]), Some(1));
    assert_eq!(unique([Some(true), Some(true)]), None);
    assert_eq!(unique([None, Some(true)]), None);
    assert_eq!(unique([Some(false)]), None);
}

#[test]
fn models_require_an_owner_but_instance_discovery_does_not() {
    for (tool, args) in [
        ("discover_models", json!({})),
        ("extension_list", json!({})),
        ("discover", json!({"action":"extensions"})),
        ("discover", json!({"action":"models"})),
    ] {
        let args = owner_args(tool, args, "b", "n");
        assert_eq!(args["instance_ref"], "b");
        assert!(crate::mcp::catalog::dispatch(tool, args).is_ok());
    }
    assert_eq!(
        owner_args("discover_instances", json!({}), "a", "n"),
        json!({})
    );
    assert_eq!(
        owner_args("session_inventory", json!({}), "a", "n"),
        json!({"node_ref":"n","instance_ref":"a"})
    );
}

#[test]
fn merge_deduplicates_and_reports_partial_and_failed_sources() {
    let data = merge([
        ("a", Ok(json!({"nodes":[1,1],"complete":true}))),
        ("b", Ok(json!({"nodes":[1,2],"complete":false}))),
        ("c", Err("fleet_owner_refused")),
    ]);
    assert_eq!(data["nodes"], json!([1, 2]));
    assert_eq!(data["complete"], false);
    assert_eq!(data["sources"][0]["ok"], true);
    assert_eq!(data["sources"][1]["complete"], false);
    assert_eq!(data["sources"][2]["error"], "fleet_owner_refused");
    assert_eq!(
        merge([("a", Ok(json!({"models":["m"]})))])["complete"],
        true
    );
    assert_eq!(
        merge([("a", Ok(json!({"models":[],"error":"busy"})))])["complete"],
        false
    );
    assert_eq!(
        merge([("a", Ok(json!({"hits":[],"coverage":"complete"})))])["complete"],
        true
    );
    assert!(!source_complete(&json!({"complete":true}), false, false));
}

#[test]
fn compact_rows_of_one_instance_are_named_and_addressed_rows_are_left_alone() {
    let page = json!({"sessions":[{"id":"x"},{"id":"y","address":{}}],"complete":true});
    assert_eq!(
        named(page, "one", "b"),
        json!({"sessions":[{"id":"x","instance_ref":"one","node_ref":"b"},{"id":"y","address":{}}],"complete":true})
    );
    assert_eq!(named(json!({"nodes":[1]}), "one", "b")["nodes"], json!([1]));
}

#[test]
fn paged_model_catalog_survives_fleet_fanout_and_resumes_owner_cursor() {
    let owner = json!({"models":[{"id":"m0"},{"id":"m1"}],"next_cursor":"2"});
    let first = bounded("discover_models", vec![("a", Position::default(), Ok(owner))]).unwrap();
    assert_eq!(first["models"], json!([{"id":"m0"},{"id":"m1"}]));
    assert_eq!(first["complete"], false);
    let args = json!({"cursor":first["next_cursor"],"include_all":true,"limit":2});
    let (_, position) = plan("discover_models", &args, ["a"]).unwrap().remove(0);
    let request = owner_args("discover_models", position.request(args), "a", "n");
    assert_eq!(request["cursor"], "2");
    assert!(crate::mcp::catalog::dispatch("discover_models", request).is_ok());
    let last = bounded("discover_models", vec![
        ("a", position, Ok(json!({"models":[{"id":"m2"}]}))),
    ]).unwrap();
    assert_eq!(last["models"], json!([{"id":"m2"}]));
    assert_eq!(last["complete"], true);
    assert!(last["next_cursor"].is_null());
}
