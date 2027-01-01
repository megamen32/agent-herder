use super::*;

fn view(instance: &str) -> Owner {
    ("here".into(), instance.into())
}

fn other(host: &str, sessions: &[(&str, i64)]) -> Neighbour {
    Neighbour {
        key: format!("key-{host}"),
        host: Some(host.into()),
        instances: vec![json!({"instance_ref":format!("chat-{host}"),"node_ref":host})],
        sessions: sessions
            .iter()
            .map(|(id, at)| json!({"session_ref":id,"id":id,"lastActivity":at,"native":{"big":1}}))
            .collect(),
        ..Default::default()
    }
}

#[test]
fn a_call_goes_to_the_machine_that_owns_what_it_names() {
    let others = [other("b", &[("s-b", 1)]), other("c", &[("s-c", 1)])];
    for (name, args, expected) in [
        ("session_list", json!({}), Plan::Join("sessions")),
        ("session_list", json!({"scope":"all"}), Plan::Join("sessions")),
        ("sessions", json!({"action":"list"}), Plan::Join("sessions")),
        ("discover_nodes", json!({}), Plan::Join("nodes")),
        ("discover_instances", json!({}), Plan::Join("instances")),
        ("discover_instances", json!({"kind":"nodes"}), Plan::Join("nodes")),
        ("session_messages", json!({"session_ref":"s-c","last_assistant":true}), Plan::Forward(1, "session_messages")),
        ("session_list", json!({"node_ref":"here"}), Plan::Local),
        ("session_list", json!({"node_ref":"c"}), Plan::Only("sessions", 1)),
        ("session_list", json!({"node_ref":"nowhere"}), Plan::Local),
        ("session_list", json!({"scope":"mine"}), Plan::Local),
        ("session_list", json!({"cursor":"x"}), Plan::Local),
        ("session_list", json!({"parent":"p"}), Plan::Local),
        ("session_list", json!({"archived":true}), Plan::Local),
        ("session_list", json!({"instance_ref":"chat-c"}), Plan::Forward(1, "session_list")),
        ("session_messages", json!({"session_ref":"s-c"}), Plan::Forward(1, "session_messages")),
        ("session_messages", json!({"session_ref":"mine"}), Plan::Local),
        ("deliver_message", json!({"session_ref":"s-b"}), Plan::Forward(0, "deliver_message")),
        ("session_create", json!({"instance_ref":"chat-b"}), Plan::Forward(0, "session_create")),
        ("session_create", json!({"instance_ref":"own"}), Plan::Local),
        // Rules, waits and resources live in the registry of this machine.
        ("automation_list", json!({}), Plan::Local),
        ("automation_create", json!({"session_ref":"s-b"}), Plan::Local),
    ] {
        assert_eq!(plan(name, args.as_object().unwrap(), false, &[view("own")], &others), expected, "{name} {args}");
    }
}

#[test]
fn a_joined_listing_keeps_own_rows_and_names_a_silent_machine() {
    let page = json!({"sessions":[{"session_ref":"own","lastActivity":7}],"complete":true,"sources":[{"instance_ref":"own"}]});
    let (b, mut c) = (other("b", &[("old", 1), ("new", 9)]), other("c", &[("mid", 5)]));
    let all = join(page.clone(), "sessions", &[&b, &c], &Shape { limit: Some(3), status: None });
    let refs: Vec<_> = all["sessions"].as_array().unwrap().iter().map(|row| &row["session_ref"]).collect();
    assert_eq!(refs, ["new", "own", "mid"]);
    assert_eq!((&all["omitted"], &all["complete"]), (&json!(1), &json!(true)));
    assert!(all["sessions"][0].get("native").is_none());
    assert_eq!((&all["sessions"][0]["node_ref"], &all["sessions"][0]["instance_ref"]), (&json!("b"), &json!("chat-b")));
    c.error = Some("meshd_send_failed");
    let partial = join(page, "sessions", &[&b, &c], &Shape::default());
    assert_eq!((partial["sessions"].as_array().unwrap().len(), &partial["complete"]), (4, &json!(false)));
    assert_eq!(partial["sources"][2], json!({"node_ref":"c","ok":false,"error":"meshd_send_failed"}));
}

#[test]
fn a_created_session_is_known_but_not_listed_before_it_is_read() {
    let mut b = other("b", &[]);
    b.sessions.push(json!({"session_ref":"fresh"}));
    assert!(rows("sessions", &b).is_empty());
    let args = json!({"session_ref":"fresh"});
    assert_eq!(plan("session_status", args.as_object().unwrap(), false, &[view("own")], &[b]), Plan::Forward(0, "session_status"));
}

