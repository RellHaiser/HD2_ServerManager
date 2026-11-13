//! Sessions, CSRF, the `Origin` check and security headers (`docs/02-plan.md` §12.2).
//!
//! - The session cookie is `__Host-hd2sm_session`: `Secure`, `HttpOnly`, `SameSite=Strict`, `Path=/`, no
//!   `Domain`, no expiry (it ends with the browser; the server ends it after 30 idle minutes or 12 hours).
//!   It holds a 256-bit random id; the store keeps only its SHA-256.
//! - Each session has a CSRF token, returned when the session is issued and by `GET /admin/api/me`. Every
//!   request that changes something must send it back in `X-CSRF-Token`.
//! - Requests that change something must also come from the admin site itself: an `Origin` naming
//!   another site (or `Sec-Fetch-Site: cross-site`) is refused before any route runs.
//! - A new session id (and CSRF token) is issued on every privilege change: after the TOTP code, after a
//!   password or TOTP change, and after re-authentication (sudo).
//! - The client's address (for throttling, the allow-list and the audit log) is the TCP peer, or, behind a
//!   configured trusted proxy, the address it reports in `X-Forwarded-For`.

use std::net::{IpAddr, SocketAddr};
use std::ops::Deref;
use std::sync::Arc;

use axum::Json;
use axum::extract::{ConnectInfo, FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use hd2sm_core::model::{Actor, UserId};
use hd2sm_core::rbac::{self, Assignment, On, Permission, Visibility};
use hd2sm_store::users::Hash;
use hd2sm_store::{NewAudit, NewSession, SessionRecord, SessionStage, StoreError, UserRecord};
use ipnet::IpNet;
use jiff::{SignedDuration, Timestamp};

use super::Admin;
use crate::auth::{new_token, same_secret, token_hash};
use crate::error::{ApiError, ApiResult};

pub const COOKIE: &str = "__Host-hd2sm_session";
pub const CSRF_HEADER: &str = "x-csrf-token";

/// A session ends after this long without a request.
pub const IDLE: SignedDuration = SignedDuration::from_mins(30);
/// … and after this long whatever the activity.
pub const ABSOLUTE: SignedDuration = SignedDuration::from_hours(12);
/// Time to enter the TOTP code after the password.
pub const TOTP_STEP: SignedDuration = SignedDuration::from_mins(5);
/// How long a re-authentication (sudo) lasts.
pub const SUDO: SignedDuration = SignedDuration::from_mins(10);
/// `last_seen_at` is written at most this often.
const TOUCH_AFTER: SignedDuration = SignedDuration::from_secs(15);

const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; \
                   connect-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; \
                   frame-ancestors 'none'";

pub(crate) fn later(at: Timestamp, by: SignedDuration) -> ApiResult<Timestamp> {
    at.checked_add(by).map_err(ApiError::internal)
}

/// The client's address, resolved once per request by [`check_client`].
#[derive(Debug, Clone, Copy)]
struct ClientAddr(Option<IpAddr>);

/// The address a request comes from. The TCP peer, unless the peer is a trusted proxy: then the
/// `X-Forwarded-For` hops are read from the right, skipping trusted proxies, and the first other address is
/// the client. A malformed header is not believed (the peer is used).
pub fn client_ip(peer: Option<IpAddr>, headers: &HeaderMap, trusted: &[IpNet]) -> Option<IpAddr> {
    let peer = peer.map(|ip| ip.to_canonical())?;
    let is_trusted = |ip: &IpAddr| trusted.iter().any(|net| net.contains(ip));
    if !is_trusted(&peer) {
        return Some(peer);
    }
    let mut hops = Vec::new();
    for value in headers.get_all("x-forwarded-for") {
        let Ok(value) = value.to_str() else {
            return Some(peer);
        };
        for hop in value.split(',') {
            match hop.trim().parse::<IpAddr>() {
                Ok(ip) => hops.push(ip.to_canonical()),
                Err(_) => return Some(peer),
            }
        }
    }
    let client = hops
        .iter()
        .rev()
        .find(|ip| !is_trusted(ip))
        .or(hops.first())
        .copied();
    Some(client.unwrap_or(peer))
}

/// The address limits are kept for: an IPv6 address stands for its /64, the network one subscriber
/// usually gets, so a client cannot dodge a limit by changing addresses within it (security review B2).
pub fn limit_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => {
            let s = v6.segments();
            IpAddr::V6(std::net::Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
        }
        v4 => v4,
    }
}

