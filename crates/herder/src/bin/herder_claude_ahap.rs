#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    herder::adapters::claude::serve().await
}
