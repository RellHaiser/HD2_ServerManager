//! The public site (`docs/02-plan.md` §11, Phases 5b to 5d): its own listener and router, no sessions.
//! The only thing visitors can change is what self-service allows ([`actions`]).
//!
//! | Route | |
//! |---|---|
//! | `GET /` | the listed servers; reloads itself every 10 s (no script) |
//! | `GET /s/{slug}` | a listed or unlisted server's page; hidden and unknown servers are 404 |
//! | `GET /api/public/servers` · `GET /api/public/servers/{slug}` | the same as JSON, open to other sites (CORS) |
//! | `GET /mods/{mod}/{version}/download` | a mod a listed or unlisted server runs with: its players' package (`server.zip` or `client.zip`), with `ETag` and `Range`; a package hosted elsewhere redirects there |
//! | `GET /assets/site.css` | the stylesheet |
//! | `GET /assets/theme.css` · `GET /s/{slug}/theme.css` | the site's own colours (and a server's accent), from the admin site's settings |
//! | `GET /branding/{name}` | a logo or banner the admins uploaded |
//! | `POST /s/{slug}/actions/restart` · `POST /s/{slug}/actions/next-map` | self-service, where switched on (see [`actions`]) |
//!
//! Pages are built from snapshots and the store only, never by asking a game server, and kept for
//! [`CACHE_FOR`], so a flood of visitors costs little. Each address gets [`PublicConfig::requests_per_minute`]
//! requests a minute, and [`PublicConfig::downloads_per_hour`] downloads an hour. No page or JSON carries an
//! IP address: players come from the status query, never from the player table.

