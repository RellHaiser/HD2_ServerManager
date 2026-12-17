//! The admin API (`docs/02-plan.md` §9, §12, §13): JSON under `/admin/api`, used by the admin pages (Phase
//! 2, step 2d) and by scripts. Every route but signing in and the one-time links needs a session; every
//! request that changes something needs the session's CSRF token in `X-CSRF-Token` and must not come from
//! another site; every route checks permissions against the user's role assignments, and servers the
//! user may not see answer 404, exactly like servers that do not exist. Each change is audited.
//!
//! | Method & path | Who |
//! |---|---|
//! | `POST /admin/api/login` `{username, password}` → `{stage: "totp" \| "full", csrf_token}` | anyone (throttled) |
//! | `POST /admin/api/login/totp` `{code}` | after the password |
//! | `POST /admin/api/logout` | signed in |
//! | `GET/POST /admin/api/setup` `{token, username, password}` | first run only, with the setup token |
//! | `GET /admin/api/set-password?token=` · `POST /admin/api/set-password` `{token, password}` | link holder |
//! | `GET /admin/api/me` · `GET /admin/api/me/sessions` · `POST …/me/sessions/sign-out-others` | signed in |
//! | `POST /admin/api/me/password` `{current, new}` | signed in |
//! | `GET /admin/api/me/totp/new` · `POST /admin/api/me/totp` `{secret, code, password}` · `POST …/me/totp/disable` `{password}` | signed in |
//! | `POST /admin/api/sudo` `{password, code}` | signed in; unlocks user management for 10 minutes |
//! | `GET /admin/api/servers` · `GET /admin/api/servers/{slug}` · `…/players` | `server.view` (IPs: `players.view_ip`) |
//! | `POST /admin/api/servers` `{slug, name, port, base}` · `DELETE /admin/api/servers/{slug}?confirm=<slug>` (see `lifecycle`) | `servers.create` · `servers.delete` + sudo |
//! | `POST /admin/api/servers/{slug}/start` · `stop` · `restart` · `next-map` · `restart-round` | `server.control` |
//! | `POST …/restart-when-empty` `{max_wait_minutes}` · `POST …/cancel-restart` (the pending one, or skip the next scheduled one) | `server.control` |
//! | `POST /admin/api/restart-all` `{when_empty_minutes?}` (every server running a game, 30 s apart) | `server.control` on every server |
//! | `GET/POST /admin/api/restart-all/schedules` · `DELETE …/schedules/{index}` (see `restart_all`) | `install.settings` |
//! | `GET …/servers/{slug}/maintenance` · `POST/DELETE …/maintenance/windows` / `{index}` (see `maintenance`) | `server.config` |
//! | `POST …/servers/{slug}/maintenance` `{minutes}` · `DELETE …/maintenance` | `server.control` |
//! | `GET/POST/DELETE /admin/api/maintenance` · `POST /admin/api/maintenance/windows` · `DELETE …/{index}` (every server) | `install.settings` |
//! | `POST …/chat` `{text}` · `POST …/console` `{line}` | `server.chat` · `server.console` |
//! | `POST …/players/{slot}/kick` | `players.kick` |
//! | `GET …/events` · `GET /admin/api/events` | `server.logs` (on every server for the latter) |
//! | `GET /admin/api/bans` · `POST /admin/api/bans` · `POST /admin/api/bans/{id}/revoke` · `…/extend` `{minutes}` · `…/permanent` | `bans.view` / `bans.global.manage` / `bans.server.manage` by scope |
//! | `GET /admin/api/players?search=&server=&before=&limit=` (player history) | `server.view` per server (IPs and IP searches: `players.view_ip`) |
//! | `GET /admin/api/players/aliases?name=` | `players.view_ip`, on the servers where the user has it |
//! | `GET/POST …/servers/{slug}/profiles` · `GET/PUT/DELETE …/profiles/{id}` · `POST …/activate` · `…/duplicate` | `server.config` |
//! | `GET/POST …/servers/{slug}/whitelist` · `DELETE …/whitelist/{id}` (entries; enforcing it and clan mode are profile settings) | `server.config` (entry IPs: `players.view_ip`) |
//! | `GET …/maps` · `GET …/settings` · `PATCH /admin/api/servers/{slug}` · `PUT …/announcements` · `PUT …/watchdog` · `POST/DELETE …/schedules` | `server.config` |
//! | `GET/PUT/DELETE …/servers/{slug}/map-list` (the server's own `mpmaplist.txt`; see `map_list`) | `server.config` |
//! | `GET /admin/api/users[/{id}]` | `install.users` |
//! | `POST /admin/api/users` · `PUT …/{id}/roles` · `POST …/{id}/disable` · `enable` · `link` · `reset-totp` · `sign-out` · `DELETE …/{id}` | `install.users` + sudo |
//! | `GET /admin/api/audit` | `install.audit` |
//! | `GET /admin/api/stream` (server-sent events: metric points, server events) | what the user may see: `server.metrics` per series, `server.logs` per server |
//! | `GET /admin/api/servers/{slug}/metrics?range=1h\|24h\|7d\|90d` · `GET /admin/api/host/metrics?range=` | `server.metrics` (every server for the host) |
//! | `GET /admin/api/doctor` | `install.settings` |
//! | `GET/PUT /admin/api/settings/retention` · `POST /admin/api/players/forget` `{name?, ip?}` (see `retention`) | `install.settings` (forgetting also `players.view_ip` everywhere) |
//! | `GET /admin/api/base-installs` (registering them is `hd2sm base` on the host) | `install.base_installs` |
//! | `GET/PUT …/servers/{slug}/public` (listing, description, self-service, banner and accent; see `public`) | `server.public` |
//! | `GET/PUT /admin/api/settings/branding` (the public site's logo, colours, tagline, footer; see `branding`) | `install.settings` |
//! | `POST /admin/api/branding/images` (an image body) | `install.settings`, or `server.public` on a server |
//! | `GET /admin/branding/{name}` (a stored image) | none |
//! | `GET …/servers/{slug}/instance` · `PUT …/instance/plan` · `POST …/instance/rebuild` · `POST …/instance/verify` · `POST …/instance/cancel` (see `instance`) | `server.instance` |
//! | `GET/POST /admin/api/mods` · `POST …/mods/uploads` (zip body) · `PATCH/DELETE …/mods/{slug}` · `DELETE …/mods/{slug}/versions/{version}` (see `mods`) | `mods.manage` |

