use super::*;

#[test]
fn capacity_spawn_decision_table() {
    for (started, expected) in [
        (true, CapacitySpawnDecision::Retain),
        (false, CapacitySpawnDecision::Release),
    ] {
        assert_eq!(capacity_spawn_decision(started), expected);
    }
}

#[test]
fn capacity_failed_spawn_does_not_read_config() {
    let turn = json!({"id":"t1","error":{"codexErrorInfo":"serverOverloaded"}});
    let seen = Mutex::new(HashSet::from(["other".to_owned()]));
    let attempts = std::cell::Cell::new(0);
    let config_calls = std::cell::Cell::new(0);
    for _ in 0..2 {
        observe_with_launcher(&turn, &seen, |_| {
            launch_with_config(
                || {
                    config_calls.set(config_calls.get() + 1);
                    ("http://fixture.invalid".to_owned(), false)
                },
                |_| {
                    attempts.set(attempts.get() + 1);
                    Err(std::io::Error::other("fixture spawn failure"))
                },
            )
        });
    }
    assert_eq!(
        config_calls.get(),
        0,
        "a refused diagnostic spawn must not consume the recovery RPC budget"
    );
    assert_eq!(attempts.get(), 2);
    assert_eq!(*seen.lock().unwrap(), HashSet::from(["other".to_owned()]));
}

#[test]
fn capacity_successful_spawn_receives_config_once_after_admission() {
    let turn = json!({"id":"t1","error":{"codexErrorInfo":"serverOverloaded"}});
    let seen = Mutex::new(HashSet::new());
    let events = std::cell::RefCell::new(Vec::new());
    let receiver = std::cell::RefCell::new(None);
    for _ in 0..2 {
        observe_with_launcher(&turn, &seen, |_| {
            launch_with_config(
                || {
                    events.borrow_mut().push("config");
                    ("http://fixture.invalid".to_owned(), true)
                },
                |channel| {
                    events.borrow_mut().push("spawn");
                    *receiver.borrow_mut() = Some(channel);
                    Ok(())
                },
            )
        });
    }
    assert_eq!(*events.borrow(), vec!["spawn", "config"]);
    assert_eq!(
        receiver.into_inner().unwrap().try_recv().unwrap(),
        ("http://fixture.invalid".to_owned(), true)
    );
    assert!(seen.lock().unwrap().contains("t1"));
}

#[test]
fn capacity_disconnected_worker_does_not_release_successful_spawn() {
    let turn = json!({"id":"t1","error":{"codexErrorInfo":"serverOverloaded"}});
    let seen = Mutex::new(HashSet::new());
    let attempts = std::cell::Cell::new(0);
    let config_calls = std::cell::Cell::new(0);
    for _ in 0..2 {
        observe_with_launcher(&turn, &seen, |_| {
            launch_with_config(
                || {
                    config_calls.set(config_calls.get() + 1);
                    ("http://fixture.invalid".to_owned(), false)
                },
                |receiver| {
                    attempts.set(attempts.get() + 1);
                    drop(receiver);
                    Ok(())
                },
            )
        });
    }
    assert_eq!(attempts.get(), 1);
    assert_eq!(config_calls.get(), 1);
    assert!(seen.lock().unwrap().contains("t1"));
}

#[test]
fn capacity_failed_spawn_can_be_observed_again() {
    let turn = json!({"id":"t1","error":{"codexErrorInfo":"serverOverloaded"}});
    let seen = Mutex::new(HashSet::from(["other".to_owned()]));
    let attempts = std::cell::Cell::new(0);
    for _ in 0..2 {
        observe_with_launcher(&turn, &seen, |_| {
            attempts.set(attempts.get() + 1);
            Err(std::io::Error::other("fixture spawn failure"))
        });
    }
    assert_eq!(attempts.get(), 2);
    assert_eq!(*seen.lock().unwrap(), HashSet::from(["other".to_owned()]));
}

#[test]
fn capacity_successful_spawn_is_observed_once() {
    let turn = json!({"id":"t1","error":{"codexErrorInfo":"serverOverloaded"}});
    let seen = Mutex::new(HashSet::new());
    let attempts = std::cell::Cell::new(0);
    for _ in 0..2 {
        observe_with_launcher(&turn, &seen, |_| {
            attempts.set(attempts.get() + 1);
            Ok(())
        });
    }
    assert_eq!(attempts.get(), 1);
    assert!(seen.lock().unwrap().contains("t1"));
}

#[test]
fn capacity_inflight_reservation_prevents_duplicate_launch() {
    let turn = json!({"id":"t1","error":{"codexErrorInfo":"serverOverloaded"}});
    let seen = Mutex::new(HashSet::new());
    let attempts = std::cell::Cell::new(0);
    observe_with_launcher(&turn, &seen, |_| {
        attempts.set(attempts.get() + 1);
        // Launch and configuration run after the reservation lock is released.
        assert!(seen.try_lock().is_ok());
        observe_with_launcher(&turn, &seen, |_| {
            attempts.set(attempts.get() + 1);
            Ok(())
        });
        Ok(())
    });
    assert_eq!(attempts.get(), 1);
    assert!(seen.lock().unwrap().contains("t1"));
}