pub mod actions;
mod view;

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use askama::Template;
use axum::Router;
use axum::extract::{ConnectInfo, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use ipnet::IpNet;
use jiff::Timestamp;

pub use view::{
    PublicActionState, PublicMod, PublicServer, PublicServerPage, PublicStatus, download_path,
};

use crate::backend::Backend;
use view::Context;

/// How long built pages are reused.
pub const CACHE_FOR: Duration = Duration::from_secs(3);

/// Public site settings (from `hd2sm.toml`).
#[derive(Debug, Clone)]
pub struct PublicConfig {
    /// The host players connect to (`hd2.example.org` or an address); shown with each server's port.
    pub address: Option<String>,
    /// Reverse proxies whose `X-Forwarded-For` is believed.
    pub trusted_proxies: Vec<IpNet>,
    /// Requests one address may make per minute.
    pub requests_per_minute: u32,
    /// The site's title.
    pub title: String,
    /// The mod library, for downloads; without it there are none.
    pub mods_dir: Option<PathBuf>,
    /// Mod downloads one address may start per hour.
    pub downloads_per_hour: u32,
    /// How long a "next map" request waits to see the new map before answering.
    pub action_wait: Duration,
    /// The admins' logos and banners.
    pub branding_dir: Option<PathBuf>,
}

impl Default for PublicConfig {
    fn default() -> Self {
        Self {
            address: None,
            trusted_proxies: Vec::new(),
            requests_per_minute: 120,
            title: "Hidden & Dangerous 2 servers".into(),
            mods_dir: None,
            downloads_per_hour: 30,
            action_wait: Duration::from_secs(8),
            branding_dir: None,
        }
    }
}

/// The visitor's address, as the limit middleware worked it out.
#[derive(Debug, Clone, Copy)]
struct Visitor(Option<IpAddr>);

/// Per-address token buckets. An address unseen for a whole window has a full bucket, so it is
/// forgotten then; the sweep runs at most every [`SWEEP_EVERY`], and past [`MAX_ADDRESSES`] new
/// addresses wait (security review B3: no scan on every request, no unbounded growth).
#[derive(Debug, Default)]
struct Limiter {
    buckets: Mutex<Buckets>,
}

#[derive(Debug, Default)]
struct Buckets {
    by_address: HashMap<IpAddr, (f64, Instant)>,
    swept: Option<Instant>,
}

const SWEEP_EVERY: Duration = Duration::from_secs(10);
const MAX_ADDRESSES: usize = 200_000;

impl Limiter {
    /// Takes one request from the address's bucket (`per_minute` a minute); `Err` with the seconds to wait
    /// when it is empty.
    fn take(&self, ip: IpAddr, per_minute: u32, now: Instant) -> Result<(), u64> {
        self.take_within(ip, per_minute, Duration::from_secs(60), now)
    }

    /// The same for `count` per `window`.
    fn take_within(
        &self,
        ip: IpAddr,
        count: u32,
        window: Duration,
        now: Instant,
    ) -> Result<(), u64> {
        let capacity = f64::from(count.max(1));
        let per_second = capacity / window.as_secs_f64().max(1.0);
        let mut buckets = self
            .buckets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if buckets
            .swept
            .is_none_or(|swept| now.duration_since(swept) >= SWEEP_EVERY)
        {
            buckets
                .by_address
                .retain(|_, (_, at)| now.duration_since(*at) < window);
            buckets.swept = Some(now);
        }
        if buckets.by_address.len() >= MAX_ADDRESSES && !buckets.by_address.contains_key(&ip) {
            return Err(SWEEP_EVERY.as_secs());
        }
        let (tokens, at) = buckets.by_address.entry(ip).or_insert((capacity, now));
        *tokens = (*tokens + now.duration_since(*at).as_secs_f64() * per_second).min(capacity);
        *at = now;
        if *tokens >= 1.0 {
            *tokens -= 1.0;
            Ok(())
        } else {
            Err(((1.0 - *tokens) / per_second).ceil() as u64)
        }
    }
}

#[derive(Default)]
struct Cache {
    look: Option<(Instant, Arc<Look>)>,
    overview: Option<(Instant, Arc<Vec<PublicServer>>)>,
    pages: HashMap<String, (Instant, Option<Arc<PublicServerPage>>)>,
}

/// The public site's state.
pub struct Public {
    backend: Arc<dyn Backend>,
    config: PublicConfig,
    limiter: Limiter,
    downloads: Limiter,
    /// Self-service tries.
    tries: Limiter,
    cache: Mutex<Cache>,
    keys: tokio::sync::Mutex<actions::Keys>,
    /// Held while one action is checked and taken.
    acting: tokio::sync::Mutex<()>,
}

impl Public {
    pub fn new(backend: Arc<dyn Backend>, config: PublicConfig) -> Arc<Self> {
        Arc::new(Self {
            backend,
            config,
            limiter: Limiter::default(),
            downloads: Limiter::default(),
            tries: Limiter::default(),
            cache: Mutex::new(Cache::default()),
            keys: tokio::sync::Mutex::new(actions::Keys::default()),
            acting: tokio::sync::Mutex::new(()),
        })
    }

    fn context(&self) -> Context<'_> {
        Context {
            backend: &*self.backend,
            address: self.config.address.as_deref(),
        }
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, Cache> {
        self.cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The site's look, from the admin site's settings.
    async fn look(&self) -> Result<Arc<Look>, Unavailable> {
        let now = Instant::now();
        if let Some((at, look)) = &self.cache().look
            && now.duration_since(*at) < CACHE_FOR
        {
            return Ok(look.clone());
        }
        let site = crate::branding::site(self.backend.store())
            .await
            .map_err(|error| {
                tracing::error!("public site look: {error}");
                Unavailable
            })?;
        let look = Arc::new(Look {
            title: self.config.title.clone(),
            site,
        });
        self.cache().look = Some((now, look.clone()));
        Ok(look)
    }

    async fn overview(&self) -> Result<Arc<Vec<PublicServer>>, Unavailable> {
        let now = Instant::now();
        if let Some((at, servers)) = &self.cache().overview
            && now.duration_since(*at) < CACHE_FOR
        {
            return Ok(servers.clone());
        }
        let servers = Arc::new(self.context().overview().await.map_err(|error| {
            tracing::error!("public overview: {error}");
            Unavailable
        })?);
        self.cache().overview = Some((now, servers.clone()));
        Ok(servers)
    }

    async fn page(&self, slug: &str) -> Result<Option<Arc<PublicServerPage>>, Unavailable> {
        let now = Instant::now();
        if let Some((at, page)) = self.cache().pages.get(slug)
            && now.duration_since(*at) < CACHE_FOR
        {
            return Ok(page.clone());
        }
        let page = self
            .context()
            .page(slug, self.backend.now())
            .await
            .map_err(|error| {
                tracing::error!("public page {slug}: {error}");
                Unavailable
            })?
            .map(Arc::new);
        let mut cache = self.cache();
        if cache.pages.len() > 1000 {
            cache.pages.clear();
        }
        cache.pages.insert(slug.to_owned(), (now, page.clone()));
        Ok(page)
    }
}

/// The store could not be read; logged where it happened.
struct Unavailable;

impl IntoResponse for Unavailable {
    fn into_response(self) -> Response {
        unavailable()
    }
}

fn unavailable() -> Response {
    (StatusCode::SERVICE_UNAVAILABLE, "Please try again shortly.").into_response()
}

/// The public routes, behind the rate limit and the security headers.
pub fn router(public: Arc<Public>) -> Router {
    Router::new()
        .route("/", get(overview_page))
        .route("/s/{slug}", get(server_page))
        .route("/s/{slug}/actions/{action}", post(actions::act))
        .route("/api/public/servers", get(overview_json))
        .route("/api/public/servers/{slug}", get(server_json))
        .route("/mods/{slug}/{version}/download", get(download))
        .route("/assets/site.css", get(stylesheet))
        .route("/assets/theme.css", get(site_theme))
        .route("/s/{slug}/theme.css", get(server_theme))
        .route("/branding/{name}", get(branding_image))
        .fallback(missing)
        .layer(middleware::from_fn_with_state(public.clone(), limit))
        .layer(middleware::from_fn(headers))
        .with_state(public)
}

async fn limit(State(public): State<Arc<Public>>, mut request: Request, next: Next) -> Response {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0.ip());
    // Limits and the stored visitor hash go by the address, an IPv6 address by its /64.
    let ip =
        crate::admin::session::client_ip(peer, request.headers(), &public.config.trusted_proxies)
            .map(crate::admin::session::limit_key);
    if let Some(ip) = ip
        && let Err(wait) =
            public
                .limiter
                .take(ip, public.config.requests_per_minute, Instant::now())
    {
        let mut response = (
            StatusCode::TOO_MANY_REQUESTS,
            "Too many requests: please wait a moment.",
        )
            .into_response();
        if let Ok(value) = HeaderValue::from_str(&wait.to_string()) {
            response.headers_mut().insert(header::RETRY_AFTER, value);
        }
        return response;
    }
    request.extensions_mut().insert(Visitor(ip));
    next.run(request).await
}

fn too_many(wait: u64, what: &'static str) -> Response {
    let mut response = (StatusCode::TOO_MANY_REQUESTS, what).into_response();
    if let Ok(value) = HeaderValue::from_str(&wait.to_string()) {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

/// One byte range of a file of `len` bytes, from a `Range` header: `Ok(None)` for the whole file (no
/// header, or a form this does not serve, such as several ranges), `Err` when the range cannot be served.
fn byte_range(header: Option<&str>, len: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(spec) = header.and_then(|h| h.trim().strip_prefix("bytes=")) else {
        return Ok(None);
    };
    if spec.contains(',') {
        return Ok(None);
    }
    let (start, end) = spec.split_once('-').ok_or(())?;
    let (start, end) = (start.trim(), end.trim());
    let range = if start.is_empty() {
        let suffix: u64 = end.parse().map_err(|_| ())?;
        if suffix == 0 {
            return Err(());
        }
        (len.saturating_sub(suffix), len.checked_sub(1).ok_or(())?)
    } else {
        let start: u64 = start.parse().map_err(|_| ())?;
        let end = if end.is_empty() {
            len.checked_sub(1).ok_or(())?
        } else {
            end.parse::<u64>()
                .map_err(|_| ())?
                .min(len.saturating_sub(1))
        };
        (start, end)
    };
    if range.0 > range.1 || range.0 >= len {
        return Err(());
    }
    Ok(Some(range))
}

async fn download(
    State(public): State<Arc<Public>>,
    Path((slug, version)): Path<(String, String)>,
    axum::Extension(visitor): axum::Extension<Visitor>,
    request_headers: HeaderMap,
) -> Response {
    let found = match public.context().public_mod(&slug, &version).await {
        Ok(found) => found,
        Err(error) => {
            tracing::error!("public download {slug} {version}: {error}");
            return unavailable();
        }
    };
    let (Some((record, version)), Some(library)) = (found, public.config.mods_dir.as_ref()) else {
        return missing_page(&public).await;
    };
    let (file, sha256) = match &version.client {
        hd2sm_core::mods::ClientPackage::Url { url } => {
            return (
                StatusCode::FOUND,
                [(header::LOCATION, url.clone())],
                "Hosted elsewhere.",
            )
                .into_response();
        }
        hd2sm_core::mods::ClientPackage::Server { sha256, .. } => {
            (hd2sm_core::mods::SERVER_ZIP, sha256.clone())
        }
        hd2sm_core::mods::ClientPackage::Zip { sha256, .. } => {
            (hd2sm_core::mods::CLIENT_ZIP, sha256.clone())
        }
        hd2sm_core::mods::ClientPackage::None => return missing_page(&public).await,
    };
    let etag = format!("\"{sha256}\"");
    if request_headers
        .get(header::IF_NONE_MATCH)
        .is_some_and(|v| v.as_bytes() == etag.as_bytes())
    {
        return (StatusCode::NOT_MODIFIED, [(header::ETAG, etag)]).into_response();
    }
    if let Visitor(Some(ip)) = visitor
        && let Err(wait) = public.downloads.take_within(
            ip,
            public.config.downloads_per_hour,
            Duration::from_secs(3600),
            Instant::now(),
        )
    {
        return too_many(
            wait,
            "Too many downloads from your address: please try again later.",
        );
    }
    let path = library.join(&record.slug).join(&version.version).join(file);
    serve_file(
        &path,
        &format!("{}-{}.zip", record.slug, version.version),
        etag,
        &request_headers,
    )
    .await
}

async fn serve_file(
    path: &std::path::Path,
    filename: &str,
    etag: String,
    request_headers: &HeaderMap,
) -> Response {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};

    let mut file = match tokio::fs::File::open(path).await {
        Ok(file) => file,
        Err(error) => {
            tracing::error!("public download {}: {error}", path.display());
            return unavailable();
        }
    };
    let len = match file.metadata().await {
        Ok(metadata) => metadata.len(),
        Err(_) => return unavailable(),
    };
    // A range is only for the same file: If-Range must name it.
    let same = request_headers
        .get(header::IF_RANGE)
        .is_none_or(|v| v.as_bytes() == etag.as_bytes());
    let range = if same {
        byte_range(
            request_headers
                .get(header::RANGE)
                .and_then(|v| v.to_str().ok()),
            len,
        )
    } else {
        Ok(None)
    };
    let (status, start, end) = match range {
        Ok(Some((start, end))) => (StatusCode::PARTIAL_CONTENT, start, end),
        Ok(None) => (StatusCode::OK, 0, len.saturating_sub(1)),
        Err(()) => {
            return (
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{len}"))],
            )
                .into_response();
        }
    };
    let count = if len == 0 { 0 } else { end - start + 1 };
    if start > 0 && file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
        return unavailable();
    }
    let stream = futures_util::stream::unfold((file, count), |(mut file, left)| async move {
        if left == 0 {
            return None;
        }
        let mut buffer = vec![0u8; left.min(64 * 1024) as usize];
        match file.read(&mut buffer).await {
            Ok(0) => None,
            Ok(read) => {
                buffer.truncate(read);
                Some((
                    Ok::<_, std::io::Error>(axum::body::Bytes::from(buffer)),
                    (file, left - read as u64),
                ))
            }
            Err(error) => Some((Err(error), (file, 0))),
        }
    });
    let mut response = Response::new(axum::body::Body::from_stream(stream));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    let mut set = |name, value: String| {
        if let Ok(value) = HeaderValue::from_str(&value) {
            headers.insert(name, value);
        }
    };
    set(header::CONTENT_TYPE, "application/zip".into());
    set(header::CONTENT_LENGTH, count.to_string());
    set(
        header::CONTENT_DISPOSITION,
        format!("attachment; filename=\"{filename}\""),
    );
    set(header::ETAG, etag);
    set(header::ACCEPT_RANGES, "bytes".into());
    set(header::CACHE_CONTROL, "public, max-age=86400".into());
    if status == StatusCode::PARTIAL_CONTENT {
        set(header::CONTENT_RANGE, format!("bytes {start}-{end}/{len}"));
    }
    response
}

/// No scripts at all, styles from the site only, never framed.
const CSP: &str = "default-src 'none'; style-src 'self'; img-src 'self'; base-uri 'none'; \
                   form-action 'self'; frame-ancestors 'none'";

async fn headers(request: Request, next: Next) -> Response {
    let api = request.uri().path().starts_with("/api/public/");
    let mut response = next.run(request).await;
    let failed = response.status().is_client_error() || response.status().is_server_error();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        // Not `no-referrer`: browsers then send `Origin: null` with the action forms.
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    if api {
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        );
    }
    if !headers.contains_key(header::CACHE_CONTROL) {
        // An error is one visitor's (a limit, a page that is gone): a cache in front must not hand it to
        // others (security review B8).
        let value = if failed {
            "no-store"
        } else {
            "public, max-age=3"
        };
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(value));
    }
    response
}