/// Resolves the client's address and refuses addresses outside the admin allow-list (when one is set).
pub(crate) async fn check_client(
    State(admin): State<Arc<Admin>>,
    mut request: Request,
    next: Next,
) -> Response {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0.ip());
    let config = admin.config();
    let ip = client_ip(peer, request.headers(), &config.trusted_proxies);
    if !config.allow_ips.is_empty()
        && !ip.is_some_and(|ip| config.allow_ips.iter().any(|net| net.contains(&ip)))
    {
        let shown = ip.map_or_else(|| "unknown".to_owned(), |ip| ip.to_string());
        tracing::warn!("admin request from {shown} refused: not in admin.allow_ips");
        return ApiError::forbidden("the admin site is not open to this address")
            .with_code("address_not_allowed")
            .into_response();
    }
    request.extensions_mut().insert(ClientAddr(ip));
    next.run(request).await
}

/// Who sent the request: their address (see [`client_ip`]) and user agent.
#[derive(Debug, Clone, Default)]
pub struct Client {
    pub ip: Option<IpAddr>,
    pub user_agent: Option<String>,
}

impl Client {
    fn from_parts(parts: &Parts) -> Self {
        Self {
            ip: match parts.extensions.get::<ClientAddr>() {
                Some(resolved) => resolved.0,
                None => parts
                    .extensions
                    .get::<ConnectInfo<SocketAddr>>()
                    .map(|info| info.0.ip().to_canonical()),
            },
            user_agent: parts
                .headers
                .get(header::USER_AGENT)
                .and_then(|v| v.to_str().ok())
                .map(|v| v.chars().take(200).collect()),
        }
    }

    /// For the audit log.
    pub fn source(&self) -> String {
        self.ip
            .map_or_else(|| "unknown".to_owned(), |ip| ip.to_string())
    }

