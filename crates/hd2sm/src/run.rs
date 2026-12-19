//! `hd2sm run`: supervise the stored servers with the host (`crate::host`: Windows, Linux, FreeBSD), and
//! serve the loopback control API and the admin site (HTTPS) until Ctrl+C. Stopping hd2sm leaves the game
//! servers running; the next `hd2sm run` takes them over.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use hd2sm_core::secrets::Sealer;
use hd2sm_store::Store;
use hd2sm_supervisor::{
    AutoBackend, BuildCheck, LegacyBackend, NativeBackend, NativeConfig, SystemClock, UdpProbe,
};
use hd2sm_web::admin::account::{SETUP_VALID, issue_setup_token, setup_path};
use hd2sm_web::admin::{self, Admin, AdminConfig};
use hd2sm_web::listener::{self, RustlsConfig, Transport};
use hd2sm_web::live::SAMPLE_EVERY;
use hd2sm_web::tls::{self, Identity};
use hd2sm_win::host_metrics::HostSampler;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use tokio::sync::watch;

use crate::config::{AdminTls, Settings};
use crate::daemon::Daemon;
use crate::{api, app};

/// How often ended sessions are deleted and old failed sign-ins forgotten.
const HOUSEKEEPING_EVERY: Duration = Duration::from_secs(5 * 60);
/// How often the admin certificate is checked (renewed if self-signed and expiring, re-read if provided
/// files changed).
const CERTIFICATE_CHECK_EVERY: Duration = Duration::from_secs(60 * 60);
/// How often old metric rollups are deleted.
const METRICS_PURGE_EVERY: Duration = Duration::from_secs(60 * 60);

pub async fn run(settings: Settings) -> anyhow::Result<()> {
    let _log = app::init_logging(&settings)?;
    let result = run_logged(settings).await;
    if let Err(error) = &result {
        tracing::error!("{error:#}");
    }
    result
}