/// "3 h 20 min", "5 min".
fn uptime(since: Option<Timestamp>, now: Timestamp) -> String {
    let Some(since) = since else {
        return String::new();
    };
    let minutes = now.duration_since(since).as_secs().max(0) / 60;
    match (minutes / (24 * 60), minutes / 60 % 24, minutes % 60) {
        (0, 0, m) => format!("{m} min"),
        (0, h, m) => format!("{h} h {m} min"),
        (d, h, _) => format!("{d} d {h} h"),
    }
}

struct Card {
    s: PublicServer,
    uptime: String,
    /// Maintenance left, in words.
    maintenance: Option<String>,
}

/// What every page shows of the site's look.
pub(crate) struct Look {
    title: String,
    site: hd2sm_core::branding::SiteBranding,
}

impl Look {
    /// The footer line: the admins' own, else hd2sm's.
    fn footer(&self) -> &str {
        if self.site.footer.is_empty() {
            "Run with hd2sm."
        } else {
            &self.site.footer
        }
    }
}

#[derive(Template)]
#[template(path = "site/overview.html")]
struct OverviewPage {
    look: Arc<Look>,
    cards: Vec<Card>,
}

/// The 24 h player chart as SVG points.
struct Chart {
    points: String,
    peak: u16,
}

const CHART_WIDTH: f64 = 600.0;
const CHART_HEIGHT: f64 = 80.0;

