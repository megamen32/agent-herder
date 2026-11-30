//! Compatibility endpoint launcher. The native command is explicit and
//! configured independently of the unchanged downstream MCP client.
use std::env;

use rmcp::ServiceExt;
use tokio::process::Command;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let command = env::var("HERDER_NATIVE_COMMAND")
        .map_err(|_| "HERDER_NATIVE_COMMAND must name the native Herder MCP executable")?;
    // Launcher-controlled arguments, never MCP arguments or shell text. One
    // translator process retains exactly one trusted native caller profile.
    let mut native_command = Command::new(command);
    native_command.args(env::args_os().skip(1));
    let mut client = herder_compat::export_mesh::connect(native_command).await?;
    let mut server = herder_compat::LegacyEdge::new(client.peer().clone());
    if let Some(config) = env::var_os("HERDER_EXPORT_PEERS") {
        server = server.with_export_mesh(herder_compat::export_mesh::Mesh::from_json(
            config.to_str().ok_or("invalid peer configuration")?,
        )?);
    }
    let endpoint = server.serve(rmcp::transport::stdio()).await?;
    let result = endpoint.waiting().await;
    let _ = client.close().await;
    result?;
    Ok(())
}
