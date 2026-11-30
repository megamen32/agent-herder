//! Claude Code's native boundary is the existing scoped AHAP transport.
//! Claude-specific operations remain capability-driven by the runner handshake.

pub mod inventory;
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