fn chart(page: &PublicServerPage, now: Timestamp) -> Option<Chart> {
    if page.history.is_empty() {
        return None;
    }
    let peak = page.history.iter().map(|p| p.players).max().unwrap_or(0);
    let top = f64::from(peak.max(page.server.max_players).max(1));
    let span = 24.0 * 3600.0;
    let points = page
        .history
        .iter()
        .map(|p| {
            let age = now.duration_since(p.at).as_secs_f64().clamp(0.0, span);
            let x = CHART_WIDTH * (1.0 - age / span);
            let y = CHART_HEIGHT - CHART_HEIGHT * f64::from(p.players) / top;
            format!("{x:.1},{y:.1}")
        })
        .collect::<Vec<_>>()
        .join(" ");
    Some(Chart { points, peak })
}

/// A self-service button.
struct ActionButton {
    path: &'static str,
    label: &'static str,
    help: &'static str,
    token: String,
    state: PublicActionState,
}

#[derive(Template)]
#[template(path = "site/server.html")]
struct ServerPage {
    look: Arc<Look>,
    p: Arc<PublicServerPage>,
    uptime: String,
    /// Maintenance left, in words.
    maintenance: Option<String>,
    chart: Option<Chart>,
    buttons: Vec<ActionButton>,
    note: Option<actions::ResultNote>,
}

