//! Claude Code's native boundary is the existing scoped AHAP transport.
//! Claude-specific operations remain capability-driven by the runner handshake.

mod channels;
pub mod inventory;
pub(crate) mod login;
pub(super) mod native;
pub mod native_questions;
pub(crate) mod private_questions;
#[path = "worker/native_stream.rs"]
pub mod native_stream;
#[cfg(unix)]
#[path = "worker/owner_ipc.rs"]
pub mod owner_ipc;
#[path = "worker/owner_binding.rs"]
pub mod owner_binding;
mod quota_cache;
mod span;
mod times;
mod web;
#[cfg(unix)]
pub(super) mod worker;
pub(in crate::adapters) use quota_cache::cached_plan;
#[cfg(test)]
pub(crate) use web::limit::observation as limit_observation;
pub(crate) use web::{cost_pages, has_routines, web_dirs};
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
        return serve_detached_worker();
    }
    super::qoder_port::serve_claude().await
}
// Detached mode depends on Unix process-group containment and lock inheritance.
// Do not silently substitute another runner when the owner requested this mode.
#[cfg(unix)]
fn serve_detached_worker() -> std::io::Result<()> {
    worker::serve()
}

#[cfg(not(unix))]
fn serve_detached_worker() -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "Claude detached worker requires proven process containment and inherited ownership",
    ))
}

#[cfg(all(test, not(unix)))]
#[test]
fn detached_worker_requires_native_containment() {
    let error = serve_detached_worker().unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
}

#[cfg(test)]
mod native_tests;
pub const HARNESS: &str = "claude";

/// The shipped runner binary serves Claude when the owner launches it with
/// `--harness claude --node N --instance I`, like the browser harnesses.
pub fn runner_args(args: &[String]) -> bool {
    args.len() == 6
        && args.chunks(2).all(|pair| matches!(pair[0].as_str(), "--harness" | "--node" | "--instance"))
        && args.chunks(2).any(|pair| pair[0] == "--harness" && pair[1] == HARNESS)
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
