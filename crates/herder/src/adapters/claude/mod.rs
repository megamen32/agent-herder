//! Claude Code's native boundary is the existing scoped AHAP transport.
//! Claude-specific operations remain capability-driven by the runner handshake.

pub mod inventory;
pub(super) mod native;
mod web;
// The SDK owns a persistent query, canUseTool callbacks and per-input replay
// receipts. A spawned CLI child proves neither admission nor turn ownership.
pub(crate) fn cli_selected(sdk: Option<&str>) -> bool {
    matches!(sdk, Some("0" | "false" | "no"))
}

pub async fn serve() -> std::io::Result<()> {
    if !cli_selected(std::env::var("ENABLE_CLAUDE_SDK").ok().as_deref()) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "Claude SDK requires the TS backend; set ENABLE_CLAUDE_SDK=false only for CLI/Web",
        ));
    }
    super::qoder_port::serve_claude().await
}
#[cfg(test)]
mod native_tests;
pub const HARNESS: &str = "claude";

pub fn supported_models(methods: &[String]) -> bool {
    methods.iter().any(|method| method == "supportedModels")
}

#[cfg(test)]
mod tests {
    use super::supported_models;

    #[test]
    fn model_discovery_requires_runner_capability() {
        assert!(!supported_models(&["listSessions".into()]));
        assert!(supported_models(&["supportedModels".into()]));
    }
}
