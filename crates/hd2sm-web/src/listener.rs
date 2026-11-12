//! Serving a router on a listener, over TLS or (behind a reverse proxy, on loopback) plain HTTP, with
//! client addresses for the routes and a graceful stop.

use std::future::Future;
use std::net::SocketAddr;
use std::time::Duration;

use axum::Router;
pub use axum_server::tls_rustls::RustlsConfig;

/// How long open requests get to finish when the listener stops.
pub const GRACE: Duration = Duration::from_secs(5);

pub enum Transport {
    /// HTTPS. Keep a clone of the config to swap in a new certificate while running.
    Tls(RustlsConfig),
    /// Plain HTTP: only behind a TLS reverse proxy on the same host.
    Plain,
}

/// Serves `router` on `listener` (bound by the caller, so a taken port fails at start) until `stop`
/// completes, then lets open requests finish for up to [`GRACE`].
pub async fn serve(
    listener: std::net::TcpListener,
    router: Router,
    transport: Transport,
    stop: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let handle = axum_server::Handle::<SocketAddr>::new();
    let stopper = handle.clone();
    tokio::spawn(async move {
        stop.await;
        stopper.graceful_shutdown(Some(GRACE));
    });
    let service = router.into_make_service_with_connect_info::<SocketAddr>();
    match transport {
        Transport::Tls(config) => {
            axum_server::from_tcp_rustls(listener, config)?
                .handle(handle)
                .serve(service)
                .await
        }
        Transport::Plain => {
            axum_server::from_tcp(listener)?
                .handle(handle)
                .serve(service)
                .await
        }
    }
}