#[test]
fn capacity_admission_table() {
    let cases = [
        (
            "non-overload",
            json!({"id":"t1","error":{"codexErrorInfo":"usageLimitExceeded"}}),
            false,
            None,
        ),
        ("no-error", json!({"id":"t1"}), false, None),
        (
            "no-id",
            json!({"error":{"codexErrorInfo":"serverOverloaded"}}),
            false,
            None,
        ),
        (
            "numeric-id",
            json!({"id":7,"error":{"codexErrorInfo":"serverOverloaded"}}),
            false,
            None,
        ),
        (
            "seen",
            json!({"id":"t1","error":{"codexErrorInfo":"serverOverloaded"}}),
            true,
            None,
        ),
        (
            "camel",
            json!({"id":"t1","error":{"codexErrorInfo":"serverOverloaded"}}),
            false,
            Some("t1"),
        ),
        (
            "snake",
            json!({"id":"t1","error":{"codex_error_info":"server_overloaded"}}),
            false,
            Some("t1"),
        ),
        (
            "camel-presence-wins",
            json!({"id":"t1","error":{"codexErrorInfo":null,"codex_error_info":"serverOverloaded"}}),
            false,
            None,
        ),
        (
            "camel-code-wins",
            json!({"id":"t1","error":{"codexErrorInfo":"other","codex_error_info":"serverOverloaded"}}),
            false,
            None,
        ),
        (
            "empty-id",
            json!({"id":"","error":{"codexErrorInfo":"serverOverloaded"}}),
            false,
            Some(""),
        ),
        (
            "camel-snake-code",
            json!({"id":"t1","error":{"codexErrorInfo":"server_overloaded"}}),
            false,
            Some("t1"),
        ),
        (
            "snake-camel-code",
            json!({"id":"t1","error":{"codex_error_info":"serverOverloaded"}}),
            false,
            Some("t1"),
        ),
    ];
    for (name, turn, already_seen, expected) in cases {
        let seen = if already_seen {
            HashSet::from(["t1".to_owned()])
        } else {
            HashSet::new()
        };
        let decision =
            expected.map_or(CapacityObservation::Ignore, CapacityObservation::Observe);
        assert_eq!(
            capacity_observation_decision(&turn, &seen),
            decision,
            "{name}"
        );
    }
}

#[test]
fn capacity_endpoint_host_table() {
    for (endpoint, expected) in [
        ("bad url", None),
        ("", None),
        ("ftp://example.test/x", None),
        ("http://localhost:19090/v1", Some("localhost")),
        ("https://example.test/x", Some("example.test")),
    ] {
        assert_eq!(endpoint_host(endpoint).as_deref(), expected, "{endpoint:?}");
    }
}

#[test]
fn capacity_route_classification_table() {
    for (name, host, ip, device, tun_flags_present, vpn) in [
        ("no-host", None, None, None, false, None),
        ("dns-failure", Some("api.example"), None, None, false, None),
        (
            "no-route",
            Some("api.example"),
            Some("203.0.113.8"),
            None,
            false,
            None,
        ),
        (
            "no-device",
            Some("api.example"),
            Some("203.0.113.8"),
            None,
            true,
            None,
        ),
        (
            "wireguard",
            Some("api.example"),
            Some("203.0.113.8"),
            Some("wg0"),
            false,
            Some(true),
        ),
        (
            "tun",
            Some("api.example"),
            Some("203.0.113.8"),
            Some("tun0"),
            false,
            Some(true),
        ),
        (
            "tap",
            Some("api.example"),
            Some("203.0.113.8"),
            Some("tap0"),
            false,
            Some(true),
        ),
        (
            "tailscale",
            Some("api.example"),
            Some("203.0.113.8"),
            Some("tailscale0"),
            false,
            Some(true),
        ),
        (
            "utun",
            Some("api.example"),
            Some("203.0.113.8"),
            Some("utun0"),
            false,
            Some(true),
        ),
        (
            "ethernet",
            Some("api.example"),
            Some("203.0.113.8"),
            Some("eth0"),
            false,
            Some(false),
        ),
        (
            "unknown-device",
            Some("api.example"),
            Some("203.0.113.8"),
            Some("mystery0"),
            false,
            Some(false),
        ),
        (
            "tun-flags",
            Some("api.example"),
            Some("203.0.113.8"),
            Some("mystery0"),
            true,
            Some(true),
        ),
        (
            "case-sensitive",
            Some("api.example"),
            Some("203.0.113.8"),
            Some("WG0"),
            false,
            Some(false),
        ),
    ] {
        assert_eq!(
            classify_route(host, ip, device, tun_flags_present),
            RouteClassification {
                host,
                resolved_ip: ip,
                route_dev: device,
                vpn_interface_up: vpn
            },
            "{name}",
        );
    }
}

#[test]
fn diagnostic_resolves_host_and_has_utc_timestamp() {
    // Fixed observations: no DNS, routing table, sysfs or clock, so the result does not depend on the host.
    let record = diagnostic_record(DiagnosticObservation {
        turn_id: "turn",
        provider: "custom",
        endpoint: "http://localhost:19090/v1",
        proxy_env_set: false,
        resolved: Some("127.0.0.1"),
        route: Some("lo"),
        tun_flags_present: false,
        utc: "2026-12-18T00:00:00.000Z",
    });
    assert_eq!(record["provider"], "custom");
    assert_eq!(record["host"], "localhost");
    assert!(record["resolved_ip"].is_string());
    assert!(record["route_dev"].is_string());
    assert!(
        record["utc"]
            .as_str()
            .is_some_and(|value| value.ends_with('Z'))
    );
}
