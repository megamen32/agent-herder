use super::*;
use serde_json::json;

fn record() -> serde_json::Value {
    json!({"harness":"codex","source":"/synthetic/owner/file.jsonl","project":"/synthetic/allowed",
        "owner_profile":"/synthetic/protected/profile.json","principal":"owner","address":{"instance":{"node":"node","instance_id":"instance"},"native_session_id":"native"},
        "session_ref":"registered-ref","file":"/synthetic/owner/file.jsonl","device":1,"inode":2})
}
fn manifest(record: serde_json::Value) -> String {
    json!({"version":2,"denied_roots":["/synthetic/blocked"],"allowed":[record]}).to_string()
}
#[test]
fn legacy_manifest_and_incomplete_identity_fail_closed() {
    assert!(
        parse("deny\t/synthetic/blocked\nallow\tcodex\t/synthetic/file\t/synthetic/allowed\n")
            .is_err()
    );
    assert!(parse(&manifest(record())).is_ok());
    for key in [
        "principal",
        "owner_profile",
        "address",
        "session_ref",
        "file",
        "inode",
    ] {
        let mut bad = record();
        bad.as_object_mut().unwrap().remove(key);
        assert!(parse(&manifest(bad)).is_err(), "accepted missing {key}");
    }
}
#[test]
fn capabilities_not_harness_literal_select_exact_source_identity() {
    let mut sqlite = record();
    sqlite["harness"] = json!("opencode");
    sqlite["source"] = json!("native");
    assert!(parse(&manifest(sqlite.clone())).is_ok());
    sqlite["source"] = json!("other");
    assert!(parse(&manifest(sqlite)).is_err());
    let mut unsupported = record();
    unsupported["harness"] = json!("unsupported");
    assert!(parse(&manifest(unsupported)).is_err());
}
#[test]
fn deny_roots_exclude_source_and_project_and_owner_scope_is_distinct() {
    let denied = [PathBuf::from("/synthetic/blocked")];
    assert!(excluded(
        &denied,
        Path::new("/synthetic/blocked/file"),
        Path::new("/synthetic/allowed")
    ));
    assert!(excluded(
        &denied,
        Path::new("/synthetic/file"),
        Path::new("/synthetic/blocked/project")
    ));
    assert!(!excluded(
        &denied,
        Path::new("/synthetic/file"),
        Path::new("/synthetic/allowed")
    ));
    let instance = InstanceRef {
        node: crate::domain::address::NodeRef("node".into()),
        instance_id: "instance".into(),
    };
    assert_ne!(
        owner_scope("owner-a", &instance, "generation", "fixture"),
        owner_scope("owner-b", &instance, "generation", "fixture")
    );
    assert_ne!(
        owner_scope("owner-a", &instance, "generation", "fixture"),
        owner_scope("owner-a", &instance, "new-generation", "fixture")
    );
}
