use super::*;

#[test]
fn enrolled_sender_gets_readiness_despite_stored_parent_opt_out() {
    let dir = tempfile::tempdir().unwrap();
    let mut writer = Writer::create_file(&dir.path().join("state.db")).unwrap();
    let parent = serde_json::to_string(&record(Some(("codex", "node")), true)).unwrap();
    writer.put_setting_once(r#"["attribution","child"]"#, "created_by", &parent, "1").unwrap();
    let ready = Readiness::Planned(Plan::Stop, "done");
    record_readiness(&writer, "child", "turn", 2, ready);
    assert!(!readiness_recorded(&writer, "child", "turn"));
    writer.put_setting_once(r#"["cloud-completion","child"]"#, "turn", "{}", "3").unwrap();
    record_readiness(&writer, "child", "turn", 4, ready);
    assert!(readiness_recorded(&writer, "child", "turn"));
}

#[test]
fn stored_cloud_address_without_enrollment_does_not_settle_readiness() {
    let dir = tempfile::tempdir().unwrap();
    let mut writer = Writer::create_file(&dir.path().join("state.db")).unwrap();
    let mut chat = record(Some(("claude", "claude-web")), false);
    chat.created_by_session = None;
    let parent = serde_json::to_string(&chat).unwrap();
    writer
        .put_setting_once(r#"["attribution","child"]"#, "created_by", &parent, "1")
        .unwrap();
    record_readiness(&writer, "child", "turn", 2, Readiness::Planned(Plan::Stop, "done"));
    assert!(!readiness_recorded(&writer, "child", "turn"));
}

#[test]
fn unchanged_readiness_does_not_rewrite_the_outbox_source() {
    let dir = tempfile::tempdir().unwrap();
    let mut writer = Writer::create_file(&dir.path().join("state.db")).unwrap();
    let parent = serde_json::to_string(&record(Some(("codex", "node")), false)).unwrap();
    writer
        .put_setting_once(r#"["attribution","child"]"#, "created_by", &parent, "1")
        .unwrap();
    let ready = Readiness::Planned(Plan::Stop, "done");
    record_readiness(&writer, "child", "turn", 2, ready);
    let before = writer.connection().total_changes();
    record_readiness(&writer, "child", "turn", 3, ready);
    assert_eq!(writer.connection().total_changes(), before);
    record_readiness(&writer, "child", "next", 4, ready);
    assert!(writer.connection().total_changes() > before);
}
