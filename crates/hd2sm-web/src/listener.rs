//! Serving a router on a listener, over TLS or (behind a reverse proxy, on loopback) plain HTTP, with
//! client addresses for the routes and a graceful stop.
//!
//! Slow or idle clients cannot hold the listener (security review B1): a request's headers, and a new
//! connection's first request, must arrive within [`REQUEST_HEAD_TIMEOUT`]; and at most
//! [`MAX_CONNECTIONS`] connections are open, at most [`MAX_PER_ADDRESS`] from one address (an IPv6
//! address counted by its /64; a trusted reverse proxy is not limited per address).

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum_server::accept::Accept;
use axum_server::tls_rustls::RustlsAcceptor;
pub use axum_server::tls_rustls::RustlsConfig;
use ipnet::IpNet;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;

use crate::admin::session::limit_key;

/// How long open requests get to finish when the listener stops.
pub const GRACE: Duration = Duration::from_secs(5);

/// A request's headers, and a new connection's first request, must arrive within this.
pub const REQUEST_HEAD_TIMEOUT: Duration = Duration::from_secs(15);

/// Open connections per listener.
pub const MAX_CONNECTIONS: usize = 2048;

/// Open connections per client address.
pub const MAX_PER_ADDRESS: usize = 64;

pub enum Transport {
    /// HTTPS. Keep a clone of the config to swap in a new certificate while running.
    Tls(RustlsConfig),
    /// Plain HTTP: only behind a TLS reverse proxy on the same host.
    Plain,
}

/// Serves `router` on `listener` (bound by the caller, so a taken port fails at start) until `stop`
/// completes, then lets open requests finish for up to [`GRACE`]. `trusted` are the reverse proxies,
/// which are not limited per address.
pub async fn serve(
    listener: std::net::TcpListener,
    router: Router,
    transport: Transport,
    trusted: Vec<IpNet>,
    stop: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let handle = axum_server::Handle::<SocketAddr>::new();
    let stopper = handle.clone();
    tokio::spawn(async move {
        stop.await;
        stopper.graceful_shutdown(Some(GRACE));
    });
    let service = router.into_make_service_with_connect_info::<SocketAddr>();
    let capped = Capped::new(trusted);
    match transport {
        Transport::Tls(config) => {
            let mut server = axum_server::from_tcp(listener)?
                .acceptor(RustlsAcceptor::new(config).acceptor(capped))
                .handle(handle)
                .first_request_timeout(REQUEST_HEAD_TIMEOUT);
            server
                .http_builder()
                .http1()
                .header_read_timeout(REQUEST_HEAD_TIMEOUT);
            server.serve(service).await
        }
        Transport::Plain => {
            let mut server = axum_server::from_tcp(listener)?
                .acceptor(capped)
                .handle(handle)
                .first_request_timeout(REQUEST_HEAD_TIMEOUT);
            server
                .http_builder()
                .http1()
                .header_read_timeout(REQUEST_HEAD_TIMEOUT);
            server.serve(service).await
        }
    }
}

#[derive(Debug, Default)]
struct Counts {
    total: usize,
    by_address: HashMap<IpAddr, usize>,
}

/// Counts open connections; refuses one past the limits (the connection is closed at once).
#[derive(Debug, Clone)]
struct Capped {
    counts: Arc<Mutex<Counts>>,
    trusted: Arc<[IpNet]>,
}

impl Capped {
    fn new(trusted: Vec<IpNet>) -> Self {
        Self {
            counts: Arc::default(),
            trusted: trusted.into(),
        }
    }

    fn slot(&self, peer: Option<IpAddr>) -> Option<Slot> {
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        if counts.total >= MAX_CONNECTIONS {
            return None;
        }
        let address = peer
            .map(|ip| ip.to_canonical())
            .filter(|ip| !self.trusted.iter().any(|net| net.contains(ip)))
            .map(limit_key);
        if let Some(address) = address {
            let open = counts.by_address.entry(address).or_insert(0);
            if *open >= MAX_PER_ADDRESS {
                return None;
            }
            *open += 1;
        }
        counts.total += 1;
        Some(Slot {
            counts: self.counts.clone(),
            address,
        })
    }
}

/// One open connection, counted until it is dropped.
#[derive(Debug)]
struct Slot {
    counts: Arc<Mutex<Counts>>,
    address: Option<IpAddr>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        counts.total = counts.total.saturating_sub(1);
        if let Some(address) = self.address
            && let Some(open) = counts.by_address.get_mut(&address)
        {
            *open = open.saturating_sub(1);
            if *open == 0 {
                counts.by_address.remove(&address);
            }
        }
    }
}

/// A connection's stream, holding its place in the connection count.
#[derive(Debug)]
pub struct CappedStream<S> {
    inner: S,
    _slot: Slot,
}

impl<S: AsyncRead + Unpin> AsyncRead for CappedStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for CappedStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }
}

impl<S> Accept<TcpStream, S> for Capped {
    type Stream = CappedStream<TcpStream>;
    type Service = S;
    type Future = std::future::Ready<io::Result<(Self::Stream, S)>>;

    fn accept(&self, stream: TcpStream, service: S) -> Self::Future {
        let peer = stream.peer_addr().ok().map(|address| address.ip());
        std::future::ready(match self.slot(peer) {
            Some(slot) => Ok((
                CappedStream {
                    inner: stream,
                    _slot: slot,
                },
                service,
            )),
            None => Err(io::Error::other("too many connections")),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connections_are_capped_per_address_and_in_total() {
        let capped = Capped::new(vec!["127.0.0.1/32".parse().unwrap()]);
        let one = IpAddr::from([192, 0, 2, 1]);
        let mut held: Vec<Slot> = (0..MAX_PER_ADDRESS)
            .map(|_| capped.slot(Some(one)).unwrap())
            .collect();
        assert!(capped.slot(Some(one)).is_none(), "per address");
        let same_net: IpAddr = "2001:db8:0:1::1".parse().unwrap();
        let same_net_other: IpAddr = "2001:db8:0:1::2".parse().unwrap();
        let v6: Vec<Slot> = (0..MAX_PER_ADDRESS)
            .map(|_| capped.slot(Some(same_net)).unwrap())
            .collect();
        assert!(capped.slot(Some(same_net_other)).is_none(), "one /64");
        held.pop();
        assert!(capped.slot(Some(one)).is_some(), "a slot freed");
        drop(v6);
        assert!(capped.slot(Some(same_net_other)).is_some());
        // A trusted proxy carries many clients.
        let proxy = IpAddr::from([127, 0, 0, 1]);
        let through: Vec<Slot> = (0..MAX_PER_ADDRESS * 2)
            .map(|_| capped.slot(Some(proxy)).unwrap())
            .collect();
        assert_eq!(through.len(), MAX_PER_ADDRESS * 2);
        drop(through);
        drop(held);
        assert_eq!(
            capped.counts.lock().unwrap().total,
            0,
            "every slot given back"
        );
        assert!(capped.counts.lock().unwrap().by_address.is_empty());
    }
}