#[derive(serde::Deserialize)]
struct ResultQuery {
    result: Option<String>,
    n: Option<u64>,
}

#[derive(Template)]
#[template(path = "site/missing.html")]
struct MissingPage {
    look: Arc<Look>,
}

fn html(template: &impl Template) -> Response {
    match template.render() {
        Ok(body) => Html(body).into_response(),
        Err(error) => {
            tracing::error!("public page: {error}");
            unavailable()
        }
    }
}

async fn overview_page(State(public): State<Arc<Public>>) -> Response {
    let (servers, look) = match (public.overview().await, public.look().await) {
        (Ok(servers), Ok(look)) => (servers, look),
        (Err(error), _) | (_, Err(error)) => return error.into_response(),
    };
    let now = public.backend.now();
    html(&OverviewPage {
        look,
        cards: servers
            .iter()
            .map(|s| Card {
                uptime: uptime(s.up_since, now),
                maintenance: s.maintenance_left(now),
                s: s.clone(),
            })
            .collect(),
    })
}

async fn server_page(
    State(public): State<Arc<Public>>,
    Path(slug): Path<String>,
    Query(query): Query<ResultQuery>,
) -> Response {
    let look = match public.look().await {
        Ok(look) => look,
        Err(error) => return error.into_response(),
    };
    match public.page(&slug).await {
        Ok(Some(page)) => {
            let now = public.backend.now();
            let mut buttons = Vec::new();
            for state in &page.actions {
                let (label, help) = match state.action {
                    hd2sm_core::public::PublicAction::Restart => (
                        "Restart server",
                        "For when the server hangs or has crashed.",
                    ),
                    hd2sm_core::public::PublicAction::NextMap => {
                        ("Load next map", "When nobody is playing.")
                    }
                };
                let token = match public.token(page.id, state.action, now).await {
                    Ok(token) => token,
                    Err(error) => {
                        tracing::error!("public page {slug}: {error}");
                        return unavailable();
                    }
                };
                buttons.push(ActionButton {
                    path: actions::action_path(state.action),
                    label,
                    help,
                    token,
                    state: state.clone(),
                });
            }
            let note = query
                .result
                .as_deref()
                .and_then(|result| actions::result_note(result, query.n));
            let mut response = html(&ServerPage {
                look,
                uptime: uptime(page.server.up_since, now),
                maintenance: page.server.maintenance_left(now),
                chart: chart(&page, now),
                p: page,
                buttons,
                note,
            });
            if !response.headers().contains_key(header::CACHE_CONTROL) {
                // The forms carry tokens: not for shared caches.
                response.headers_mut().insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("private, max-age=3"),
                );
            }
            response
        }
        Ok(None) => missing_page(&public).await,
        Err(error) => error.into_response(),
    }
}