    /// The login throttle's key for this address.
    pub fn throttle_key(&self) -> String {
        match self.ip {
            Some(ip) => format!("ip:{}", limit_key(ip)),
            None => "ip:unknown".to_owned(),
        }
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Client {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(Self::from_parts(parts))
    }
}

fn cookie_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == COOKIE)
        .map(|(_, value)| value.trim().to_owned())
        .filter(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn set_cookie(token: &str) -> HeaderValue {
    HeaderValue::from_str(&format!(
        "{COOKIE}={token}; Path=/; Secure; HttpOnly; SameSite=Strict"
    ))
    .unwrap_or_else(|_| clear_cookie())
}

pub(crate) fn clear_cookie() -> HeaderValue {
    HeaderValue::from_static(
        "__Host-hd2sm_session=; Path=/; Max-Age=0; Secure; HttpOnly; SameSite=Strict",
    )
}

/// A session just issued: its cookie and CSRF token go back to the client once.
pub(crate) struct Issued {
    pub id_hash: Hash,
    token: String,
    pub csrf_token: String,
    pub stage: SessionStage,
}

impl Issued {
    /// The cookie plus a JSON body with `stage`, `csrf_token` and `extra`'s fields.
    pub fn reply(&self, status: StatusCode, extra: serde_json::Value) -> Response {
        let mut body = serde_json::json!({
            "stage": self.stage,
            "csrf_token": self.csrf_token,
        });
        if let (Some(body), serde_json::Value::Object(extra)) = (body.as_object_mut(), extra) {
            body.extend(extra);
        }
        let mut response = (status, Json(body)).into_response();
        response
            .headers_mut()
            .insert(header::SET_COOKIE, set_cookie(&self.token));
        response
    }
}

/// Opens a session for `user`, replacing (with a new id) the one in `replacing`.
pub(crate) async fn issue(
    admin: &Admin,
    user: UserId,
    stage: SessionStage,
    client: &Client,
    replacing: Option<Hash>,
) -> ApiResult<Issued> {
    let now = admin.now();
    let token = new_token();
    let csrf_token = new_token();
    let session = NewSession {
        id_hash: token_hash(&token),
        user,
        stage,
        csrf_token: csrf_token.clone(),
        created_at: now,
        expires_at: later(
            now,
            match stage {
                SessionStage::AwaitingTotp => TOTP_STEP,
                SessionStage::Full => ABSOLUTE,
            },
        )?,
        ip: client.ip.map(|ip| ip.to_string()),
        user_agent: client.user_agent.clone(),
    };
    let id_hash = session.id_hash;
    match replacing {
        Some(old) => admin.store().replace_session(old, session).await?,
        None => admin.store().create_session(session).await?,
    }
    Ok(Issued {
        id_hash,
        token,
        csrf_token,
        stage,
    })
}

/// The session the request's cookie names, if it is still valid; an ended one is deleted.
pub(crate) async fn from_cookie(
    admin: &Admin,
    headers: &HeaderMap,
) -> ApiResult<Option<SessionRecord>> {
    let Some(token) = cookie_token(headers) else {
        return Ok(None);
    };
    let hash = token_hash(&token);
    let Some(session) = admin.store().session(hash).await? else {
        return Ok(None);
    };
    let now = admin.now();
    let idle =
        session.stage == SessionStage::Full && now.duration_since(session.last_seen_at) >= IDLE;
    if session.expires_at <= now || idle {
        admin.store().delete_session(hash).await?;
        return Ok(None);
    }
    Ok(Some(session))
}

fn check_csrf(parts: &Parts, session: &SessionRecord) -> ApiResult<()> {
    if parts.method.is_safe() {
        return Ok(());
    }
    let sent = parts
        .headers
        .get(CSRF_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if same_secret(sent, &session.csrf_token) {
        Ok(())
    } else {
        Err(
            ApiError::forbidden("missing or wrong CSRF token (send it in the X-CSRF-Token header)")
                .with_code("csrf"),
        )
    }
}

fn signed_out() -> ApiError {
    ApiError::unauthorized("sign in first").with_code("signed_out")
}

/// A signed-in user, even one who must still change their password or set up TOTP (the own-account
/// routes accept these).
pub struct SignedIn {
    pub user: UserRecord,
    pub session: SessionRecord,
    pub client: Client,
}

impl FromRequestParts<Arc<Admin>> for SignedIn {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, admin: &Arc<Admin>) -> ApiResult<Self> {
        let session = from_cookie(admin, &parts.headers)
            .await?
            .ok_or_else(signed_out)?;
        if session.stage != SessionStage::Full {
            return Err(
                ApiError::unauthorized("finish signing in with your TOTP code")
                    .with_code("totp_pending"),
            );
        }
        check_csrf(parts, &session)?;
        let user = match admin.store().user(session.user).await {
            Ok(user) => user,
            Err(StoreError::NotFound(_)) => return Err(signed_out()),
            Err(error) => return Err(error.into()),
        };
        if user.disabled {
            admin.store().delete_session(session.id_hash).await?;
            return Err(signed_out());
        }
        let now = admin.now();
        if now.duration_since(session.last_seen_at) >= TOUCH_AFTER {
            admin.store().touch_session(session.id_hash, now).await?;
        }
        Ok(Self {
            user,
            session,
            client: Client::from_parts(parts),
        })
    }
}

impl SignedIn {
    pub fn actor(&self) -> Actor {
        Actor::User(self.user.id)
    }

    /// An audit entry by this user from this client.
    pub fn audit(&self, at: Timestamp, action: &str) -> NewAudit {
        NewAudit::new(at, self.actor(), action)
            .by(&self.user.username)
            .from(&self.client.source())
    }

    pub fn assignments(&self) -> &[Assignment] {
        &self.user.assignments
    }

    pub fn can(&self, permission: Permission, on: On) -> bool {
        rbac::is_allowed(&self.user.assignments, permission, on)
    }

    pub fn require(&self, permission: Permission, on: On) -> ApiResult<()> {
        if self.can(permission, on) {
            Ok(())
        } else {
            let name = serde_json::to_value(permission)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default();
            Err(
                ApiError::forbidden(format!("this needs the {name} permission"))
                    .with_code("forbidden"),
            )
        }
    }

    pub fn visibility(&self) -> Visibility {
        rbac::visible_servers(&self.user.assignments)
    }
}

/// A signed-in user with nothing pending: every route except the own-account ones takes this.
pub struct CurrentUser(pub SignedIn);

impl Deref for CurrentUser {
    type Target = SignedIn;
    fn deref(&self) -> &SignedIn {
        &self.0
    }
}

impl FromRequestParts<Arc<Admin>> for CurrentUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, admin: &Arc<Admin>) -> ApiResult<Self> {
        let signed_in = SignedIn::from_request_parts(parts, admin).await?;
        if let Some(pending) = admin.pending(&signed_in.user) {
            return Err(ApiError::forbidden(pending.message()).with_code(pending.code()));
        }
        Ok(Self(signed_in))
    }
}

