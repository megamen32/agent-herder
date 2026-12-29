//! herder ↔ herder calls carried by the host's meshd (mesh-core, iroh): peers
//! are addressed by their roster key, not by IP, SSH or a hub URL.
#[cfg(unix)]
pub mod client;
#[cfg(unix)]
pub mod service;
pub mod fanout;
pub mod fit;
#[cfg(unix)]
mod long_call;
pub mod neighbours;
pub mod wire;

#[cfg(test)]
mod wire_tests;

#[cfg(unix)]
pub use client::MeshdClient;
pub use wire::{AfterFailure, MeshdFailure};

/// The portable answer of an explicitly configured peer. No local transport
/// or ownership authority is implied by this result type.
pub type Reply = std::pin::Pin<Box<dyn std::future::Future<Output = Result<serde_json::Value, &'static str>> + Send>>;

/// Fail open: meshd first; on a failure that cannot repeat a side effect, the
/// explicit `fallback` route runs and a warning is printed. Without a local
/// daemon every call takes the fallback, still with the warning.
#[cfg(unix)]
pub async fn route<F, Fut>(
    client: Option<&MeshdClient>,
    host: &str,
    tool: &str,
    arguments: &serde_json::Value,
    fallback_name: Option<&str>,
    fallback: F,
) -> Result<serde_json::Value, &'static str>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<serde_json::Value, &'static str>>,
{
    let failure = match client {
        None => MeshdFailure::Unavailable,
        Some(client) => match client.call_host(host, tool, arguments).await {
            Ok(value) => return Ok(value),
            Err(failure) => failure,
        },
    };
    match wire::after_failure(host, tool, failure, fallback_name) {
        AfterFailure::Fallback(warning) => {
            crate::qlog!("{warning}");
            fallback().await
        }
        AfterFailure::Fail(code) => Err(code),
    }
}