pub(crate) mod access;
pub mod account;
pub(crate) mod bans;
mod base;
pub(crate) mod branding;
pub(crate) mod config;
pub(crate) mod instance;
pub(crate) mod lifecycle;
pub(crate) mod maintenance;
pub mod map_list;
pub(crate) mod mods;
mod monitor;
pub mod players;
pub(crate) mod public;
pub(crate) mod restart_all;
pub(crate) mod retention;
pub(crate) mod servers;
pub mod session;
mod users;

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::{delete, get, patch, post, put};
use hd2sm_core::rbac;
use hd2sm_store::{NewAudit, Store, StoreError, UserRecord};
use ipnet::IpNet;
use jiff::Timestamp;
use serde::Serialize;

use crate::auth::LoginThrottle;
use crate::backend::{Backend, Doctor};
use crate::error::{ApiError, ApiResult};
use crate::live::Live;

/// Admin API settings (from `hd2sm.toml`).
#[derive(Debug, Clone)]
pub struct AdminConfig {
    /// Origins accepted on requests that change something, besides the host the request was sent to
    /// (for a reverse proxy that rewrites `Host`).
    pub extra_origins: Vec<String>,
    /// Send `Strict-Transport-Security` (when served over HTTPS).
    pub hsts: bool,
    /// Installation admins must set up TOTP before they can do anything else.
    pub require_totp_for_admins: bool,
    /// The shortest password accepted (`[admin] min_password_length`); never below 8.
    pub min_password_length: usize,
    /// The name authenticator apps show for the account.
    pub totp_issuer: String,
    /// Where `hd2sm run` wrote the first-run setup token; deleted once setup is done.
    pub setup_token_file: Option<PathBuf>,
    /// When not empty, only these addresses may use the admin site.
    pub allow_ips: Vec<IpNet>,
    /// Reverse proxies whose `X-Forwarded-For` is believed.
    pub trusted_proxies: Vec<IpNet>,
    /// The mod library's folder; without one, mod uploads are refused.
    pub mods_dir: Option<PathBuf>,
    /// Where instances are built; with `mods_dir`, the Instance tab can rebuild them.
    pub instances_dir: Option<PathBuf>,
    /// The largest mod upload accepted.
    pub max_upload_bytes: u64,
    /// Where the public site's images are kept; without it, none can be uploaded.
    pub branding_dir: Option<PathBuf>,
}

impl Default for AdminConfig {
    fn default() -> Self {
        Self {
            extra_origins: Vec::new(),
            hsts: false,
            require_totp_for_admins: true,
            min_password_length: crate::auth::PASSWORD_MIN,
            totp_issuer: "hd2sm".into(),
            setup_token_file: None,
            allow_ips: Vec::new(),
            trusted_proxies: Vec::new(),
            mods_dir: None,
            instances_dir: None,
            max_upload_bytes: 1024 * 1024 * 1024,
            branding_dir: None,
        }
    }
}

