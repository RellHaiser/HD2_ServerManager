//! The LAN relay: a UDP forwarder that makes an internet-mode server show up in the game's LAN browser
//! (`docs/09-lan-relay.md`). It listens on the fixed LAN ports 31567/31568 and bridges them to the
//! server's game ports P and P+1, so a LAN-browser client (which always talks to the found host on 31567
//! and runs no CD-key exchange) reaches the server. The server must have its connect gate opened — the
//! `lan_relay` launch patch — or it would refuse the keyless join; that patch is applied separately.
//!
//! The forwarder is a pair of tokio tasks, one per listen port, each NATing many clients to the server.
//! A [`RelayHandle`] owns the tasks and aborts them on drop, so the actor stops the relay by dropping it.
//! The launcher is a trait so the actor's lifecycle can be tested with [`MockRelay`] while the real
//! [`UdpRelay`] has its own loopback test.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::{Arc, Mutex};

use hd2sm_core::host::LAN_PORT;
use tokio::net::UdpSocket;
use tokio::task::{JoinHandle, JoinSet};

/// The two fixed LAN ports a LAN-browser client uses: 31567 (game) and 31568 (second channel).
const RELAY_GAME: u16 = LAN_PORT;
const RELAY_LINK: u16 = LAN_PORT + 1;

/// Starts a LAN relay for a server. The production launcher is [`UdpRelay`]; tests use [`MockRelay`].
pub trait RelayLauncher: Send + Sync {
    /// Start a relay forwarding the LAN ports to a server on `server_port` (and `server_port + 1`) on this
    /// host, or say why it could not (the ports are taken by another relay or a LAN server, or the host's
    /// LAN address is unknown). Called from the actor once the server is hosting.
    fn start(&self, server_port: u16) -> Result<RelayHandle, String>;
}

/// A running relay. Dropping it aborts the forwarder tasks (and, through their [`JoinSet`]s, the
/// per-client pumps), so the relay stops as soon as the actor drops the handle.
pub struct RelayHandle {
    tasks: Vec<JoinHandle<()>>,
    on_drop: Option<Box<dyn FnOnce() + Send>>,
}

impl RelayHandle {
    fn new(tasks: Vec<JoinHandle<()>>) -> Self {
        Self {
            tasks,
            on_drop: None,
        }
    }
}

impl Drop for RelayHandle {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        if let Some(f) = self.on_drop.take() {
            f();
        }
    }
}

impl std::fmt::Debug for RelayHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayHandle")
            .field("tasks", &self.tasks.len())
            .finish()
    }
}

/// The production launcher: binds the fixed LAN ports and forwards to the host's LAN address.
#[derive(Debug, Clone, Copy, Default)]
pub struct UdpRelay;

impl RelayLauncher for UdpRelay {
    fn start(&self, server_port: u16) -> Result<RelayHandle, String> {
        let target_ip = host_lan_ipv4()?;
        // Bind with std (so a failure is reported synchronously), then hand to tokio. `from_std` and
        // `spawn` need a runtime, which the caller (the actor task) provides.
        let game = bind_listen(RELAY_GAME)?;
        let link = bind_listen(RELAY_LINK)?;
        let game_task = spawn_leg(game, SocketAddr::V4(SocketAddrV4::new(target_ip, server_port)));
        let link_task = spawn_leg(link, SocketAddr::V4(SocketAddrV4::new(target_ip, server_port + 1)));
        Ok(RelayHandle::new(vec![game_task, link_task]))
    }
}

/// Bind `0.0.0.0:port` for receiving the LAN broadcast and the clients' traffic, as a tokio socket.
fn bind_listen(port: u16) -> Result<UdpSocket, String> {
    let std_sock = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port))
        .map_err(|e| format!("cannot bind UDP {port}: {e}"))?;
    std_sock
        .set_nonblocking(true)
        .map_err(|e| e.to_string())?;
    UdpSocket::from_std(std_sock).map_err(|e| e.to_string())
}

/// Spawn one forwarder leg: everything arriving on `listen` goes to `target`, and each client gets its own
/// upstream socket whose replies are sent back from `listen`. Returns the leg task; its [`JoinSet`] of
/// per-client pumps is dropped (and so aborted) when the leg task is aborted.
fn spawn_leg(listen: UdpSocket, target: SocketAddr) -> JoinHandle<()> {
    tokio::spawn(async move {
        let listen = Arc::new(listen);
        let mut upstreams: HashMap<SocketAddr, Arc<UdpSocket>> = HashMap::new();
        let mut pumps = JoinSet::new();
        let mut buf = vec![0u8; 65535];
        loop {
            let (n, client) = match listen.recv_from(&mut buf).await {
                Ok(pair) => pair,
                Err(_) => continue,
            };
            let upstream = match upstreams.get(&client) {
                Some(up) => up.clone(),
                None => {
                    let up = match new_upstream(target).await {
                        Ok(up) => up,
                        Err(_) => continue,
                    };
                    let listen_back = listen.clone();
                    let up_recv = up.clone();
                    pumps.spawn(async move {
                        let mut back = vec![0u8; 65535];
                        while let Ok(m) = up_recv.recv(&mut back).await {
                            if listen_back.send_to(&back[..m], client).await.is_err() {
                                break;
                            }
                        }
                    });
                    upstreams.insert(client, up.clone());
                    // Reap finished pumps so the set does not grow without bound as clients come and go.
                    while pumps.try_join_next().is_some() {}
                    up
                }
            };
            let _ = upstream.send(&buf[..n]).await;
        }
    })
}

