//! Bounded requests to the legacy IPC service used by Native Messaging.

use anyhow::{Context, Result, ensure};
use focuser_common::ipc::{IpcRequest, IpcResponse};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

const MAX_REPLY_BYTES: u64 = 1024 * 1024;
const IPC_TIMEOUT: Duration = Duration::from_secs(2);

/// Each message gets its own connection. A lost reply must not be replayed:
/// the service may already have applied the event.
pub async fn send(request: IpcRequest) -> Result<IpcResponse> {
    tokio::time::timeout(IPC_TIMEOUT, async {
        #[cfg(windows)]
        let stream = tokio::net::TcpStream::connect("127.0.0.1:17549").await;
        #[cfg(unix)]
        let stream = {
            let runtime_dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
            tokio::net::UnixStream::connect(format!("{runtime_dir}/focuser.sock")).await
        };
        transact(
            stream.context("Cannot connect to Focuser service. Is it running?")?,
            request,
        )
        .await
    })
    .await
    .context("Focuser service did not respond in time")?
}

async fn transact(
    mut stream: impl AsyncRead + AsyncWrite + Unpin,
    request: IpcRequest,
) -> Result<IpcResponse> {
    let mut json = serde_json::to_vec(&request)?;
    json.push(b'\n');
    stream.write_all(&json).await?;
    let mut reader = BufReader::new(stream).take(MAX_REPLY_BYTES + 1);
    let mut line = String::new();
    let bytes = reader.read_line(&mut line).await?;
    ensure!(bytes > 0, "Focuser service closed without replying");
    ensure!(
        bytes as u64 <= MAX_REPLY_BYTES,
        "Focuser service reply exceeded the size limit"
    );
    serde_json::from_str(line.trim()).context("Invalid Focuser service response")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    #[tokio::test]
    async fn a_closed_peer_cannot_poison_the_next_legacy_connection() {
        let (client, server) = duplex(64);
        drop(server);
        assert!(transact(client, IpcRequest::Ping).await.is_err());

        let (client, server) = duplex(64);
        tokio::spawn(async move {
            let mut server = BufReader::new(server);
            let mut line = String::new();
            server.read_line(&mut line).await.unwrap();
            assert!(matches!(
                serde_json::from_str(&line).unwrap(),
                IpcRequest::Ping
            ));
            for part in [b"\"Po".as_slice(), b"ng\"\n"] {
                server.get_mut().write_all(part).await.unwrap();
            }
        });
        assert!(matches!(
            transact(client, IpcRequest::Ping).await.unwrap(),
            IpcResponse::Pong
        ));
    }

    #[tokio::test]
    async fn a_legacy_reply_cannot_use_an_unbounded_line_buffer() {
        let (client, server) = duplex(4096);
        tokio::spawn(async move {
            let mut server = BufReader::new(server);
            server.read_line(&mut String::new()).await.unwrap();
            let _ = server
                .get_mut()
                .write_all(&vec![b'x'; MAX_REPLY_BYTES as usize + 1])
                .await;
        });
        assert!(
            transact(client, IpcRequest::Ping)
                .await
                .unwrap_err()
                .to_string()
                .contains("size limit")
        );
    }
}
