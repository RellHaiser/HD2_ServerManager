//! `hd2sm stop`: asks a running `hd2sm run` to stop through the loopback control API
//! (`POST /api/shutdown`), the same way Ctrl+C stops it: the listeners close, the last metrics are stored,
//! and the game servers keep running for the next `run` to take over.

use std::net::SocketAddr;
use std::time::Duration;

use anyhow::bail;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::app::RunLock;
use crate::config::Settings;

/// How long `hd2sm stop` waits for `run` to finish.
const WAIT: Duration = Duration::from_secs(60);

/// Whether something answers on the control API's address.
pub async fn api_answers(address: SocketAddr) -> bool {
    matches!(
        tokio::time::timeout(Duration::from_millis(500), TcpStream::connect(address)).await,
        Ok(Ok(_))
    )
}

/// One POST to the control API; the status code.
pub async fn post(address: SocketAddr, path: &str) -> std::io::Result<u16> {
    let mut stream =
        tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(address)).await??;
    let host = if address.is_ipv6() {
        format!("[::1]:{}", address.port())
    } else {
        format!("127.0.0.1:{}", address.port())
    };
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}\r\n{}: 1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        crate::api::REQUEST_HEADER
    );
    stream.write_all(request.as_bytes()).await?;
    let mut reply = Vec::new();
    let mut buffer = [0u8; 1024];
    // The status line is enough.
    while !reply.windows(2).any(|w| w == b"\r\n") && reply.len() < 8192 {
        let read =
            tokio::time::timeout(Duration::from_secs(10), stream.read(&mut buffer)).await??;
        if read == 0 {
            break;
        }
        reply.extend_from_slice(&buffer[..read]);
    }
    let line = String::from_utf8_lossy(&reply);
    line.split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| std::io::Error::other("the control API's answer was not HTTP"))
}

pub async fn stop(settings: &Settings) -> anyhow::Result<()> {
    let address = settings.api_bind;
    match post(address, "/api/shutdown").await {
        Ok(202) => {}
        Ok(404) => bail!(
            "the hd2sm running on {address} is older and cannot be asked to stop: press Ctrl+C in its window"
        ),
        Ok(status) => bail!("the control API on {address} answered {status}"),
        Err(_) if !RunLock::held(settings) && !api_answers(address).await => {
            println!("hd2sm run is not running (nothing answers on {address})");
            return Ok(());
        }
        Err(error) => bail!("cannot reach the control API on {address}: {error}"),
    }
    println!("asked hd2sm run to stop; waiting for it…");
    let start = tokio::time::Instant::now();
    while RunLock::held(settings) || api_answers(address).await {
        if start.elapsed() > WAIT {
            bail!(
                "hd2sm run has not stopped after {} s; see its log",
                WAIT.as_secs()
            );
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    println!(
        "hd2sm run stopped; the game servers keep running and are taken over at the next start"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stop_posts_a_marked_request_to_the_loopback_api() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let read = socket.read(&mut buffer).await.unwrap();
                request.extend_from_slice(&buffer[..read]);
            }
            socket
                .write_all(b"HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\n\r\n")
                .await
                .unwrap();
            String::from_utf8(request).unwrap()
        });
        assert_eq!(post(address, "/api/shutdown").await.unwrap(), 202);
        let request = server.await.unwrap();
        assert!(
            request.starts_with("POST /api/shutdown HTTP/1.1\r\n"),
            "{request}"
        );
        assert!(request.contains(&format!("Host: 127.0.0.1:{}\r\n", address.port())));
        assert!(request.contains("x-hd2sm-request: 1\r\n"));
        assert!(!api_answers(address).await, "nothing listens any more");
        assert!(post(address, "/api/shutdown").await.is_err());
    }
}