async fn new_upstream(target: SocketAddr) -> Result<Arc<UdpSocket>, String> {
    let up = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .await
        .map_err(|e| e.to_string())?;
    up.connect(target).await.map_err(|e| e.to_string())?;
    Ok(Arc::new(up))
}

/// This host's primary LAN IPv4, found by asking the OS which source address a packet to a TEST-NET
/// address would leave from (no packet is sent). The server binds its game port to this address, not
/// loopback, so the relay must forward here. Assumes one primary LAN adapter.
fn host_lan_ipv4() -> Result<Ipv4Addr, String> {
    let probe = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).map_err(|e| e.to_string())?;
    // 192.0.2.1 is TEST-NET-1 (RFC 5737): never routed, only used to pick the default-route source.
    probe
        .connect((Ipv4Addr::new(192, 0, 2, 1), 9))
        .map_err(|e| format!("cannot determine the host's LAN address: {e}"))?;
    match probe.local_addr().map_err(|e| e.to_string())? {
        SocketAddr::V4(addr) if !addr.ip().is_loopback() && !addr.ip().is_unspecified() => {
            Ok(*addr.ip())
        }
        other => Err(format!("the host's LAN address looks wrong: {other}")),
    }
}

/// A launcher that always refuses: the default until the real [`UdpRelay`] is wired in, so a `lan_relay`
/// server without it runs with a one-line warning instead of a relay.
#[derive(Debug, Clone, Copy, Default)]
pub struct DisabledRelay;

impl RelayLauncher for DisabledRelay {
    fn start(&self, _server_port: u16) -> Result<RelayHandle, String> {
        Err("the relay is not available in this build".into())
    }
}

/// A test launcher recording each `start` and how many relays are currently live (a handle drop decrements
/// the count), so the actor's start/stop lifecycle can be checked without binding real sockets.
#[derive(Debug, Clone, Default)]
pub struct MockRelay {
    inner: Arc<Mutex<MockState>>,
}

#[derive(Debug, Default)]
struct MockState {
    started: Vec<u16>,
    live: usize,
    fail: Option<String>,
}

impl MockRelay {
    pub fn new() -> Self {
        Self::default()
    }

    /// Make every `start` from now on fail with `reason` (an unknown build or a busy port, say).
    pub fn fail(&self, reason: &str) {
        self.inner.lock().unwrap().fail = Some(reason.to_owned());
    }

    /// The server ports `start` was called with, in order.
    pub fn started_ports(&self) -> Vec<u16> {
        self.inner.lock().unwrap().started.clone()
    }

    /// How many relays are currently running (started minus dropped).
    pub fn live(&self) -> usize {
        self.inner.lock().unwrap().live
    }
}

impl RelayLauncher for MockRelay {
    fn start(&self, server_port: u16) -> Result<RelayHandle, String> {
        let mut state = self.inner.lock().unwrap();
        if let Some(reason) = &state.fail {
            return Err(reason.clone());
        }
        state.started.push(server_port);
        state.live += 1;
        let inner = self.inner.clone();
        Ok(RelayHandle {
            tasks: Vec::new(),
            on_drop: Some(Box::new(move || {
                inner.lock().unwrap().live -= 1;
            })),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake "server": echoes `ECHO:` + the payload back to the sender, on a loopback port.
    async fn echo(port_tx: tokio::sync::oneshot::Sender<u16>) {
        let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        port_tx.send(sock.local_addr().unwrap().port()).unwrap();
        let mut buf = vec![0u8; 65535];
        loop {
            let (n, from) = sock.recv_from(&mut buf).await.unwrap();
            let mut reply = b"ECHO:".to_vec();
            reply.extend_from_slice(&buf[..n]);
            sock.send_to(&reply, from).await.unwrap();
        }
    }

    #[tokio::test]
    async fn forwarder_bridges_both_legs() {
        // Two echo "servers" standing in for the game ports P and P+1.
        let (tx1, rx1) = tokio::sync::oneshot::channel();
        let (tx2, rx2) = tokio::sync::oneshot::channel();
        tokio::spawn(echo(tx1));
        tokio::spawn(echo(tx2));
        let p_game = rx1.await.unwrap();
        let p_link = rx2.await.unwrap();

        // Relay legs on ephemeral listen ports (not the fixed 31567/31568, so tests never conflict).
        let game = bind_listen(0).unwrap();
        let link = bind_listen(0).unwrap();
        let game_port = game.local_addr().unwrap().port();
        let link_port = link.local_addr().unwrap().port();
        let loop_ip = Ipv4Addr::LOCALHOST;
        let _handle = RelayHandle::new(vec![
            spawn_leg(game, SocketAddr::V4(SocketAddrV4::new(loop_ip, p_game))),
            spawn_leg(link, SocketAddr::V4(SocketAddrV4::new(loop_ip, p_link))),
        ]);

        for (port, label) in [(game_port, "game"), (link_port, "link")] {
            let client = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            client
                .send_to(label.as_bytes(), (Ipv4Addr::LOCALHOST, port))
                .await
                .unwrap();
            let mut buf = vec![0u8; 64];
            let n = tokio::time::timeout(std::time::Duration::from_secs(2), client.recv(&mut buf))
                .await
                .expect("relay reply timed out")
                .unwrap();
            assert_eq!(&buf[..n], format!("ECHO:{label}").as_bytes());
        }
    }

    #[test]
    fn mock_relay_tracks_start_and_drop() {
        let mock = MockRelay::new();
        let handle = mock.start(11101).unwrap();
        assert_eq!(mock.started_ports(), vec![11101]);
        assert_eq!(mock.live(), 1);
        drop(handle);
        assert_eq!(mock.live(), 0);
        mock.fail("unrecognised build");
        assert!(mock.start(11101).is_err());
    }
}
