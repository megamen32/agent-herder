use std::{fs, process::Command};

#[test]
fn inventory_counts_real_format_records_without_disclosing_payload() {
    let dir = std::env::temp_dir().join(format!("herder-state-inventory-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    for (name, body, field) in [(
        "human-stops.json",
        r#"{"version":1,"sessions":[{"id":"private","harness":"codex","active":true,"stop":{"id":"private","at":"now"}}]}"#,
        "active",
    )] {
        let path = dir.join(name);
        fs::write(&path, body).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_herder_state_migrate"))
            .args(["inventory", "--source"])
            .arg(path)
            .output()
            .unwrap();
        assert!(out.status.success());
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["counts"][field], 1);
        assert_eq!(report["writer_handoff"], false);
        assert!(!report.to_string().contains("private"));
    }

    let deferred = dir.join("deferred-messages.json");
    fs::write(
        &deferred,
        r#"{"version":1,"messages":[{"id":"m","sessionId":"private","message":"private","activeTurn":{"harness":"codex","identity":"turn","inputId":"key","state":"pending"}}]}"#,
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_herder_state_migrate"))
        .args(["inventory", "--source"])
        .arg(deferred)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(!String::from_utf8_lossy(&out.stdout).contains("private"));
    assert!(!String::from_utf8_lossy(&out.stderr).contains("private"));

    fs::remove_dir_all(dir).unwrap();
}
