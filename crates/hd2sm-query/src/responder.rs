//! A stand-in for the server's query port, for tests and `tools/fake-ds`.

use std::io;
use std::net::{Ipv4Addr, SocketAddr};

use tokio::net::UdpSocket;
use tokio::sync::watch;

use crate::protocol::{encode_reply, parse_request};
use crate::status::ServerStatus;

#[derive(Debug)]
pub struct Responder {
    socket: UdpSocket,
}

impl Responder {
    pub async fn bind(addr: SocketAddr) -> io::Result<Self> {
        Ok(Self {
            socket: UdpSocket::bind(addr).await?,
        })
    }

    /// On an ephemeral loopback port.
    pub async fn bind_local() -> io::Result<Self> {
        Self::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).await
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    /// Waits for one status request and answers it with `status`. Other packets are ignored.
    pub async fn answer_one(&self, status: &ServerStatus) -> io::Result<()> {
        let mut buffer = [0u8; 256];
        loop {
            let (len, from) = self.socket.recv_from(&mut buffer).await?;
            if let Some(id) = parse_request(&buffer[..len]) {
                self.socket
                    .send_to(&encode_reply(&status.to_reply(id)), from)
                    .await?;
                return Ok(());
            }
        }
    }

    /// Answers every request with the current status; while it is `None` requests go unanswered (a
    /// hung or starting server). Returns when the sender is dropped.
    pub async fn run(self, mut status: watch::Receiver<Option<ServerStatus>>) -> io::Result<()> {
        let mut buffer = [0u8; 256];
        loop {
            let (len, from) = tokio::select! {
                received = self.socket.recv_from(&mut buffer) => received?,
                changed = status.changed() => {
                    if changed.is_err() {
                        return Ok(());
                    }
                    continue;
                }
            };
            let Some(id) = parse_request(&buffer[..len]) else {
                continue;
            };
            let reply = status
                .borrow()
                .as_ref()
                .map(|status| encode_reply(&status.to_reply(id)));
            if let Some(reply) = reply {
                self.socket.send_to(&reply, from).await?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::client::{QueryClient, QueryError};

    #[tokio::test]
    async fn run_follows_the_current_status() {
        let responder = Responder::bind_local().await.unwrap();
        let target = responder.local_addr().unwrap();
        let (tx, rx) = watch::channel(None);
        let task = tokio::spawn(responder.run(rx));
        let mut client = QueryClient::bind_local(Duration::from_millis(200))
            .await
            .unwrap();

        assert!(matches!(
            client.query(target).await,
            Err(QueryError::Timeout(_))
        ));

        tx.send(Some(ServerStatus {
            hostname: "Up".into(),
            map: "Alps3".into(),
            ..ServerStatus::default()
        }))
        .unwrap();
        let result = client.query(target).await.unwrap();
        assert_eq!(result.status.map, "Alps3");

        tx.send(None).unwrap();
        assert!(matches!(
            client.query(target).await,
            Err(QueryError::Timeout(_))
        ));

        drop(tx);
        task.await.unwrap().unwrap();
    }
}
