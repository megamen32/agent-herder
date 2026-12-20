use super::*;

/// Live 20.12 17:27 MSK: three `session_register` calls failed and the owner
/// journal kept only `reason=error`, so nobody could say why afterwards.
#[test]
fn refused_call_names_its_error_code_in_the_owner_journal() {
    let fixture = Fixture::new();
    let profile = fixture.profile("chatgpt", "profile-a");
    let mut wire = Wire::open(&profile);
    let stderr = wire.stderr.clone();
    for native in ["wrong-id", "missing"] {
        let reply = wire.call(
            "session_register",
            json!({"instance_ref":"profile-a","native_session_id":native,"request_key":"refused"}),
        );
        expect_error(&reply);
        assert_eq!(
            reply["result"]["structuredContent"]["code"], "native_identity_unverified",
            "{reply}"
        );
    }
    drop(wire);
    let journal = fs::read_to_string(&stderr).unwrap();
    let refused: Vec<&str> = journal
        .lines()
        .filter(|line| {
            line.contains("\"method\":\"session_register\"") && line.contains("\"event\":\"end\"")
        })
        .collect();
    assert_eq!(refused.len(), 2, "{journal}");
    for line in refused {
        assert!(line.contains("\"reason\":\"error\""), "{line}");
        assert!(
            line.contains("\"code\":\"native_identity_unverified\""),
            "the journal must say why: {line}"
        );
    }
}
