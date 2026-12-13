use super::*;

#[test]
fn session_projection_skips_broken_records_and_preserves_models() {
    let text = r#"{"type":"user","timestamp":"2026-07-19T00:00:00Z","cwd":"/work","message":{"role":"user","content":"Inspect"}}
broken
{"type":"assistant","message":{"role":"assistant","model":"Lite","content":[{"type":"text","text":"Done"}]}}"#;
    let row = project_session("qs_test", text, "/default", "fallback", "local", false);
    assert_eq!(row["id"], "qs_test");
    assert_eq!(row["cwd"], "/work");
    assert_eq!(row["title"], "Inspect");
    assert_eq!(row["model"], "Lite");
    assert_eq!(row["messageCount"], 2);
    assert_eq!(row["lastMessage"], "Done");
}

#[test]
fn model_catalog_and_resume_arguments_are_exact() {
    assert_eq!(
        models("Models\nUltimate\nLite\nUltimate\nnot valid!\n"),
        ["Ultimate", "Lite"]
    );
    assert_eq!(
        resume_args(&["prefix".into()], "s", "Continue", Some("Ultimate")),
        [
            "prefix",
            "-p",
            "Continue",
            "--resume",
            "s",
            "--output-format",
            "json",
            "--model",
            "Ultimate"
        ]
    );
}

#[test]
fn identifiers_and_owned_stop_are_restricted() {
    assert!(valid_id("qs_test"));
    assert!(!valid_id("../secret"));
    assert!(!valid_id(""));
    assert_eq!(
        stop_owned(false, "x"),
        Some("No owned Qoder process found for session 'x'".to_string())
    );
    assert_eq!(stop_owned(true, "x"), None);
}
