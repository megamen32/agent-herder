use super::*;

#[test]
fn pages_keep_rows_and_use_final_completion_or_failure() {
    let first = json!({"sessions":[1],"next_cursor":"c","complete":false});
    let Page::Next(pages, cursor) = Pages::default().accept(Ok(first)) else {
        panic!()
    };
    assert_eq!(cursor, "c");
    let Page::Done(Ok(data)) = pages
        .clone()
        .accept(Ok(json!({"sessions":[2],"complete":true})))
    else {
        panic!()
    };
    assert_eq!(data["sessions"], json!([1, 2]));
    assert_eq!(data["complete"], true);
    assert!(data["next_cursor"].is_null());
    for (reply, reason) in [
        (Err("owner_deadline"), "owner_deadline"),
        (
            Ok(json!({"sessions":[1],"next_cursor":"c"})),
            "invalid_cursor",
        ),
        (Ok(json!({"complete":true})), "fleet_invalid_response"),
    ] {
        let Page::Done(Ok(data)) = pages.clone().accept(reply) else {
            panic!()
        };
        assert_eq!(data["sessions"], json!([1]));
        assert_eq!(data["complete"], false);
        assert_eq!(data["error"], reason);
    }
}

#[test]
fn only_unaddressed_listings_go_to_all() {
    for tool in [
        "discover_instances",
        "discover_nodes",
        "discover_projects",
        "discover_models",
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