/// The account behind a session, as it is now, for long-lived streams: `None` once the session has ended
/// (signed out, idle, too old), the account is disabled, or something became pending.
pub(crate) async fn still_signed_in(admin: &Admin, id_hash: Hash) -> ApiResult<Option<UserRecord>> {
    let Some(session) = admin.store().session(id_hash).await? else {
        return Ok(None);
    };
    let now = admin.now();
    if session.stage != SessionStage::Full
        || session.expires_at <= now
        || now.duration_since(session.last_seen_at) >= IDLE
    {
        admin.store().delete_session(id_hash).await?;
        return Ok(None);
    }
    let user = match admin.store().user(session.user).await {
        Ok(user) => user,
        Err(StoreError::NotFound(_)) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if user.disabled || admin.pending(&user).is_some() {
        return Ok(None);
    }
    if now.duration_since(session.last_seen_at) >= TOUCH_AFTER {
        admin.store().touch_session(id_hash, now).await?;
    }
    Ok(Some(user))
}

/// Sensitive actions (user management) need the password re-entered in the last [`SUDO`]. Checked after
/// the permission, so users without it are told that first.
pub(crate) fn require_sudo(admin: &Admin, me: &SignedIn) -> ApiResult<()> {
    let now = admin.now();
    if me.session.sudo_until.is_some_and(|until| until > now) {
        Ok(())
    } else {
        Err(ApiError::forbidden(
            "confirm your password first (POST /admin/api/sudo); it then holds for 10 minutes",
        )
        .with_code("sudo_required"))
    }
}

/// A session between the password and the TOTP code.
pub struct AwaitingTotp {
    pub session: SessionRecord,
    pub client: Client,
}

impl FromRequestParts<Arc<Admin>> for AwaitingTotp {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, admin: &Arc<Admin>) -> ApiResult<Self> {
        let session = from_cookie(admin, &parts.headers)
            .await?
            .ok_or_else(signed_out)?;
        if session.stage != SessionStage::AwaitingTotp {
            return Err(ApiError::conflict("no TOTP code is due: you are signed in"));
        }
        check_csrf(parts, &session)?;
        Ok(Self {
            session,
            client: Client::from_parts(parts),
        })
    }
}

/// Whatever session the request has, if any (signing out). The CSRF token is checked when there is one.
pub struct AnySession {
    pub session: Option<SessionRecord>,
    pub client: Client,
}

impl FromRequestParts<Arc<Admin>> for AnySession {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, admin: &Arc<Admin>) -> ApiResult<Self> {
        let session = from_cookie(admin, &parts.headers).await?;
        if let Some(session) = &session {
            check_csrf(parts, session)?;
        }
        Ok(Self {
            session,
            client: Client::from_parts(parts),
        })
    }
}

/// Whether a request that changes something comes from the admin site: its `Origin` must name the host
/// it was sent to (or a configured extra origin). Without `Origin`, `Sec-Fetch-Site` decides; without
/// either it is not a browser, and the CSRF token alone protects the session.
pub(crate) fn origin_allowed(
    headers: &HeaderMap,
    authority: Option<&str>,
    extra: &[String],
) -> bool {
    if let Some(origin) = headers.get(header::ORIGIN) {
        let Ok(origin) = origin.to_str() else {
            return false;
        };
        if extra.iter().any(|o| o.eq_ignore_ascii_case(origin)) {
            return true;
        }
        let Some((scheme, origin_host)) = origin.split_once("://") else {
            return false;
        };
        let host = headers
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .or(authority);
        return matches!(scheme, "http" | "https")
            && host.is_some_and(|h| h.eq_ignore_ascii_case(origin_host));
    }
    match headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        Some(site) => site == "same-origin" || site == "none",
        None => true,
    }
}

