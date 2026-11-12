//! The public site (`docs/02-plan.md` §11, Phase 5b): its own listener and router, no sessions, nothing
//! that changes anything (self-service comes in 5d).
//!
//! | Route | |
//! |---|---|
//! | `GET /` | the listed servers; reloads itself every 10 s (no script) |
//! | `GET /s/{slug}` | a listed or unlisted server's page; hidden and unknown servers are 404 |
//! | `GET /api/public/servers` · `GET /api/public/servers/{slug}` | the same as JSON, open to other sites (CORS) |
//! | `GET /assets/site.css` | the stylesheet |
//!
//! Pages are built from snapshots and the store only, never by asking a game server, and kept for
//! [`CACHE_FOR`], so a flood of visitors costs little. Each address gets [`PublicConfig::requests_per_minute`]
//! requests a minute. No page or JSON carries an IP address: players come from the status query, never
//! from the player table.

mod view;

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use askama::Template;
use axum::Router;
use axum::extract::{ConnectInfo, Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use ipnet::IpNet;
use jiff::Timestamp;

pub use view::{PublicServer, PublicServerPage, PublicStatus};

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
}

impl Default for PublicConfig {
    fn default() -> Self {
        Self {
            address: None,
            trusted_proxies: Vec::new(),
            requests_per_minute: 120,
            title: "Hidden & Dangerous 2 servers".into(),
        }
    }
}

/// Per-address token buckets.
#[derive(Debug, Default)]
struct Limiter {
    buckets: Mutex<HashMap<IpAddr, (f64, Instant)>>,
}

impl Limiter {
    /// Takes one request from the address's bucket; `Err` with the seconds to wait when it is empty.
    fn take(&self, ip: IpAddr, per_minute: u32, now: Instant) -> Result<(), u64> {
        let capacity = f64::from(per_minute.max(1));
        let per_second = capacity / 60.0;
        let mut buckets = self
            .buckets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if buckets.len() > 50_000 {
            buckets.retain(|_, (_, at)| now.duration_since(*at) < Duration::from_secs(120));
        }
        let (tokens, at) = buckets.entry(ip).or_insert((capacity, now));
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
    overview: Option<(Instant, Arc<Vec<PublicServer>>)>,
    pages: HashMap<String, (Instant, Option<Arc<PublicServerPage>>)>,
}

/// The public site's state.
pub struct Public {
    backend: Arc<dyn Backend>,
    config: PublicConfig,
    limiter: Limiter,
    cache: Mutex<Cache>,
}

impl Public {
    pub fn new(backend: Arc<dyn Backend>, config: PublicConfig) -> Arc<Self> {
        Arc::new(Self {
            backend,
            config,
            limiter: Limiter::default(),
            cache: Mutex::new(Cache::default()),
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
        .route("/api/public/servers", get(overview_json))
        .route("/api/public/servers/{slug}", get(server_json))
        .route("/assets/site.css", get(stylesheet))
        .fallback(missing)
        .layer(middleware::from_fn_with_state(public.clone(), limit))
        .layer(middleware::from_fn(headers))
        .with_state(public)
}

async fn limit(State(public): State<Arc<Public>>, request: Request, next: Next) -> Response {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0.ip());
    let ip =
        crate::admin::session::client_ip(peer, request.headers(), &public.config.trusted_proxies);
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
    next.run(request).await
}

/// No scripts at all, styles from the site only, never framed.
const CSP: &str = "default-src 'none'; style-src 'self'; img-src 'self'; base-uri 'none'; \
                   form-action 'self'; frame-ancestors 'none'";

async fn headers(request: Request, next: Next) -> Response {
    let api = request.uri().path().starts_with("/api/public/");
    let mut response = next.run(request).await;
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
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    if api {
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        );
    }
    if !headers.contains_key(header::CACHE_CONTROL) {
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=3"),
        );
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
}

#[derive(Template)]
#[template(path = "site/overview.html")]
struct OverviewPage {
    title: String,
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

#[derive(Template)]
#[template(path = "site/server.html")]
struct ServerPage {
    title: String,
    p: Arc<PublicServerPage>,
    uptime: String,
    chart: Option<Chart>,
}

#[derive(Template)]
#[template(path = "site/missing.html")]
struct MissingPage {
    title: String,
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
    let servers = match public.overview().await {
        Ok(servers) => servers,
        Err(error) => return error.into_response(),
    };
    let now = public.backend.now();
    html(&OverviewPage {
        title: public.config.title.clone(),
        cards: servers
            .iter()
            .map(|s| Card {
                uptime: uptime(s.up_since, now),
                s: s.clone(),
            })
            .collect(),
    })
}

async fn server_page(State(public): State<Arc<Public>>, Path(slug): Path<String>) -> Response {
    match public.page(&slug).await {
        Ok(Some(page)) => {
            let now = public.backend.now();
            html(&ServerPage {
                title: public.config.title.clone(),
                uptime: uptime(page.server.up_since, now),
                chart: chart(&page, now),
                p: page,
            })
        }
        Ok(None) => missing_page(&public),
        Err(error) => error.into_response(),
    }
}

fn missing_page(public: &Public) -> Response {
    let mut response = html(&MissingPage {
        title: public.config.title.clone(),
    });
    *response.status_mut() = StatusCode::NOT_FOUND;
    response
}

async fn missing(State(public): State<Arc<Public>>) -> Response {
    missing_page(&public)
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
    fn uptimes_read_naturally() {
        let now = Timestamp::from_second(1_000_000).unwrap();
        let ago = |s: i64| Some(Timestamp::from_second(1_000_000 - s).unwrap());
        assert_eq!(uptime(ago(300), now), "5 min");
        assert_eq!(uptime(ago(3 * 3600 + 1200), now), "3 h 20 min");
        assert_eq!(uptime(ago(2 * 86400 + 3600), now), "2 d 1 h");
        assert_eq!(uptime(None, now), "");
    }
}