async fn missing_page(public: &Public) -> Response {
    let look = match public.look().await {
        Ok(look) => look,
        Err(error) => return error.into_response(),
    };
    let mut response = html(&MissingPage { look });
    *response.status_mut() = StatusCode::NOT_FOUND;
    response
}

async fn missing(State(public): State<Arc<Public>>) -> Response {
    missing_page(&public).await
}

fn css(body: String) -> Response {
    ([(header::CONTENT_TYPE, "text/css; charset=utf-8")], body).into_response()
}

async fn site_theme(State(public): State<Arc<Public>>) -> Response {
    match public.look().await {
        Ok(look) => css(hd2sm_core::branding::theme_css(&look.site.theme, None)),
        Err(error) => error.into_response(),
    }
}

/// A listed or unlisted server's colours; its own file, so that the site's stylesheet names no server.
async fn server_theme(State(public): State<Arc<Public>>, Path(slug): Path<String>) -> Response {
    let look = match public.look().await {
        Ok(look) => look,
        Err(error) => return error.into_response(),
    };
    match public.page(&slug).await {
        Ok(Some(page)) => css(hd2sm_core::branding::theme_css(
            &look.site.theme,
            Some(&page.branding),
        )),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => error.into_response(),
    }
}

async fn branding_image(State(public): State<Arc<Public>>, Path(name): Path<String>) -> Response {
    crate::branding::image_response(public.config.branding_dir.as_ref(), &name).await
}

async fn overview_json(State(public): State<Arc<Public>>) -> Response {
    match public.overview().await {
        Ok(servers) => axum::Json(serde_json::json!({ "servers": &*servers })).into_response(),
        Err(error) => error.into_response(),
    }
}

async fn server_json(State(public): State<Arc<Public>>, Path(slug): Path<String>) -> Response {
    match public.page(&slug).await {
        Ok(Some(page)) => axum::Json(&*page).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({ "error": "no such server" })),
        )
            .into_response(),
        Err(error) => error.into_response(),
    }
}

