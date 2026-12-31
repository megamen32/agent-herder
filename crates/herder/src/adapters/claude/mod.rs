//! Claude Code's native boundary is the existing scoped AHAP transport.
//! Claude-specific operations remain capability-driven by the runner handshake.

mod channels;
pub mod inventory;
pub(crate) mod login;
pub mod signin;
pub(super) mod native;
mod own_limit;
pub mod native_questions;
pub(crate) mod private_questions;
#[path = "worker/native_stream.rs"]
pub mod native_stream;
#[cfg(unix)]
#[path = "worker/owner_ipc.rs"]
pub mod owner_ipc;
#[path = "worker/owner_binding.rs"]
pub mod owner_binding;
mod span;
mod times;
mod web;
pub use web::questions::web_questions;

pub(crate) fn web_declarations() -> serde_json::Value {
    serde_json::json!({"cloudParentHost":"claude-web","controlCapabilities":cli_controls()})
}

pub(super) fn cli_controls() -> serde_json::Value {
    serde_json::json!({"autopilot":true})
}

#[test]
fn web_declares_its_cloud_parent() {
    assert_eq!(web_declarations()["cloudParentHost"], "claude-web");
    assert_eq!(web_declarations()["controlCapabilities"]["autopilot"], true);
}
pub(super) mod worker;
#[cfg(test)]
pub(crate) use web::limit::observation as limit_observation;
pub(crate) use web::{cost_pages, has_routines, spawn_usage, web_dirs};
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
    if std::env::var_os("CLAUDE_WORKER_PERMISSION_MODE").is_some() {
        return worker::serve();
    }
    super::qoder_port::serve_claude().await
}
#[cfg(test)]
mod native_tests;
pub const HARNESS: &str = "claude";

/// The shipped runner binary serves Claude when the owner launches it with
/// `--harness claude --node N --instance I`, like the browser harnesses.
pub fn runner_args(args: &[String]) -> bool {
    worker_args(args, HARNESS)
}

/// The same for any harness whose turns the durable worker runs.
pub fn worker_args(args: &[String], harness: &str) -> bool {
    args.len() == 6
        && args.chunks(2).all(|pair| matches!(pair[0].as_str(), "--harness" | "--node" | "--instance"))
        && args.chunks(2).any(|pair| pair[0] == "--harness" && pair[1] == harness)
}

pub fn supported_models(methods: &[String]) -> bool {
    methods.iter().any(|method| method == "supportedModels")
}

#[cfg(test)]
mod tests {
    use super::supported_models;

    #[test]
    fn only_a_claude_launch_selects_the_claude_runner() {
        let args = |h: &str| ["--harness", h, "--node", "n", "--instance", "i"].map(String::from).to_vec();
        assert!(super::runner_args(&args("claude")));
        assert!(!super::runner_args(&args("chatgpt")));
        assert!(!super::runner_args(&args("claude")[..2]));
        let odd = ["--harness", "claude", "--cwd", "/x", "--instance", "i"].map(String::from).to_vec();
        assert!(!super::runner_args(&odd));
    }

    #[test]
    fn model_discovery_requires_runner_capability() {
        assert!(!supported_models(&["listSessions".into()]));
        assert!(supported_models(&["supportedModels".into()]));
    }
}
#[cfg(test)]
mod link_tests;
pub mod link;
