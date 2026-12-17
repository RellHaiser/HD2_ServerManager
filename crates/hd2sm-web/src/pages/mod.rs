//! The admin site's pages (`docs/02-plan.md` §10): rendered on the server with askama, with htmx for
//! live fragments.
//!
//! Pages only read. Every change a page makes is sent by `assets/admin.js` to the JSON API
//! (`/admin/api`) with the session's CSRF token, so the API's permission checks, CSRF and `Origin` checks
//! and audit log cover the pages too. A page shows only the buttons its user's permissions allow, and
//! applies the same visibility and IP rules as the API (it uses the same functions).
//!
//! Without a session a page redirects to `/admin/login` (or the TOTP step). With something pending it
//! redirects to the account page. htmx fragment requests get `HX-Redirect` instead.
//!
//! The pages need no inline script or style: they work under the strict CSP of
//! [`crate::admin::session`].

mod account;
pub(crate) mod assets;
mod base;
pub(crate) mod config;
pub(crate) mod format;
mod instance;
mod manage;
mod map_list;
mod mods;
mod players;
mod public;
mod servers;

use std::ops::Deref;
use std::sync::Arc;

use askama::Template;
use axum::Router;
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::get;
use hd2sm_core::rbac::{On, Permission};

use crate::admin::session::SignedIn;
use crate::admin::{Admin, Pending};
use crate::error::ApiError;

pub(crate) fn routes() -> Router<Arc<Admin>> {
    Router::new()
        .route("/admin", get(|| async { Redirect::permanent("/admin/") }))
        .route("/admin/", get(servers::dashboard))
        .route("/admin/login", get(account::login))
        .route("/admin/login/totp", get(account::login_totp))
        .route("/admin/setup", get(account::setup))
        .route("/admin/set-password", get(account::set_password))
        .route("/admin/account", get(account::account))
        .route("/admin/account/totp", get(account::totp))
        .route("/admin/servers/{slug}", get(servers::server))
        .route("/admin/servers/{slug}/profiles", get(config::profiles))
        .route("/admin/servers/{slug}/profiles/{id}", get(config::profile))
        .route("/admin/servers/{slug}/settings", get(config::settings))
        .route("/admin/events", get(servers::events_page))
        .route("/admin/f/servers", get(servers::cards_fragment))
        .route("/admin/f/servers/{slug}/live", get(servers::live_fragment))
        .route(
            "/admin/f/servers/{slug}/events",
            get(servers::events_fragment),
        )
        .route("/admin/bans", get(manage::bans))
        .route("/admin/players", get(players::players))
        .route("/admin/users", get(manage::users))
        .route("/admin/audit", get(manage::audit))
        .route("/admin/doctor", get(manage::doctor))
        .route("/admin/settings", get(manage::installation_settings))
        .route("/admin/base-installs", get(base::base_installs))
        .route("/admin/mods", get(mods::mods_page))
        .route("/admin/servers/{slug}/public", get(public::public_page))
        .route(
            "/admin/servers/{slug}/map-list",
            get(map_list::map_list_page),
        )
        .route(
            "/admin/servers/{slug}/instance",
            get(instance::instance_page),
        )
        .route(
            "/admin/f/servers/{slug}/instance/job",
            get(instance::job_fragment),
        )
        .route("/admin/assets/{name}", get(assets::serve))
}

/// Which tabs of a server's pages the user may open.
pub(crate) struct Tabs {
    pub config: bool,
    pub instance: bool,
    pub public: bool,
}

impl Tabs {
    pub(crate) fn of(
        me: &crate::admin::session::SignedIn,
        server: hd2sm_core::model::ServerId,
    ) -> Self {
        let on = On::Server(server);
        Self {
            config: me.can(Permission::ServerConfig, on),
            instance: me.can(Permission::ServerInstance, on),
            public: me.can(Permission::ServerPublic, on),
        }
    }
}

/// A link in the site's navigation.
pub(crate) struct Nav {
    pub href: &'static str,
    pub label: &'static str,
    pub current: bool,
}

/// What every page's layout (`base.html`) needs.
pub(crate) struct PageMeta {
    pub title: String,
    /// Sent with every htmx request (`hx-headers` on `<body>`).
    pub csrf: Option<String>,
    pub user: Option<String>,
    pub nav: Vec<Nav>,
}

impl PageMeta {
    /// A page without a session (sign-in, setup, set-password).
    pub fn public(title: &str) -> Self {
        Self {
            title: title.to_owned(),
            csrf: None,
            user: None,
            nav: Vec::new(),
        }
    }

