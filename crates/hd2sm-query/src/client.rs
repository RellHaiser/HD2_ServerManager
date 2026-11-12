//! Asking a server for its status (`docs/02-plan.md` §5.3).

use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hd2sm_core::model::GamePort;
use thiserror::Error;
use tokio::net::UdpSocket;
use tokio::time::Instant;

use crate::protocol::{ParseError, RequestId, encode_request, parse_reply};
use crate::status::ServerStatus;

/// Default wait for a reply (`docs/02-plan.md` §5.3).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_millis(1500);

#[derive(Debug, Error)]
pub enum QueryError {
    #[error("no reply within {0:?}")]
    Timeout(Duration),
    /// Nothing is listening on the query port. Windows reports this (from the ICMP "port unreachable"
    /// reply); other systems usually just time out.
    #[error("nothing is listening on the query port")]
    Unreachable,
    #[error("unreadable reply: {0}")]
    Parse(#[from] ParseError),
    #[error(transparent)]
    Io(io::Error),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryResult {
    pub status: ServerStatus,
    /// Time from sending the request to receiving the reply.
    pub rtt: Duration,
}

/// The local address of a server's query port.
pub fn local_query_addr(port: GamePort) -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, port.query_port()))
}

/// One client per server: queries run one at a time (`&mut self`), and replies to earlier requests
/// that arrive late are recognised by their request id and dropped.
#[derive(Debug)]
pub struct QueryClient {
    socket: UdpSocket,
    timeout: Duration,
    next_id: u32,
    buffer: Vec<u8>,
}

impl QueryClient {
    /// A client on an ephemeral loopback port.
    pub async fn bind_local(timeout: Duration) -> io::Result<Self> {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos())
            ^ std::process::id().rotate_left(16);
        Ok(Self {
            socket,
            timeout,
            next_id: seed,
            buffer: vec![0; 65_536],
        })
    }

    fn next_request_id(&mut self) -> RequestId {
        self.next_id = self.next_id.wrapping_add(1);
        self.next_id.to_be_bytes()
    }

    pub async fn query(&mut self, target: SocketAddr) -> Result<QueryResult, QueryError> {
        let id = self.next_request_id();
        let started = Instant::now();
        let deadline = started + self.timeout;
        self.socket
            .send_to(&encode_request(id), target)
            .await
            .map_err(classify)?;
        loop {
            let received =
                tokio::time::timeout_at(deadline, self.socket.recv_from(&mut self.buffer))
                    .await
                    .map_err(|_| QueryError::Timeout(self.timeout))?;
            let (len, from) = received.map_err(classify)?;
            if from != target {
                continue;
            }
            let reply = match parse_reply(&self.buffer[..len]) {
                Ok(reply) => reply,
                // Too broken to read its id: if it was ours, the real answer is not coming.
                Err(error) => return Err(QueryError::Parse(error)),
            };
            if reply.request_id != id {
                continue;
            }
            return Ok(QueryResult {
                status: ServerStatus::from_reply(&reply),
                rtt: started.elapsed(),
            });
        }
    }
}

fn classify(error: io::Error) -> QueryError {
    match error.kind() {
        io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionRefused => {
            QueryError::Unreachable
        }
        _ => QueryError::Io(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{encode_reply, parse_request};
    use crate::responder::Responder;
    use crate::status::QueryPlayer;

    fn status() -> ServerStatus {
        ServerStatus {
            hostname: "Test".into(),
            version: "1.1".into(),
            map: "Alps3".into(),
            game_type: "objectives".into(),
            num_players: 1,
            max_players: 32,
            players: vec![QueryPlayer {
                name: "Alpha".into(),
                score: 1,
                deaths: 0,
                ping: 30,
                team: 1,
            }],
            ..ServerStatus::default()
        }
    }

    #[tokio::test]
    async fn queries_a_responder() {
        let responder = Responder::bind_local().await.unwrap();
        let target = responder.local_addr().unwrap();
        let expected = status();
        let served = expected.clone();
        let task = tokio::spawn(async move { responder.answer_one(&served).await });
        let mut client = QueryClient::bind_local(DEFAULT_TIMEOUT).await.unwrap();
        let result = client.query(target).await.unwrap();
        assert_eq!(result.status, expected);
        assert!(result.rtt < DEFAULT_TIMEOUT);
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn silence_times_out() {
        let silent = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let mut client = QueryClient::bind_local(Duration::from_millis(150))
            .await
            .unwrap();
        let error = client
            .query(silent.local_addr().unwrap())
            .await
            .unwrap_err();
        assert!(matches!(error, QueryError::Timeout(_)), "{error:?}");
    }

    #[tokio::test]
    async fn closed_port_is_unreachable_or_times_out() {
        let closed = {
            let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            socket.local_addr().unwrap()
        };
        let mut client = QueryClient::bind_local(Duration::from_millis(150))
            .await
            .unwrap();
        let error = client.query(closed).await.unwrap_err();
        eprintln!("closed query port on this OS: {error:?}");
        assert!(
            matches!(error, QueryError::Unreachable | QueryError::Timeout(_)),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn late_replies_to_earlier_requests_are_dropped() {
        let server = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let target = server.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let mut buf = [0u8; 64];
            let (len, from) = server.recv_from(&mut buf).await.unwrap();
            let id = parse_request(&buf[..len]).unwrap();
            let mut stale_id = id;
            stale_id[3] = stale_id[3].wrapping_sub(1);
            let stale = ServerStatus {
                map: "Stale".into(),
                ..status()
            };
            server
                .send_to(&encode_reply(&stale.to_reply(stale_id)), from)
                .await
                .unwrap();
            server
                .send_to(&encode_reply(&status().to_reply(id)), from)
                .await
                .unwrap();
        });
        let mut client = QueryClient::bind_local(DEFAULT_TIMEOUT).await.unwrap();
        let result = client.query(target).await.unwrap();
        assert_eq!(result.status.map, "Alps3");
        task.await.unwrap();
    }

    #[tokio::test]
    async fn broken_replies_are_reported() {
        let server = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let target = server.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let mut buf = [0u8; 64];
            let (_, from) = server.recv_from(&mut buf).await.unwrap();
            server.send_to(b"\\status\\", from).await.unwrap();
        });
        let mut client = QueryClient::bind_local(DEFAULT_TIMEOUT).await.unwrap();
        let error = client.query(target).await.unwrap_err();
        assert!(
            matches!(error, QueryError::Parse(ParseError::NotAReply)),
            "{error:?}"
        );
        task.await.unwrap();
    }

    #[test]
    fn query_port_is_game_port_plus_three() {
        let addr = local_query_addr(GamePort::new(11001).unwrap());
        assert_eq!(addr, "127.0.0.1:11004".parse().unwrap());
    }
}
