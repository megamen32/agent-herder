use super::wire::*;
use serde_json::json;

const PEER: &str = "ab56f645792b4e4a0c93745ba5b252f468087b8087447ec06d975e62e1b94504";

#[test]
fn endpoint_ids_are_64_lowercase_hex() {
    for (value, ok) in [(PEER, true), (&PEER[..63], false), ("AB56f645792b4e4a0c93745ba5b252f468087b8087447ec06d975e62e1b94504", false), ("", false)] {
        assert_eq!(is_endpoint_id(value), ok, "{value}");
    }
}

#[test]
fn read_only_tools_are_recognized_and_everything_else_is_a_write() {
    for (tool, read) in [
        ("discover_instances", true), ("session_list", true), ("session_messages", true),
        ("job_get", true), ("search_sessions", true), ("session_status", true),
        ("session_create", false), ("deliver_message", false), ("session_stop", false), ("resource_acquire", false),
    ] {
        assert_eq!(is_read_only(tool), read, "{tool}");
    }
}

#[test]
fn reads_get_fresh_task_ids_and_writes_reuse_their_idempotency_key() {
    assert_eq!(task_id("session_list", &json!({"idempotency_key":"k"}), "n1"), "herder:session_list:n1");
    assert_eq!(task_id("deliver_message", &json!({"idempotency_key":"k"}), "n1"), "herder:deliver_message:k");
    assert_eq!(task_id("deliver_message", &json!({"requestKey":"r"}), "n2"), "herder:deliver_message:r");
    assert_eq!(task_id("deliver_message", &json!({}), "n3"), "herder:deliver_message:n3");
    assert_eq!(task_id("x", &json!({"idempotency_key":"k".repeat(400)}), "n").len(), 256);
}

#[test]
fn send_body_addresses_the_herder_service_on_the_peer_key() {
    let bytes = send_body(PEER, "t1", "session_list", &json!({"limit":5})).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let compat = crate::application::fleet::compat::advertisement();
    assert_eq!(value, json!({"peer":PEER,"service":"herder","task_id":"t1","body":{
        "tool":"session_list","arguments":{"limit":5},"herder":compat
    }}));
    assert_eq!(send_body("server-44", "t", "x", &json!({})), Err(MeshdFailure::PeerUnknown));
    assert_eq!(send_body(PEER, "t", "x", &json!({"m":"a".repeat(LIMIT)})), Err(MeshdFailure::TooLarge));
}

#[test]
fn http_request_carries_length_only_for_post() {
    assert_eq!(http_request("GET", "/v1/peers", b""), b"GET /v1/peers HTTP/1.1\r\nHost: meshd\r\nConnection: close\r\n\r\n".to_vec());
    let post = String::from_utf8(http_request("POST", "/v1/send", b"{}")).unwrap();
    assert!(post.contains("Content-Type: application/json\r\nContent-Length: 2\r\n\r\n{}"));
}

#[test]
fn http_responses_parse_status_and_json_body() {
    let ok = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"peers\":[]}";
    assert_eq!(parse_http_response(&ok[..]), Err(MeshdFailure::Invalid));
    let ok = b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\n\r\n{\"peers\":[]}";
    assert_eq!(parse_http_response(ok), Ok((200, json!({"peers":[]}))));
    let bad = b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 23\r\n\r\n{\"error\":\"send_failed\"}";
    assert_eq!(parse_http_response(bad), Ok((502, json!({"error":"send_failed"}))));
    assert_eq!(parse_http_response(b"garbage"), Err(MeshdFailure::Invalid));
}

#[test]
fn peers_and_send_replies_are_classified() {
    assert_eq!(parse_peers(200, &json!({"peers":[PEER]})).unwrap().len(), 1);
    assert_eq!(parse_peers(404, &json!({})), Err(MeshdFailure::Unavailable));
    assert_eq!(parse_send_reply(200, &json!({"ok":true,"result":{"a":1}})), Ok(json!({"a":1})));
    assert_eq!(parse_send_reply(200, &json!({"ok":false,"code":"human_stop_active"})), Err(MeshdFailure::Refused("human_stop_active")));
    assert_eq!(parse_send_reply(200, &json!({"ok":false,"code":"weird"})), Err(MeshdFailure::Refused("fleet_owner_refused")));
    assert_eq!(parse_send_reply(502, &json!({"error":"send_failed"})), Err(MeshdFailure::SendFailed));
    assert_eq!(parse_send_reply(200, &json!({"x":1})), Err(MeshdFailure::Invalid));
}

#[test]
fn failures_fall_back_only_when_nothing_can_run_twice() {
    use AfterFailure::*;
    let fb = Some("https");
    assert!(matches!(after_failure("h", "deliver_message", MeshdFailure::Unavailable, fb), Fallback(w) if w.contains("meshd_unavailable") && w.contains("https")));
    assert!(matches!(after_failure("h", "deliver_message", MeshdFailure::PeerUnknown, fb), Fallback(_)));
    assert!(matches!(after_failure("h", "session_list", MeshdFailure::SendFailed, fb), Fallback(_)));
    assert_eq!(after_failure("h", "deliver_message", MeshdFailure::SendFailed, fb), Fail("meshd_send_failed"));
    assert_eq!(after_failure("h", "session_list", MeshdFailure::Refused("human_stop_active"), fb), Fail("human_stop_active"));
    assert_eq!(after_failure("h", "session_list", MeshdFailure::Unavailable, None), Fail("meshd_unavailable"));
}

#[test]
fn inbound_envelopes_from_meshd_are_parsed_and_checked() {
    let raw = json!({"peer":PEER,"task_id":"t","body":{"tool":"session_list","arguments":{"limit":1}}}).to_string();
    assert_eq!(parse_inbound(raw.as_bytes()), Ok(Inbound{peer:PEER.into(),task_id:"t".into(),tool:"session_list".into(),arguments:json!({"limit":1}),protocol_version:None}));
    for bad in [
        json!({"peer":"x","task_id":"t","body":{"tool":"a"}}),
        json!({"peer":PEER,"body":{"tool":"a/b"}}),
        json!({"peer":PEER,"body":{}}),
    ] {
        assert_eq!(parse_inbound(bad.to_string().as_bytes()), Err("invalid_request"));
    }
    assert_eq!(parse_inbound(b"not json"), Err("invalid_request"));
}

#[test]
fn allowlist_narrows_roster_admission() {
    let allowed = parse_allowed(Some(&format!("{PEER}, junk ,")));
    assert_eq!(allowed.len(), 1);
    assert!(admits(PEER, &allowed));
    assert!(!admits(&"0".repeat(64), &allowed));
    assert!(admits(&"0".repeat(64), &parse_allowed(None)));
}

#[test]
fn replies_are_bounded() {
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&encode_reply(Ok(json!(1)))).unwrap(), json!({"ok":true,"result":1}));
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&encode_reply(Err("x"))).unwrap(), json!({"ok":false,"code":"x"}));
    let big = encode_reply(Ok(json!("a".repeat(LIMIT))));
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&big).unwrap()["code"], "fleet_reply_too_large");
}