    pub fn signed_in(me: &SignedIn, title: &str, current: &str) -> Self {
        let mut links = vec![("/admin/", "Servers")];
        if sees_any_server(me) {
            links.push(("/admin/players", "Players"));
        }
        if can_list_bans(me) {
            links.push(("/admin/bans", "Bans"));
        }
        if me.can(Permission::ServerLogs, On::EveryServer) {
            links.push(("/admin/events", "Events"));
        }
        if me.can(Permission::InstallUsers, On::Installation) {
            links.push(("/admin/users", "Users"));
        }
        if me.can(Permission::InstallAudit, On::Installation) {
            links.push(("/admin/audit", "Audit log"));
        }
        if me.can(Permission::InstallBaseInstalls, On::Installation) {
            links.push(("/admin/base-installs", "Base installs"));
        }
        if me.can(Permission::ModsManage, On::Installation) {
            links.push(("/admin/mods", "Mods"));
        }
        if me.can(Permission::InstallSettings, On::Installation) {
            links.push(("/admin/settings", "Settings"));
            links.push(("/admin/doctor", "Doctor"));
        }
        links.push(("/admin/account", "Account"));
        Self {
            title: title.to_owned(),
            csrf: Some(me.session.csrf_token.clone()),
            user: Some(me.user.username.clone()),
            nav: links
                .into_iter()
                .map(|(href, label)| Nav {
                    href,
                    label,
                    current: href == current,
                })
                .collect(),
        }
    }
}

/// Display names of the stored servers.
pub(crate) async fn server_names(
    store: &hd2sm_store::Store,
) -> Result<std::collections::HashMap<hd2sm_core::model::ServerId, String>, hd2sm_store::StoreError>
{
    Ok(store
        .servers()
        .await?
        .into_iter()
        .map(|s| (s.id, s.settings.name))
        .collect())
}

/// Whether the user can see at least one server (all of them, or some).
pub(crate) fn sees_any_server(me: &SignedIn) -> bool {
    match me.visibility() {
        hd2sm_core::rbac::Visibility::All => true,
        hd2sm_core::rbac::Visibility::Only(servers) => !servers.is_empty(),
    }
}

/// Whether the user may list any bans (all of them, or those of a server they manage).
pub(crate) fn can_list_bans(me: &SignedIn) -> bool {
    me.can(Permission::BansView, On::Installation)
        || me.can(Permission::BansGlobalManage, On::Installation)
        || me
            .assignments()
            .iter()
            .any(|a| a.role().has(Permission::BansServerManage))
}

pub(crate) fn render(template: &impl Template) -> Response {
    match template.render() {
        Ok(html) => Html(html).into_response(),
        Err(error) => {
            tracing::error!("rendering a page failed: {error}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Html("<!doctype html><title>Error</title><p>The page could not be shown.</p>"),
            )
                .into_response()
        }
    }
}

#[derive(Template)]
#[template(path = "error.html")]
struct ErrorPage {
    page: PageMeta,
    status: u16,
    message: String,
}

/// An API error as a page (404 for servers the user may not see, 403 for missing permissions).
pub(crate) fn error_page(me: Option<&SignedIn>, error: ApiError) -> Response {
    let title = match error.status {
        StatusCode::NOT_FOUND => "Not found",
        StatusCode::FORBIDDEN => "Not allowed",
        _ => "Error",
    };
    let page = match me {
        Some(me) => PageMeta::signed_in(me, title, ""),
        None => PageMeta::public(title),
    };
    let mut response = render(&ErrorPage {
        page,
        status: error.status.as_u16(),
        message: error.message,
    });
    *response.status_mut() = error.status;
    response
}

/// A redirect, as htmx wants it for fragment requests.
fn redirect(parts: &Parts, to: &'static str) -> Response {
    if parts.headers.contains_key("hx-request") {
        let mut response = StatusCode::OK.into_response();
        response
            .headers_mut()
            .insert("hx-redirect", HeaderValue::from_static(to));
        response
    } else {
        Redirect::to(to).into_response()
    }
}

fn pending_page(pending: Pending) -> &'static str {
    match pending {
        Pending::PasswordChange => "/admin/account",
        Pending::TotpEnrolment => "/admin/account/totp",
    }
}

// The error is the response for a refused request (a redirect or an error page), as extractors reject.
#[allow(clippy::result_large_err)]
async fn signed_in(parts: &mut Parts, admin: &Arc<Admin>) -> Result<SignedIn, Response> {
    match SignedIn::from_request_parts(parts, admin).await {
        Ok(me) => Ok(me),
        Err(error) if error.code == Some("totp_pending") => {
            Err(redirect(parts, "/admin/login/totp"))
        }
        Err(error) if error.status == StatusCode::UNAUTHORIZED => {
            Err(redirect(parts, "/admin/login"))
        }
        Err(error) => Err(error_page(None, error)),
    }
}

/// A signed-in user with nothing pending (every page but the account pages).
pub(crate) struct Viewer(pub SignedIn);

impl Deref for Viewer {
    type Target = SignedIn;
    fn deref(&self) -> &SignedIn {
        &self.0
    }
}

impl FromRequestParts<Arc<Admin>> for Viewer {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, admin: &Arc<Admin>) -> Result<Self, Response> {
        let me = signed_in(parts, admin).await?;
        if let Some(pending) = admin.pending(&me.user) {
            return Err(redirect(parts, pending_page(pending)));
        }
        Ok(Self(me))
    }
}

/// A signed-in user who may still have to change their password or set up TOTP.
pub(crate) struct AccountViewer(pub SignedIn);

impl Deref for AccountViewer {
    type Target = SignedIn;
    fn deref(&self) -> &SignedIn {
        &self.0
    }
}

impl FromRequestParts<Arc<Admin>> for AccountViewer {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, admin: &Arc<Admin>) -> Result<Self, Response> {
        Ok(Self(signed_in(parts, admin).await?))
    }
}