/// Something a user must do before anything else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Pending {
    PasswordChange,
    TotpEnrolment,
}

impl Pending {
    pub fn code(self) -> &'static str {
        match self {
            Self::PasswordChange => "password_change_required",
            Self::TotpEnrolment => "totp_enrolment_required",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::PasswordChange => "change your password first (POST /admin/api/me/password)",
            Self::TotpEnrolment => {
                "installation admins must set up TOTP first (GET /admin/api/me/totp/new, then POST \
                 /admin/api/me/totp)"
            }
        }
    }
}

/// The admin API's shared state.
pub struct Admin {
    backend: Arc<dyn Backend>,
    config: AdminConfig,
    throttle: LoginThrottle,
    live: Arc<Live>,
    doctor: Option<Arc<dyn Doctor>>,
    mod_library: Option<crate::mods::Library>,
    builder: Option<crate::instances::Builder>,
    jobs: crate::jobs::Jobs,
}

impl Admin {
    pub fn new(backend: Arc<dyn Backend>, config: AdminConfig) -> Arc<Self> {
        Self::with_doctor(backend, config, None)
    }

    pub fn with_doctor(
        backend: Arc<dyn Backend>,
        config: AdminConfig,
        doctor: Option<Arc<dyn Doctor>>,
    ) -> Arc<Self> {
        let mod_library = config.mods_dir.clone().map(crate::mods::Library::new);
        let builder = match (&config.instances_dir, &config.mods_dir) {
            (Some(instances), Some(mods)) => Some(crate::instances::Builder::new(
                instances.clone(),
                mods.clone(),
            )),
            _ => None,
        };
        Arc::new(Self {
            backend,
            config,
            throttle: LoginThrottle::default(),
            live: Arc::new(Live::new()),
            doctor,
            mod_library,
            builder,
            jobs: crate::jobs::Jobs::default(),
        })
    }

    /// The metric series and the event stream's updates (fed by `hd2sm run`).
    pub fn live(&self) -> &Arc<Live> {
        &self.live
    }

    pub(crate) fn doctor(&self) -> Option<&Arc<dyn Doctor>> {
        self.doctor.as_ref()
    }

    /// The mod library, when the installation has one.
    pub fn mod_library(&self) -> Option<&crate::mods::Library> {
        self.mod_library.as_ref()
    }

    /// The instance builder, when the installation has an instances folder and a mod library.
    pub fn builder(&self) -> Option<&crate::instances::Builder> {
        self.builder.as_ref()
    }

    /// Rebuild and verify jobs, by server.
    pub fn jobs(&self) -> &crate::jobs::Jobs {
        &self.jobs
    }

    pub fn backend(&self) -> &dyn Backend {
        &*self.backend
    }

    pub fn store(&self) -> &Store {
        self.backend.store()
    }

    pub fn now(&self) -> Timestamp {
        self.backend.now()
    }

    /// The shortest password accepted, as in force (never below 8).
    pub fn password_min(&self) -> usize {
        crate::auth::password_min(self.config.min_password_length)
    }

    pub fn config(&self) -> &AdminConfig {
        &self.config
    }

    /// Deletes ended sessions and forgets old failed sign-ins. Run it every few minutes.
    pub async fn housekeep(&self) -> Result<usize, StoreError> {
        let now = self.now();
        self.throttle.prune(now);
        let idle_before = now
            .checked_sub(session::IDLE)
            .map_err(|e| StoreError::Invalid(e.to_string()))?;
        self.store().purge_sessions(now, idle_before).await
    }

    /// Writes an audit entry; a failure is logged, not returned (the action has happened).
    pub(crate) async fn audit(&self, entry: NewAudit) {
        if let Err(error) = self.store().append_audit(entry).await {
            tracing::error!("writing the audit log failed: {error}");
        }
    }

    pub(crate) fn totp_required(&self, user: &UserRecord) -> bool {
        self.config.require_totp_for_admins && rbac::is_installation_admin(&user.assignments)
    }

    /// Everything the user must do first, in order.
    pub fn pending_all(&self, user: &UserRecord) -> Vec<Pending> {
        let mut pending = Vec::new();
        if user.must_change_password {
            pending.push(Pending::PasswordChange);
        }
        if !user.totp_enabled && self.totp_required(user) {
            pending.push(Pending::TotpEnrolment);
        }
        pending
    }