pub(crate) async fn check_origin(
    State(admin): State<Arc<Admin>>,
    request: Request,
    next: Next,
) -> Response {
    let authority = request.uri().authority().map(|a| a.as_str().to_owned());
    if !request.method().is_safe()
        && !origin_allowed(
            request.headers(),
            authority.as_deref(),
            &admin.config().extra_origins,
        )
    {
        return ApiError::forbidden("cross-site request refused")
            .with_code("cross_site")
            .into_response();
    }
    next.run(request).await
}

pub(crate) async fn security_headers(
    State(admin): State<Arc<Admin>>,
    request: Request,
    next: Next,
) -> Response {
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
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        "cross-origin-opener-policy",
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("same-origin"),
    );
    headers
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    if admin.config().hsts {
        headers.insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000"),
        );
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(*name, HeaderValue::from_static(value));
        }
        map
    }

    #[test]
    fn origins() {
        let none: [String; 0] = [];
        let same = headers(&[
            ("host", "admin.test:8443"),
            ("origin", "https://admin.test:8443"),
        ]);
        assert!(origin_allowed(&same, None, &none));
        let other = headers(&[("host", "admin.test:8443"), ("origin", "https://evil.test")]);
        assert!(!origin_allowed(&other, None, &none));
        assert!(origin_allowed(
            &other,
            None,
            &["https://evil.test".to_owned()]
        ));
        let null = headers(&[("host", "admin.test"), ("origin", "null")]);
        assert!(!origin_allowed(&null, None, &none));
        let h2 = headers(&[("origin", "https://admin.test")]);
        assert!(origin_allowed(&h2, Some("admin.test"), &none));
        assert!(!origin_allowed(
            &headers(&[("sec-fetch-site", "cross-site")]),
            None,
            &none
        ));
        assert!(origin_allowed(
            &headers(&[("sec-fetch-site", "same-origin")]),
            None,
            &none
        ));
        assert!(origin_allowed(&HeaderMap::new(), None, &none), "curl");
    }

    #[test]
    fn forwarded_addresses_are_believed_only_from_trusted_proxies() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let trusted: Vec<IpNet> = vec![
            "127.0.0.1/32".parse().unwrap(),
            "10.0.0.0/8".parse().unwrap(),
        ];
        let xff = headers(&[("x-forwarded-for", "203.0.113.5, 198.51.100.9, 10.1.2.3")]);
        assert_eq!(
            client_ip(Some(ip("192.0.2.1")), &xff, &trusted),
            Some(ip("192.0.2.1")),
            "an untrusted peer's header is ignored"
        );
        assert_eq!(
            client_ip(Some(ip("127.0.0.1")), &xff, &trusted),
            Some(ip("198.51.100.9")),
            "the rightmost untrusted hop; the client cannot spoof past it"
        );
        assert_eq!(
            client_ip(Some(ip("127.0.0.1")), &HeaderMap::new(), &trusted),
            Some(ip("127.0.0.1")),
            "no header: the proxy itself"
        );
        let bad = headers(&[("x-forwarded-for", "203.0.113.5, not-an-ip")]);
        assert_eq!(
            client_ip(Some(ip("127.0.0.1")), &bad, &trusted),
            Some(ip("127.0.0.1"))
        );
        let mapped = ip("::ffff:192.0.2.1");
        assert_eq!(client_ip(Some(mapped), &xff, &[]), Some(ip("192.0.2.1")));
        assert_eq!(client_ip(None, &xff, &trusted), None);
    }

    #[test]
    fn cookie_parsing() {
        let token = "ab".repeat(32);
        let mut map = HeaderMap::new();
        map.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("theme=dark; {COOKIE}={token}; x=y")).unwrap(),
        );
        assert_eq!(cookie_token(&map), Some(token));
        let bad = headers(&[("cookie", "__Host-hd2sm_session=../etc")]);
        assert_eq!(cookie_token(&bad), None);
        assert!(
            set_cookie("00")
                .to_str()
                .unwrap()
                .contains("Secure; HttpOnly; SameSite=Strict")
        );
    }
}
