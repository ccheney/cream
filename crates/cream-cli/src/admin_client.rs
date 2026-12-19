use cream_core::policy::{AdminCommand, AdminResponse};
use std::path::Path;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

pub async fn send_admin_command(
    socket_path: &Path,
    cmd: &AdminCommand,
) -> Result<AdminResponse, Box<dyn std::error::Error + Send + Sync>> {
    let stream = UnixStream::connect(socket_path).await.map_err(|e| {
        format!(
            "Failed to connect to local Cream admin socket at {}: {e}. Is `cream serve` running?",
            socket_path.display()
        )
    })?;
    let (read_half, mut write_half) = stream.into_split();
    let mut payload = serde_json::to_string(cmd)?;
    payload.push('\n');
    write_half.write_all(payload.as_bytes()).await?;
    write_half.flush().await?;

    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    let n = reader.read_line(&mut line).await?;
    if n == 0 {
        return Err("Admin socket closed before sending a response.".into());
    }
    let resp: AdminResponse = serde_json::from_str(line.trim())?;
    Ok(resp)
}