#[test]
fn a_lost_callback_is_said_and_an_unsent_write_has_no_effect() {
    let create = json!({"action":"session","prompt":"x","on_complete":"notify_parent"});
    let (args, lost) = forwarded("session_create", create.as_object().unwrap());
    assert_eq!((args, lost), (json!({"prompt":"x","on_complete":"none"}), true));
    assert!(!forwarded("session_create", json!({"on_complete":"none"}).as_object().unwrap()).1);
    assert!(!forwarded("deliver_message", json!({}).as_object().unwrap()).1);
    for (name, code, effect) in [
        ("session_messages", "meshd_send_failed", "none"),
        ("deliver_message", "meshd_send_failed", "unknown"),
        ("deliver_message", "meshd_no_herder_service", "none"),
    ] {
        let CallToolResponse::Complete(result) = answer(name, Some("b"), Err(code), false) else { panic!() };
        assert_eq!(result.structured_content.unwrap()["effect"], effect, "{name} {code}");
    }
}

#[test]
fn a_known_caller_hears_about_its_own_children_unless_it_asks_for_more() {
    let others = [other("b", &[])];
    for (name, args, expected) in [
        ("session_list", json!({}), Plan::Local),
        ("session_list", json!({"scope":"all"}), Plan::Join("sessions")),
        ("session_list", json!({"node_ref":"b"}), Plan::Only("sessions", 0)),
        ("discover_nodes", json!({}), Plan::Join("nodes")),
    ] {
        assert_eq!(plan(name, args.as_object().unwrap(), true, &[view("own")], &others), expected, "{name} {args}");
    }
}

#[test]
fn a_refused_create_stays_an_error_and_only_a_create_names_a_new_session() {
    let made = json!({"create":{"effect":"confirmed","session_ref":"s"}});
    let pending = json!({"code":"create_pending","create":{"session_ref":"s"}});
    let no = json!({"code":"invalid_model","effect":"none"});
    for (name, reply, error, session) in [
        ("session_create", Ok(made.clone()), false, Some("s")),
        ("session_create", Ok(pending), true, Some("s")),
        ("session_create", Ok(no), true, None),
        ("session_create", Err("meshd_send_failed"), true, None),
        ("session_status", Ok(made), false, None),
    ] {
        assert_eq!(created(name, &reply), session, "{name} {reply:?}");
        let CallToolResponse::Complete(result) = answer(name, Some("b"), reply.clone(), false) else { panic!() };
        assert_eq!(result.is_error == Some(true), error, "{name} {reply:?}");
    }
}

#[test]
fn a_machine_that_never_answered_is_no_row_and_a_gap_only_until_it_is_tried() {
    let page = json!({"nodes":[{"node_ref":"here"}],"complete":true});
    for (error, code, complete) in [(None, "not_read_yet", false), (Some("meshd_send_failed"), "meshd_send_failed", true)] {
        let unread = Neighbour { key: "k".into(), error, ..Default::default() };
        let all = join(page.clone(), "nodes", &[&unread], &Shape::default());
        assert_eq!((&all["complete"], &all["nodes"]), (&json!(complete), &page["nodes"]));
        assert_eq!(all["sources"], json!([{"node_ref":null,"peer":"k","ok":false,"error":code}]));
    }
}


#[test]
fn only_an_unscoped_enable_or_disable_fans_out() {
    let request = |args: Value| args.as_object().cloned().unwrap();
    let switch = request(json!({"kind":"skill","change":"disable","names":["one"]}));
    assert!(fleet_switch_args("extension_set", &switch).is_some());
    let scoped = request(json!({"kind":"skill","change":"enable","name":"one","instance_ref":"one"}));
    assert!(fleet_switch_args("extension_set", &scoped).is_none());
    let add = request(json!({"kind":"skill","change":"add","name":"one"}));
    assert!(fleet_switch_args("extension_set", &add).is_none());
}

#[test]
fn the_callback_fleet_view_requires_an_unbound_owner_and_the_exact_read() {
    let args = json!({"scope":"callback_waits"});
    assert!(callback_waits_request("session_list",args.as_object().unwrap(),true));
    assert!(!callback_waits_request("session_list",args.as_object().unwrap(),false));
    for args in [
        json!({"scope":"callback_waits","instance_ref":"other"}),
        json!({"scope":"all"}), json!({"scope":"callback_waits","parent":"other"}),
    ] {
        assert!(!callback_waits_request("session_list",args.as_object().unwrap(),true));
    }
}

#[test]
fn session_list_fills_missing_starters_without_guessing_on_older_peers() {
    let mut peer = other("b", &[("old", 9)]);
    peer.sessions.push(json!({"id":"known","startedBy":{"by":"agent","reason":"workflow"}}));
    let local = json!({"sessions":[{"id":"local","startedBy":{"by":"owner","reason":"project_thread"}}]});
    let result = join(local, "sessions", &[&peer], &Shape::default());
    let starters: Vec<_> = result["sessions"].as_array().unwrap().iter()
        .map(|r| r["startedBy"].clone()).collect();
    assert_eq!(starters, [
        json!({"by":"owner","reason":"project_thread"}),
        json!({"by":"unknown","reason":"unknown"}),
        json!({"by":"agent","reason":"workflow"}),
    ]);
    let CallToolResponse::Complete(result) = answer("session_list", Some("b"),
        Ok(json!({"sessions":[{"id":"old"}]})), false) else { panic!() };
    assert_eq!(result.structured_content.unwrap()["sessions"][0]["startedBy"],
        json!({"by":"unknown","reason":"unknown"}));
}
