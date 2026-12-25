use super::*;

#[test]
fn legacy_optin_alone_is_not_qwen_activation() {
    let f = Fixture::new("codex");
    f.write_scope(&f.manifest());
    fs::remove_file(f.home.join("legacy.json.qwen1024-v1")).unwrap();
    let original = fs::read(&f.state).unwrap();
    // This file would fail parsing if opened. Activation refusal comes first.
    fs::write(&f.source, b"not a transcript").unwrap();
    assert_failure(f.cli().output().unwrap(), "indexing paused");
    assert_eq!(fs::read(&f.state).unwrap(), original);
    assert!(!f.home.join("legacy.json.qwen1024-v1").exists());
}
#[test]
fn absent_scope_disabled_optin_and_deny_root_block_loading() {
    let f = Fixture::new("codex");
    assert_failure(f.cli().output().unwrap(), "RAG scope unavailable");
    f.write_scope(&f.manifest());
    fs::write(f.home.join("legacy.json.qwen1024-v1"), json!({
        "options":{"enabled":false},
        "qwen_activation":{"collection":COLLECTION,"model":MODEL,"dimensions":DIMENSIONS,"verified":true}
    }).to_string()).unwrap();
    assert_failure(f.cli().output().unwrap(), "indexing paused");
    let f = Fixture::new("codex");
    let mut m = f.manifest();
    let absent = f.project.join("absent");
    m["denied_roots"] = json!([absent]);
    m["allowed"][0]["project"] = json!(absent.join("nested"));

    f.write_scope(&m);
    assert_failure(f.cli().output().unwrap(), "RAG scope denied");
}
