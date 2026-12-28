use super::config::{Config, Snapshot};
use std::path::PathBuf;

#[test]
fn outbox_config_preserves_receipt_defaults_and_overrides() {
    let config = Config::parse(Snapshot {
        home: Some("/home/user".into()),
        cwd: Some("/work".into()),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(
        config.receipts,
        PathBuf::from("/home/user/.local/state/agent-herder/autopilot-live/receipts.json")
    );

    let config = Config::parse(Snapshot {
        home: Some("/home/user".into()),
        cwd: Some("/work".into()),
        receipts_dir: Some("relative/receipts".into()),
    })
    .unwrap();
    assert_eq!(
        config.receipts,
        PathBuf::from("/work/relative/receipts/receipts.json")
    );
}