    pub fn pending(&self, user: &UserRecord) -> Option<Pending> {
        self.pending_all(user).into_iter().next()
    }

    /// Refuses while any of the keys is locked out.
    pub(crate) fn throttled(&self, keys: &[&str]) -> ApiResult<()> {
        let now = self.now();
        for key in keys {
            self.throttle.check(key, now).map_err(ApiError::too_many)?;
        }
        Ok(())
    }

    pub(crate) fn failed(&self, keys: &[&str]) {
        let now = self.now();
        for key in keys {
            self.throttle.failed(key, now);
        }
    }

    pub(crate) fn succeeded(&self, key: &str) {
        self.throttle.succeeded(key);
    }
}

/// The admin API routes, behind the address check (allow-list, trusted proxies), the `Origin` check and
/// security headers on every response.
pub fn router(admin: Arc<Admin>) -> Router {
    Router::new()
        .route("/admin/api/login", post(account::login))
        .route("/admin/api/login/totp", post(account::login_totp))
        .route("/admin/api/logout", post(account::logout))
        .route(
            "/admin/api/setup",
            get(account::setup_state).post(account::setup),
        )
        .route(
            "/admin/api/set-password",
            get(account::password_link).post(account::set_password),
        )
        .route("/admin/api/me", get(account::me))
        .route("/admin/api/me/password", post(account::change_password))
        .route("/admin/api/me/totp/new", get(account::new_totp))
        .route("/admin/api/me/totp", post(account::enable_totp))
        .route("/admin/api/me/totp/disable", post(account::disable_totp))
        .route("/admin/api/me/sessions", get(account::sessions))
        .route(
            "/admin/api/me/sessions/sign-out-others",
            post(account::sign_out_others),
        )
        .route("/admin/api/sudo", post(account::sudo))
        .route(
            "/admin/api/servers",
            get(servers::list).post(lifecycle::create),
        )
        .route(
            "/admin/api/servers/{slug}",
            get(servers::show)
                .patch(config::update_server)
                .delete(lifecycle::delete),
        )
        .route(
            "/admin/api/servers/{slug}/profiles",
            get(config::profiles).post(config::create_profile),
        )
        .route(
            "/admin/api/servers/{slug}/profiles/{id}",
            get(config::profile)
                .put(config::update_profile)
                .delete(config::delete_profile),
        )
        .route(
            "/admin/api/servers/{slug}/profiles/{id}/activate",
            post(config::activate_profile),
        )
        .route(
            "/admin/api/servers/{slug}/profiles/{id}/duplicate",
            post(config::duplicate_profile),
        )
        .route("/admin/api/servers/{slug}/maps", get(config::maps))
        .route(
            "/admin/api/servers/{slug}/map-list",
            get(map_list::show)
                .put(map_list::save)
                .delete(map_list::reset)
                .layer(DefaultBodyLimit::max(map_list::BODY_MAX)),
        )
        .route(
            "/admin/api/servers/{slug}/whitelist",
            get(access::list).post(access::add),
        )
        .route(
            "/admin/api/servers/{slug}/whitelist/{id}",
            delete(access::remove),
        )
        .route("/admin/api/servers/{slug}/settings", get(config::settings))
        .route(
            "/admin/api/servers/{slug}/announcements",
            put(config::set_announcements),
        )
        .route(
            "/admin/api/servers/{slug}/watchdog",
            put(config::set_watchdog),
        )
        .route(
            "/admin/api/servers/{slug}/schedules",
            post(config::add_schedule),
        )
        .route(
            "/admin/api/servers/{slug}/schedules/{index}",
            delete(config::remove_schedule),
        )
        .route(
            "/admin/api/servers/{slug}/public",
            get(public::show).put(public::update),
        )
        .route("/admin/api/servers/{slug}/instance", get(instance::show))
        .route(
            "/admin/api/servers/{slug}/instance/plan",
            put(instance::set_plan),
        )
        .route(
            "/admin/api/servers/{slug}/instance/rebuild",
            post(instance::rebuild),
        )
        .route(
            "/admin/api/servers/{slug}/instance/verify",
            post(instance::verify),
        )
        .route(
            "/admin/api/servers/{slug}/instance/cancel",
            post(instance::cancel),
        )
        .route("/admin/api/servers/{slug}/start", post(servers::start))
        .route("/admin/api/servers/{slug}/stop", post(servers::stop))
        .route("/admin/api/servers/{slug}/restart", post(servers::restart))
        .route(
            "/admin/api/servers/{slug}/restart-when-empty",
            post(servers::restart_when_empty),
        )
        .route(
            "/admin/api/servers/{slug}/cancel-restart",
            post(servers::cancel_restart),
        )
        .route("/admin/api/restart-all", post(restart_all::restart_all))
        .route(
            "/admin/api/settings/retention",
            get(retention::show).put(retention::set),
        )
        .route("/admin/api/players/forget", post(retention::forget))
        .route(
            "/admin/api/servers/{slug}/maintenance",
            get(maintenance::show)
                .post(maintenance::start)
                .delete(maintenance::end),
        )
        .route(
            "/admin/api/servers/{slug}/maintenance/windows",
            post(maintenance::add_window),
        )
        .route(
            "/admin/api/servers/{slug}/maintenance/windows/{index}",
            delete(maintenance::remove_window),
        )
        .route(
            "/admin/api/maintenance",
            get(maintenance::show_every)
                .post(maintenance::start_every)
                .delete(maintenance::end_every),
        )
        .route(
            "/admin/api/maintenance/windows",
            post(maintenance::add_window_every),
        )
        .route(
            "/admin/api/maintenance/windows/{index}",
            delete(maintenance::remove_window_every),
        )
        .route(
            "/admin/api/restart-all/schedules",
            get(restart_all::schedules).post(restart_all::add_schedule),
        )
        .route(
            "/admin/api/restart-all/schedules/{index}",
            delete(restart_all::remove_schedule),
        )
        .route(
            "/admin/api/servers/{slug}/next-map",
            post(servers::next_map),
        )
        .route(
            "/admin/api/servers/{slug}/restart-round",
            post(servers::restart_round),
        )
        .route("/admin/api/servers/{slug}/chat", post(servers::chat))
        .route("/admin/api/servers/{slug}/console", post(servers::console))
        .route("/admin/api/servers/{slug}/players", get(servers::players))
        .route(
            "/admin/api/servers/{slug}/players/{slot}/kick",
            post(servers::kick),
        )
        .route("/admin/api/servers/{slug}/events", get(servers::events))
        .route("/admin/api/events", get(servers::all_events))
        .route("/admin/api/bans", get(bans::list).post(bans::create))
        .route("/admin/api/bans/{id}/revoke", post(bans::revoke))
        .route("/admin/api/bans/{id}/extend", post(bans::extend))
        .route("/admin/api/bans/{id}/permanent", post(bans::make_permanent))
        .route("/admin/api/players", get(players::list))
        .route("/admin/api/players/aliases", get(players::aliases))
        .route("/admin/api/users", get(users::list).post(users::create))
        .route(
            "/admin/api/users/{id}",
            get(users::show).delete(users::delete),
        )
        .route("/admin/api/users/{id}/roles", put(users::set_roles))
        .route("/admin/api/users/{id}/disable", post(users::disable))
        .route("/admin/api/users/{id}/enable", post(users::enable))
        .route("/admin/api/users/{id}/link", post(users::link))
        .route("/admin/api/users/{id}/reset-totp", post(users::reset_totp))
        .route("/admin/api/users/{id}/sign-out", post(users::sign_out))
        .route("/admin/api/audit", get(users::audit))
        .route("/admin/api/stream", get(monitor::stream))
        .route("/admin/api/host/metrics", get(monitor::host_metrics))
        .route(
            "/admin/api/servers/{slug}/metrics",
            get(monitor::server_metrics),
        )
        .route("/admin/api/doctor", get(monitor::doctor))
        .route(
            "/admin/api/settings/branding",
            get(branding::show).put(branding::set),
        )
        .route(
            "/admin/api/branding/images",
            post(branding::upload).layer(DefaultBodyLimit::disable()),
        )
        .route("/admin/branding/{name}", get(branding::image))
        .route("/admin/api/base-installs", get(base::list))
        .route("/admin/api/mods", get(mods::list).post(mods::add))
        .route(
            "/admin/api/mods/uploads",
            post(mods::upload).layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/admin/api/mods/{slug}",
            patch(mods::update).delete(mods::remove),
        )
        .route(
            "/admin/api/mods/{slug}/versions/{version}",
            delete(mods::remove_version),
        )
        .merge(crate::pages::routes())
        .layer(DefaultBodyLimit::max(64 * 1024))
        .layer(middleware::from_fn_with_state(
            admin.clone(),
            session::check_origin,
        ))
        .layer(middleware::from_fn_with_state(
            admin.clone(),
            session::check_client,
        ))
        .layer(middleware::from_fn_with_state(
            admin.clone(),
            session::security_headers,
        ))
        .with_state(admin)
}
