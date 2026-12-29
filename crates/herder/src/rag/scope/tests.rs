use super::*;
use serde_json::json;

fn synthetic(relative: &str) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(r"C:\synthetic").join(relative)
    } else {
        PathBuf::from("/synthetic").join(relative)
    }
}
fn record() -> serde_json::Value {
    let source = synthetic("owner").join("file.jsonl");
    json!({"harness":"codex","source":source,"project":synthetic("allowed"),
        "owner_profile":synthetic("protected").join("profile.json"),"principal":"owner",
        "address":{"instance":{"node":"node","instance_id":"instance"},"native_session_id":"native"},
        "session_ref":"registered-ref","file":source,"device":1,"inode":2})
}
fn manifest(record: serde_json::Value) -> String {
    json!({"version":2,"denied_roots":[synthetic("blocked")],"allowed":[record]}).to_string()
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
    let denied = [synthetic("blocked")];
    assert!(excluded(
        &denied,
        &synthetic("blocked").join("file"),
        &synthetic("allowed")
    ));
    assert!(excluded(
        &denied,
        &synthetic("file"),
        &synthetic("blocked").join("project")
    ));
    assert!(!excluded(
        &denied,
        &synthetic("file"),
        &synthetic("allowed")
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

#[cfg(not(unix))]
#[test]
fn unsupported_scope_rejects_before_manifest_source_or_activation_read() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("fixture-manifest.json");
    assert!(matches!(IndexScope::configured(), Err("RAG scope unsupported platform")));
    assert!(matches!(IndexScope::read(path.clone()), Err("RAG scope unsupported platform")));
    std::fs::write(&path, b"fixture content must not be opened").unwrap();
    assert!(matches!(IndexScope::read(path.clone()), Err("RAG scope unsupported platform")));
    assert!(matches!(read_private_activation(&path), Err("RAG scope unsupported platform")));
    assert!(matches!(paths::open_source(&path, 1, 2), Err("RAG scope unsupported platform")));
    assert_eq!(std::fs::read(&path).unwrap(), b"fixture content must not be opened");
}
