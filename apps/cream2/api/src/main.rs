#[tokio::main]
async fn main() -> anyhow::Result<()> {
    cream2_api::run().await
}
