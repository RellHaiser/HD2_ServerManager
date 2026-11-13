//! The admin router served over HTTPS on a real socket: a client that trusts the self-signed certificate
//! gets answers (with HSTS, over HTTP/1.1 or HTTP/2), one that does not cannot connect, plain HTTP gets no
//! answer, and the address allow-list applies to real connections.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;

use common::Rig;
use hd2sm_core::secrets::PlainSealer;
use hd2sm_web::admin::AdminConfig;
use hd2sm_web::listener::{self, RustlsConfig, Transport};
use hd2sm_web::tls::{self, Identity};
use jiff::Timestamp;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{self, ClientConfig, RootCertStore};

struct Served {
    addr: SocketAddr,
    identity: Identity,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<std::io::Result<()>>,
    _dir: tempfile::TempDir,
}

async fn serve(config: AdminConfig) -> Served {
    let rig = Rig::new(config).await;
    let dir = tempfile::tempdir().unwrap();
    let names = tls::self_signed_names(&[]);
    let (identity, _) =
        tls::self_signed(dir.path(), &names, &PlainSealer, Timestamp::now()).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let transport = Transport::Tls(RustlsConfig::from_config(
        tls::server_config(&identity).unwrap(),
    ));
    let task = tokio::spawn(listener::serve(
        listener,
        rig.router.clone(),
        transport,
        Vec::new(),
        async move {
            let _ = stopped.await;
        },
    ));
    Served {
        addr,
        identity,
        stop: Some(stop),
        task,
        _dir: dir,
    }
}

fn client(trusted: Option<&Identity>, alpn: &[&[u8]]) -> TlsConnector {
    let mut roots = RootCertStore::empty();
    if let Some(identity) = trusted {
        roots
            .add(CertificateDer::from_pem_slice(identity.chain_pem.as_bytes()).unwrap())
            .unwrap();
    }
    let mut config =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
    config.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    TlsConnector::from(Arc::new(config))
}

/// An HTTP/1.1 GET over TLS; the raw response.
async fn get(served: &Served, name: &'static str, path: &str) -> String {
    let tcp = TcpStream::connect(served.addr).await.unwrap();
    let mut tls = client(Some(&served.identity), &[b"http/1.1"])
        .connect(ServerName::try_from(name).unwrap(), tcp)
        .await
        .unwrap();
    let request = format!("GET {path} HTTP/1.1\r\nHost: {name}\r\nConnection: close\r\n\r\n");
    tls.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    let _ = tls.read_to_end(&mut response).await;
    String::from_utf8_lossy(&response).into_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_admin_api_answers_over_https() {
    let mut served = serve(AdminConfig {
        hsts: true,
        ..AdminConfig::default()
    })
    .await;
    for name in ["localhost", "127.0.0.1"] {
        let response = get(&served, name, "/admin/api/setup").await;
        assert!(response.starts_with("HTTP/1.1 200"), "{name}: {response}");
        assert!(response.contains("strict-transport-security: max-age=31536000"));
        assert!(response.ends_with("{\"open\":true}"), "{response}");
    }

    // HTTP/2 is offered.
    let tcp = TcpStream::connect(served.addr).await.unwrap();
    let tls = client(Some(&served.identity), &[b"h2", b"http/1.1"])
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
        .unwrap();
    assert_eq!(tls.get_ref().1.alpn_protocol(), Some(&b"h2"[..]));

    // A client that does not trust the certificate cannot connect.
    let tcp = TcpStream::connect(served.addr).await.unwrap();
    let refused = client(None, &[])
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await;
    assert!(refused.is_err());

    // Plain HTTP gets no HTTP answer.
    let mut tcp = TcpStream::connect(served.addr).await.unwrap();
    tcp.write_all(b"GET /admin/api/setup HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    let mut response = Vec::new();
    let _ = tcp.read_to_end(&mut response).await;
    assert!(!response.starts_with(b"HTTP/"), "{response:?}");

    served.stop.take().unwrap().send(()).unwrap();
    served.task.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_allow_list_applies_to_real_connections() {
    let served = serve(AdminConfig {
        allow_ips: vec!["192.0.2.0/24".parse().unwrap()],
        ..AdminConfig::default()
    })
    .await;
    let response = get(&served, "localhost", "/admin/api/setup").await;
    assert!(response.starts_with("HTTP/1.1 403"), "{response}");
    assert!(response.contains("address_not_allowed"));

    let open = serve(AdminConfig {
        allow_ips: vec!["127.0.0.0/8".parse().unwrap()],
        ..AdminConfig::default()
    })
    .await;
    assert!(
        get(&open, "localhost", "/admin/api/setup")
            .await
            .starts_with("HTTP/1.1 200")
    );
}