/// First run (no accounts yet): a one-time setup token, valid for an hour, printed to the console (not
/// the log files) and written to the data folder. Once an account exists, a leftover file is deleted.
async fn offer_setup(settings: &Settings, store: &Store) -> anyhow::Result<()> {
    let path = settings.setup_token_file();
    let Some(token) = issue_setup_token(store, Timestamp::now()).await? else {
        match std::fs::remove_file(&path) {
            Ok(()) => tracing::info!("deleted the old setup token file {}", path.display()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => tracing::warn!("cannot delete {}: {error}", path.display()),
        }
        return Ok(());
    };
    std::fs::write(&path, format!("{token}\n"))
        .with_context(|| format!("cannot write {}", path.display()))?;
    let minutes = SETUP_VALID.as_mins();
    tracing::warn!(
        "no accounts yet: the one-time setup token (valid {minutes} minutes) is in {}",
        path.display()
    );
    let site = settings.admin_url();
    eprintln!(
        "\nNo accounts yet. Create the first installation admin with this one-time setup token (valid \
         {minutes} minutes; restarting hd2sm makes a new one):\n\n  {token}\n\nOpen {site}{}\n\
         Or instead: hd2sm user create <name> --admin\n",
        setup_path(&token),
    );
    Ok(())
}

/// The admin certificate (`None` without TLS), and whether it was just made.
fn admin_identity(
    settings: &Settings,
    sealer: &dyn Sealer,
) -> anyhow::Result<Option<(Identity, bool)>> {
    match &settings.admin.tls {
        AdminTls::SelfSigned { hostnames } => {
            let names = tls::self_signed_names(hostnames);
            let made = tls::self_signed(&settings.tls_dir(), &names, sealer, Timestamp::now())
                .context("the admin site's self-signed certificate")?;
            Ok(Some(made))
        }
        AdminTls::Files { cert, key } => Ok(Some((tls::from_files(cert, key)?, false))),
        AdminTls::Off => Ok(None),
    }
}

fn describe_certificate(settings: &Settings, identity: &Identity, made: bool) {
    match &settings.admin.tls {
        AdminTls::SelfSigned { .. } => {
            if made {
                tracing::info!(
                    "made a self-signed certificate for {}; browsers warn about it until \
                     {} is imported as trusted",
                    identity.names.join(", "),
                    tls::self_signed_cert_path(&settings.tls_dir()).display()
                );
            }
            tracing::info!(
                "admin certificate (self-signed) SHA-256 {}, valid until {}",
                identity.fingerprint,
                identity
                    .not_after
                    .map(|t| t.strftime("%Y-%m-%d").to_string())
                    .unwrap_or_default()
            );
        }
        _ => tracing::info!("admin certificate SHA-256 {}", identity.fingerprint),
    }
}

async fn run_logged(settings: Settings) -> anyhow::Result<()> {
    tracing::info!(
        data = %settings.data_dir.display(),
        "hd2sm {} starting",
        env!("CARGO_PKG_VERSION")
    );
    std::fs::create_dir_all(&settings.data_dir)
        .with_context(|| format!("cannot create {}", settings.data_dir.display()))?;
    let _lock = app::RunLock::acquire(&settings)?;
    let sealer = app::sealer(&settings)?;
    let store = app::open_store(&settings).await?;
    match hd2sm_web::mods::protect(&settings.mods_dir, &store).await {
        Ok(0) => {}
        Ok(count) => tracing::info!(
            "{count} mod version folders now deny everyone changes (their files are linked into instances)"
        ),
        Err(error) => tracing::warn!("protecting the mod library failed: {error}"),
    }
    // Listeners and the certificate first, so a taken port or a bad certificate fails at once.
    let api_listener = tokio::net::TcpListener::bind(settings.api_bind)
        .await
        .with_context(|| format!("cannot listen on {} (api.bind)", settings.api_bind))?;
    let admin_listener = std::net::TcpListener::bind(settings.admin.bind)
        .with_context(|| format!("cannot listen on {} (admin.bind)", settings.admin.bind))?;
    let public_listener = match &settings.public {
        Some(public) => Some(
            std::net::TcpListener::bind(public.bind)
                .with_context(|| format!("cannot listen on {} (public.bind)", public.bind))?,
        ),
        None => None,
    };
    let public_transport = match settings.public.as_ref().and_then(|p| p.tls.as_ref()) {
        Some((cert, key)) => {
            let identity = tls::from_files(cert, key).context("public.cert / public.key")?;
            Transport::Tls(RustlsConfig::from_config(tls::server_config(&identity)?))
        }
        None => Transport::Plain,
    };
    let identity = admin_identity(&settings, &*sealer)?;
    let transport = match &identity {
        Some((identity, made)) => {
            describe_certificate(&settings, identity, *made);
            Transport::Tls(RustlsConfig::from_config(tls::server_config(identity)?))
        }
        None => {
            tracing::warn!(
                "the admin site is plain HTTP (admin.tls = \"off\"): only use it behind a reverse proxy \
                 that does HTTPS"
            );
            Transport::Plain
        }
    };
    offer_setup(&settings, &store).await?;

    let profiles = app::exe_profiles(&settings)?;
    if profiles.profiles.is_empty() {
        tracing::warn!(
            "no exe profiles: player IPs are not read (and IP bans not enforced) until the server builds \
             are profiled"
        );
    }
    let host = crate::host::host(profiles.clone())?;
    let builds: BuildCheck = {
        let profiles = profiles.clone();
        Arc::new(move |exe| profiles.build_of(exe))
    };
    let daemon = Daemon::start(
        store.clone(),
        host,
        Arc::new(SystemClock),
        TimeZone::system(),
        // By the exe: the official builds in the exe profiles are managed through their console
        // window, any other build is tried as a server that speaks the management protocol.
        move || {
            AutoBackend::new(
                LegacyBackend::new(UdpProbe::default()),
                NativeBackend::new(NativeConfig::local()),
                builds.clone(),
            )
        },
    )
    .await?;
    let doctor = crate::doctor::HostDoctor::new(
        settings.clone(),
        store.clone(),
        profiles,
        Some(daemon.clone()),
    );
    if settings.admin.min_password_length < hd2sm_web::auth::PASSWORD_FLOOR {
        tracing::warn!(
            "admin.min_password_length = {} is below the lowest allowed: passwords need at least {} characters",
            settings.admin.min_password_length,
            hd2sm_web::auth::PASSWORD_FLOOR
        );
    }
    let admin = Admin::with_doctor(
        daemon.clone(),
        AdminConfig {
            extra_origins: settings.admin.extra_origins.clone(),
            hsts: settings.admin.hsts,
            require_totp_for_admins: settings.admin.require_totp,
            min_password_length: settings.admin.min_password_length,
            setup_token_file: Some(settings.setup_token_file()),
            allow_ips: settings.admin.allow_ips.clone(),
            trusted_proxies: settings.admin.trusted_proxies.clone(),
            mods_dir: Some(settings.mods_dir.clone()),
            instances_dir: Some(settings.instances_dir.clone()),
            max_upload_bytes: settings.max_mod_upload_bytes,
            branding_dir: Some(settings.branding_dir()),
            ..AdminConfig::default()
        },
        Some(Arc::new(doctor)),
    );

    let mut background = vec![tokio::spawn({
        let admin = admin.clone();
        async move {
            loop {
                tokio::time::sleep(HOUSEKEEPING_EVERY).await;
                match admin.housekeep().await {
                    Ok(0) => {}
                    Ok(ended) => tracing::debug!("deleted {ended} ended sessions"),
                    Err(error) => tracing::error!("deleting ended sessions failed: {error}"),
                }
            }
        }
    })];
    background.push(tokio::spawn(crate::backups::daily(
        settings.clone(),
        store.clone(),
    )));
    // Global "restart all" schedules.
    background.push(tokio::spawn({
        let admin = admin.clone();
        async move {
            let tz = TimeZone::system();
            let mut timer = hd2sm_core::schedule::RestartAllTimer::new(admin.now());
            let mut ticker = tokio::time::interval(Duration::from_secs(10));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                if let Some(servers) = admin.restart_all_tick(&mut timer, &tz).await {
                    tracing::info!(
                        "scheduled restart of all servers: {}",
                        if servers.is_empty() {
                            "none running".to_owned()
                        } else {
                            servers.join(", ")
                        }
                    );
                }
            }
        }
    }));
    // Metrics: a host and server sample every few seconds; rollups stored, old ones purged.
    let sampler = match HostSampler::new(&settings.data_dir) {
        Ok(sampler) => Some(Arc::new(std::sync::Mutex::new(sampler))),
        Err(error) => {
            tracing::warn!("host metrics are not available: {error}");
            None
        }
    };
    background.push(tokio::spawn({
        let live = admin.live().clone();
        let daemon = daemon.clone();
        let store = store.clone();
        async move {
            let mut ticker = tokio::time::interval(SAMPLE_EVERY);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut last_purge: Option<tokio::time::Instant> = None;
            loop {
                ticker.tick().await;
                let host = match &sampler {
                    Some(sampler) => {
                        let sampler = sampler.clone();
                        tokio::task::spawn_blocking(move || {
                            sampler.lock().ok().map(|mut sampler| sampler.sample())
                        })
                        .await
                        .ok()
                        .flatten()
                    }
                    None => None,
                };
                let snapshots = daemon.snapshots().await;
                if let Err(error) = live
                    .record(&store, Timestamp::now(), host, &snapshots)
                    .await
                {
                    tracing::error!("storing metrics failed: {error}");
                }
                if last_purge.is_none_or(|at| at.elapsed() >= METRICS_PURGE_EVERY) {
                    last_purge = Some(tokio::time::Instant::now());
                    let purged = match hd2sm_web::retention::settings(&store).await {
                        Ok(retention) => {
                            hd2sm_web::retention::purge(&store, &retention, Timestamp::now()).await
                        }
                        Err(error) => Err(error),
                    };
                    match purged {
                        Ok(purged) if purged.is_empty() => {}
                        Ok(purged) => tracing::info!(
                            "deleted by the retention settings: {} visits, {} events, {} public \
                             actions, {} audit entries, {} metric rollups; IPs removed from {} visits \
                             and {} events",
                            purged.visits,
                            purged.events,
                            purged.public_actions,
                            purged.audit,
                            purged.metrics,
                            purged.ips_in_visits,
                            purged.ips_in_events
                        ),
                        Err(error) => tracing::error!("deleting old records failed: {error}"),
                    }
                }
            }
        }
    }));
    // Server events to the admin site's live stream, and to the Prometheus counters.
    let counters = Arc::new(hd2sm_web::prometheus::Counters::default());
    if let Some(mut events) = daemon.events().await {
        let live = admin.live().clone();
        let counters = counters.clone();
        background.push(tokio::spawn(async move {
            loop {
                match events.recv().await {
                    Ok(event) => {
                        counters.observe(&event);
                        live.event(&event);
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                }
            }
        }));
    }
    if let (Transport::Tls(config), Some((identity, _))) = (&transport, &identity) {
        let config = config.clone();
        let settings = settings.clone();
        let sealer = sealer.clone();
        let mut current = identity.fingerprint.clone();
        background.push(tokio::spawn(async move {
            loop {
                tokio::time::sleep(CERTIFICATE_CHECK_EVERY).await;
                let fresh = admin_identity(&settings, &*sealer).and_then(|found| {
                    let (identity, made) = found.context("TLS was turned off")?;
                    let server = tls::server_config(&identity)?;
                    Ok((identity, made, server))
                });
                match fresh {
                    Ok((identity, made, server)) if identity.fingerprint != current => {
                        config.reload_from_config(server);
                        describe_certificate(&settings, &identity, made);
                        tracing::info!("the admin site now uses the new certificate");
                        current = identity.fingerprint;
                    }
                    Ok(_) => {}
                    Err(error) => tracing::error!(
                        "checking the admin certificate failed (keeping the current one): {error:#}"
                    ),
                }
            }
        }));
    }

    tracing::info!(
        "control API on http://{}/api (loopback; send X-Hd2sm-Request: 1 with POSTs)",
        settings.api_bind
    );
    tracing::info!("admin site on {}/admin/", settings.admin_url());
    if !settings.admin.bind.ip().is_loopback() {
        tracing::info!(
            "the admin site listens on {}: other machines reach it if the firewall allows TCP port {}",
            settings.admin.bind,
            settings.admin.bind.port()
        );
    }

    let (stop, stopped) = watch::channel(false);
    let until_stopped = |mut stopped: watch::Receiver<bool>| async move {
        let _ = stopped.wait_for(|stop| *stop).await;
    };
    let live = admin.live().clone();
    let mut admin_server = tokio::spawn(listener::serve(
        admin_listener,
        admin::router(admin),
        transport,
        settings.admin.trusted_proxies.clone(),
        until_stopped(stopped.clone()),
    ));
    if let (Some(listener), Some(public)) = (public_listener, settings.public.clone()) {
        let scheme = if public.tls.is_some() {
            "https"
        } else {
            "http"
        };
        tracing::info!("public site on {scheme}://{}/", public.bind);
        let public_proxies = public.trusted_proxies.clone();
        let site = hd2sm_web::site::Public::new(
            daemon.clone(),
            hd2sm_web::site::PublicConfig {
                address: public.address,
                trusted_proxies: public.trusted_proxies,
                requests_per_minute: public.requests_per_minute,
                title: public.title,
                mods_dir: Some(settings.mods_dir.clone()),
                branding_dir: Some(settings.branding_dir()),
                downloads_per_hour: public.downloads_per_hour,
                ..hd2sm_web::site::PublicConfig::default()
            },
        );
        let stop = until_stopped(stopped.clone());
        background.push(tokio::spawn(async move {
            if let Err(error) = listener::serve(
                listener,
                hd2sm_web::site::router(site),
                public_transport,
                public_proxies,
                stop,
            )
            .await
            {
                tracing::error!("the public site stopped: {error}");
            }
        }));
    }
    let shutdown = Arc::new(tokio::sync::Notify::new());
    let exporter =
        hd2sm_web::prometheus::Exporter::new(daemon.clone(), Some(live.clone()), counters.clone());
    let api_router = api::router(
        daemon.clone(),
        settings.api_bind.port(),
        shutdown.clone(),
        exporter,
    );
    let mut api_server = tokio::spawn(
        axum::serve(
            api_listener,
            api_router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(until_stopped(stopped))
        .into_future(),
    );
    let finished =
        |name: &str, result: Result<std::io::Result<()>, tokio::task::JoinError>| match result {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(anyhow::Error::from(error).context(format!("the {name} failed"))),
            Err(error) => Err(anyhow::Error::from(error).context(format!("the {name} stopped"))),
        };
    // Until Ctrl+C (SIGINT) or SIGTERM or `hd2sm stop`, or until a listener ends on its own (an error).
    let result = tokio::select! {
        _ = tokio::signal::ctrl_c() => {
            tracing::info!("Ctrl+C: stopping");
            let _ = stop.send(true);
            finished("admin site", admin_server.await).and(finished("control API", api_server.await))
        }
        () = terminated() => {
            tracing::info!("SIGTERM: stopping");
            let _ = stop.send(true);
            finished("admin site", admin_server.await).and(finished("control API", api_server.await))
        }
        () = shutdown.notified() => {
            let _ = stop.send(true);
            finished("admin site", admin_server.await).and(finished("control API", api_server.await))
        }
        result = &mut admin_server => {
            let _ = stop.send(true);
            let _ = api_server.await;
            finished("admin site", result).and(Err(anyhow::anyhow!("the admin site stopped")))
        }
        result = &mut api_server => {
            let _ = stop.send(true);
            let _ = admin_server.await;
            finished("control API", result).and(Err(anyhow::anyhow!("the control API stopped")))
        }
    };
    for task in background {
        task.abort();
    }
    if let Err(error) = live.flush(&store).await {
        tracing::error!("storing the last metrics failed: {error}");
    }
    tracing::info!("stopping supervision; the game servers keep running");
    daemon.shutdown().await;
    result
}

/// When the process is told to end with SIGTERM, as FreeBSD's `service hd2sm stop` and `kill` do (systemd
/// sends SIGINT, which is Ctrl+C's). Never on Windows.
async fn terminated() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut stream) => {
                stream.recv().await;
            }
            Err(error) => {
                tracing::warn!("cannot watch for SIGTERM: {error}");
                std::future::pending::<()>().await;
            }
        }
    }
    #[cfg(not(unix))]
    std::future::pending::<()>().await;
}
