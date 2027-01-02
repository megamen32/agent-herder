//! Compatibility for v1 policy files and the old unscoped environment settings.
//! These settings predate an adapter identity in their persisted representation.
pub const LEGACY_AUTOPILOT_OWNER: &str = "codex";
pub const LEGACY_AUTOPILOT_INGRESS: &str = "codex-stop-hook-v1";
pub const LEGACY_AUTOPILOT_SWITCHES: &[&str] = &[
    LEGACY_AUTOPILOT_OWNER, "opencode", "claude", "hermes", "zcode", "chatgpt", "zai",
];
