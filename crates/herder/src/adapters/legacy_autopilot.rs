/// Persisted v1 switch vocabulary, independent of the connected adapter's features.
pub(crate) fn legacy_autopilot_harness(id: &str) -> bool {
    matches!(
        id,
        "codex" | "opencode" | "claude" | "hermes" | "zcode" | "chatgpt" | "zai"
    )
}

#[test]
fn legacy_switch_names() {
    assert!(legacy_autopilot_harness("codex"));
    assert!(!legacy_autopilot_harness("typo"));
}
