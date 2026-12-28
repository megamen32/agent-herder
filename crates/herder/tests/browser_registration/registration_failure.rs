use super::*;
use std::time::Instant;

/// Live 20.12 17:27 MSK: three `session_register` calls failed and the owner
/// journal kept only `reason=error`, so nobody could say why afterwards.
#[test]
fn refused_call_names_its_error_code_in_the_owner_journal() {
    let fixture = Fixture::new();
    let profile = fixture.profile("chatgpt", "profile-a");
    let mut wire = Wire::open(&profile);
    let stderr = wire.stderr.clone();
    let contention = Instant::now() + Duration::from_secs(30);
    let mut codes = Vec::new();
    for native in ["wrong-id", "missing"] {
        let code = loop {
            let reply = wire.call(
                "session_register",
                json!({"instance_ref":"profile-a","native_session_id":native,"request_key":"refused"}),
            );
            expect_error(&reply);
            let code = reply["result"]["structuredContent"]["code"]
                .as_str()
                .expect("refusal code")
                .to_owned();
            // A loaded owner may answer sqlite_busy first; that reply is retryable.
            if code != "registration_store_unavailable" || Instant::now() > contention {
                break code;
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        assert_eq!(code, "native_identity_unverified", "{native}");
        codes.push(code);
    }
    drop(wire);
    let journal = fs::read_to_string(&stderr).unwrap();
    let refused: Vec<&str> = journal
        .lines()
        .filter(|line| {
            line.contains("\"method\":\"session_register\"") && line.contains("\"event\":\"end\"")
        })
        .collect();
    assert!(refused.len() >= codes.len(), "{journal}");
    for line in &refused {
        assert!(line.contains("\"reason\":\"error\""), "{line}");
        assert!(
            line.contains("\"code\":"),
            "the journal must say why: {line}"
        );
    }
    for code in &codes {
        assert!(
            refused
                .iter()
                .any(|line| line.contains(&format!("\"code\":\"{code}\""))),
            "{code} missing from the journal: {journal}"
        );
    }
}
