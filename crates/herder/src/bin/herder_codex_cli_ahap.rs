#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    tokio::task::spawn_blocking(herder::adapters::codex::ahap_projection::cli::serve).await?
}