#[test]
fn socket_candidates_prefer_explicit_then_system_then_user() {
    assert_eq!(socket_candidates(Some("/x/core.sock"), Some("u"), Some("/run/user/1")), vec!["/x/core.sock"]);
    assert_eq!(socket_candidates(None, Some("u"), Some("/run/user/1")), vec!["/var/lib/meshd/core.sock", "/run/user/1/mesh-core/core.sock", "/run/mesh-core-u/core.sock"]);
    assert_eq!(socket_candidates(Some("relative"), None, None), vec!["/var/lib/meshd/core.sock"]);
}

#[test]
fn herder_host_ids_resolve_to_roster_keys() {
    let status = json!({"roster":{"nodes":[
        {"name":"server-100","node_id":"a0968b5d578d85b719291952306b602aa4f50fe4ec6e314168d1a1d23b8a4410"},
        {"name":"server-44","node_id":PEER},
        {"name":"mac-mini","node_id":"a1aea002b98636b3472b7055fb728d57cd9585746c8c68af435cc787b08c4d35"},
        {"name":"mac-m1","node_id":"d6b8e2f65cf7dda61861ba1a2f18bbc7622727bd2208e5f6db0c968b829cc54c"},
        {"name":"broken","node_id":"nope"}]}});
    let roster = parse_roster(200, &status).unwrap();
    assert_eq!(roster.len(), 4);
    for (host, key) in [
        ("roomhacker-server-100", Some("a0968b5d")),
        ("server-44", Some("ab56f645")),
        ("mac-mini-2012.lan", Some("a1aea002")),
        ("mac-m1", Some("d6b8e2f6")),
        ("MacBook-Pro-User.local", None),
        ("server-4", None),
        (PEER, Some("ab56f645")),
    ] {
        assert_eq!(resolve_node(host, &roster).map(|k| k[..8].to_owned()).as_deref(), key, "{host}");
    }
    assert_eq!(parse_roster(503, &json!({})), Err(MeshdFailure::Unavailable));
}

#[test]
fn a_letter_keeps_its_key_per_author_and_topic_so_a_retry_never_writes_twice() {
    let post = |me: &str, topic: &str, nonce: &str| json!({"me":me,"topic":topic,"nonce":nonce,"text":"x"});
    let same = task_id("mailbox_post", &post("coordinator-88", "ops", "n1"), "r1");
    assert_eq!(same, task_id("mailbox_post", &post("coordinator-88", "ops", "n1"), "r2"));
    let (me, topic, nonce) = ("a".repeat(128), "t".repeat(64), "n".repeat(60));
    let long = |last: &str| task_id("mailbox_post", &post(&me, &topic, &format!("{nonce}{last}")), "r");
    assert_ne!(long("1"), long("2"), "a cut key would answer the second letter with the first one's reply");
    assert_ne!(same, task_id("mailbox_post", &post("coordinator-99", "ops", "n1"), "r1"), "two authors");
    assert_ne!(same, task_id("mailbox_post", &post("coordinator-88", "dev", "n1"), "r1"), "two topics");
    assert_ne!(task_id("mailbox_post", &post("a:b", "c", "n"), "r"), task_id("mailbox_post", &post("a", "b:c", "n"), "r"));
    assert_eq!(task_id("mailbox_post", &json!({"me":"a","topic":"t"}), "r9"), "herder:mailbox_post:r9", "no nonce, no key");
}