async fn stylesheet(request_headers: HeaderMap) -> Response {
    const CSS: &str = include_str!("../../assets/site.css");
    let etag = format!("\"{:x}\"", {
        use sha2::Digest;
        let digest = sha2::Sha256::digest(CSS.as_bytes());
        u64::from_be_bytes(digest[..8].try_into().unwrap_or_default())
    });
    if request_headers
        .get(header::IF_NONE_MATCH)
        .is_some_and(|v| v.as_bytes() == etag.as_bytes())
    {
        return StatusCode::NOT_MODIFIED.into_response();
    }
    (
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8".to_owned()),
            (header::CACHE_CONTROL, "public, max-age=3600".to_owned()),
            (header::ETAG, etag),
        ],
        CSS,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limiter_forgets_idle_addresses_and_stays_bounded() {
        let limiter = Limiter::default();
        let start = Instant::now();
        let one = IpAddr::from([192, 0, 2, 1]);
        let two = IpAddr::from([192, 0, 2, 2]);
        limiter
            .take_within(one, 2, Duration::from_secs(3600), start)
            .unwrap();
        limiter
            .take_within(one, 2, Duration::from_secs(3600), start)
            .unwrap();
        // Ten minutes later another address sweeps. The first is still remembered (its window is an
        // hour), so it is still limited instead of getting a fresh bucket.
        let later = start + Duration::from_secs(600);
        limiter
            .take_within(two, 2, Duration::from_secs(3600), later)
            .unwrap();
        assert!(
            limiter
                .take_within(one, 2, Duration::from_secs(3600), later)
                .is_err(),
            "not forgotten after 10 minutes"
        );
        let much_later = start + Duration::from_secs(7200);
        limiter.take(two, 5, much_later).unwrap();
        assert_eq!(
            limiter.buckets.lock().unwrap().by_address.len(),
            1,
            "idle for a window: forgotten"
        );
        assert_eq!(
            crate::admin::session::limit_key("2001:db8:1:2:aaaa::1".parse().unwrap()),
            "2001:db8:1:2::".parse::<IpAddr>().unwrap()
        );
        assert_eq!(
            crate::admin::session::limit_key("::ffff:192.0.2.9".parse().unwrap()),
            IpAddr::from([192, 0, 2, 9])
        );
    }

    #[test]
    fn the_limiter_refills_over_time() {
        let limiter = Limiter::default();
        let ip: IpAddr = "203.0.113.9".parse().unwrap();
        let start = Instant::now();
        for _ in 0..3 {
            limiter.take(ip, 3, start).unwrap();
        }
        let wait = limiter.take(ip, 3, start).unwrap_err();
        assert_eq!(wait, 20, "3 a minute: one every 20 s");
        assert!(limiter.take(ip, 3, start + Duration::from_secs(20)).is_ok());
        let other: IpAddr = "203.0.113.10".parse().unwrap();
        assert!(limiter.take(other, 3, start).is_ok(), "per address");
    }

    #[test]
    fn byte_ranges() {
        assert_eq!(byte_range(None, 100), Ok(None));
        assert_eq!(byte_range(Some("bytes=0-9"), 100), Ok(Some((0, 9))));
        assert_eq!(byte_range(Some("bytes=90-"), 100), Ok(Some((90, 99))));
        assert_eq!(byte_range(Some("bytes=-5"), 100), Ok(Some((95, 99))));
        assert_eq!(byte_range(Some("bytes=50-500"), 100), Ok(Some((50, 99))));
        assert_eq!(
            byte_range(Some("bytes=0-1,5-6"), 100),
            Ok(None),
            "several: the whole file"
        );
        assert_eq!(byte_range(Some("items=0-1"), 100), Ok(None));
        for bad in [
            "bytes=100-",
            "bytes=9-3",
            "bytes=-0",
            "bytes=x-1",
            "bytes=5",
        ] {
            assert_eq!(byte_range(Some(bad), 100), Err(()), "{bad}");
        }
    }

    #[test]
    fn uptimes_read_naturally() {
        let now = Timestamp::from_second(1_000_000).unwrap();
        let ago = |s: i64| Some(Timestamp::from_second(1_000_000 - s).unwrap());
        assert_eq!(uptime(ago(300), now), "5 min");
        assert_eq!(uptime(ago(3 * 3600 + 1200), now), "3 h 20 min");
        assert_eq!(uptime(ago(2 * 86400 + 3600), now), "2 d 1 h");
        assert_eq!(uptime(None, now), "");
    }
}
