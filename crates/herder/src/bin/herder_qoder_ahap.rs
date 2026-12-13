#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    herder::adapters::qoder_port::serve().await
}
