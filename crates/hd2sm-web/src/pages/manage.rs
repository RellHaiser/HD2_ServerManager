//! The bans page, users and roles, and the audit log. Lists follow the API's rules; the forms post to
//! the API, which checks every permission again.

use std::collections::HashMap;
use std::sync::Arc;

use askama::Template;
use axum::extract::{Query, State};
use axum::response::Response;
use hd2sm_core::bans::{BanScope, BanStatus, Combine, NameMode};
use hd2sm_core::doctor::Status;
use hd2sm_core::model::UserId;
use hd2sm_core::rbac::{On, Permission, Role};
use hd2sm_store::AuditQuery;
use serde::Deserialize;

use super::format::{actor, assignment, detail, when, when_exact};
use super::{PageMeta, Viewer, error_page, render, server_names};
use crate::admin::Admin;
use crate::admin::bans::{BansQuery, visible_bans};
use crate::admin::session::SignedIn;
use crate::error::{ApiError, ApiResult};
use crate::roles::{describe, role_label, role_name, server_slugs};

async fn user_names(admin: &Admin) -> ApiResult<HashMap<UserId, String>> {
    Ok(admin
        .store()
        .users()
        .await?
        .into_iter()
        .map(|u| (u.id, u.username))
        .collect())
}

pub(crate) struct BanRow {
    pub id: i64,
    pub scope: String,
    pub name: String,
    pub ip: String,
    pub ip_hidden: bool,
    pub both: bool,
    pub reason: String,
    pub by: String,
    pub created: String,
    pub ends: String,
    pub status: &'static str,
    pub hits: u32,
    pub last_hit: String,
    pub revocable: bool,
    /// Active, timed, and the user may change it: extend or make permanent.
    pub extendable: bool,
}

#[derive(Template)]
#[template(path = "bans.html")]
struct BansPage {
    page: PageMeta,
    rows: Vec<BanRow>,
    status: String,
    search: String,
    server: String,
    /// Servers the user can see, for the filter: (URL name, name).
    servers: Vec<(String, String)>,
    /// Where the user may ban: ("", "Every server") for global bans, then servers.
    targets: Vec<(String, String)>,
    statuses: [(&'static str, &'static str); 5],
    /// Reasons to pick from (the common ones, then those used most).
    reasons: Vec<String>,
    /// The ban form filled in from a player list (`ban_name`, `ban_ip`, `ban_server`).
    prefill: Prefill,
}

impl BansPage {
    fn status_is(&self, status: &str) -> bool {
        self.status == status
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct Prefill {
    #[serde(default, rename = "ban_name")]
    pub name: String,
    #[serde(default, rename = "ban_ip")]
    pub ip: String,
    #[serde(default, rename = "ban_server")]
    pub server: String,
}

impl Prefill {
    pub fn is_set(&self) -> bool {
        !self.name.is_empty() || !self.ip.is_empty()
    }
}

/// The bans page's address: the list filter and the ban form's pre-fill.
#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct BansPageQuery {
    status: Option<String>,
    search: Option<String>,
    server: Option<String>,
    #[serde(flatten)]
    prefill: Prefill,
}

fn blank_to_none(value: Option<String>) -> Option<String> {
    value.filter(|v| !v.trim().is_empty())
}

pub(crate) async fn bans(
    State(admin): State<Arc<Admin>>,
    me: Viewer,
    Query(query): Query<BansPageQuery>,
) -> Response {
    let prefill = Prefill {
        name: query.prefill.name.trim().to_owned(),
        ip: query.prefill.ip.trim().to_owned(),
        server: query.prefill.server.trim().to_owned(),
    };
    let query = BansQuery {
        status: blank_to_none(query.status),
        search: blank_to_none(query.search),
        server: blank_to_none(query.server),
        limit: Some(200),
    };
    match bans_page(&admin, &me, &query, prefill).await {
        Ok(page) => render(&page),
        Err(error) => error_page(Some(&me), error),
    }
}

/// The common reasons, then the ones used most, without repeats (ignoring case). The used ones come from
/// every server's bans, so only someone who sees all bans gets them (security review A7).
async fn ban_reasons(admin: &Admin, me: &SignedIn) -> ApiResult<Vec<String>> {
    let mut reasons: Vec<String> = hd2sm_core::bans::COMMON_REASONS
        .iter()
        .map(|r| (*r).to_owned())
        .collect();
    if !me.can(Permission::BansView, On::Installation) {
        return Ok(reasons);
    }
    for reason in admin.store().ban_reasons(12).await? {
        if !reasons.iter().any(|r| r.eq_ignore_ascii_case(&reason)) {
            reasons.push(reason);
        }
    }
    Ok(reasons)
}

async fn bans_page(
    admin: &Admin,
    me: &SignedIn,
    query: &BansQuery,
    prefill: Prefill,
) -> ApiResult<BansPage> {
    let bans = visible_bans(admin, me, query).await?;
    let names = user_names(admin).await?;
    let server_names = server_names(admin.store()).await?;
    let visibility = me.visibility();
    let servers: Vec<_> = admin
        .store()
        .servers()
        .await?
        .into_iter()
        .filter(|s| visibility.includes(s.id))
        .collect();
    let mut targets = Vec::new();
    if me.can(Permission::BansGlobalManage, On::Installation) {
        targets.push((String::new(), "Every server (global)".to_owned()));
    }
    for server in &servers {
        if crate::admin::bans::manages(me, server.id) {
            targets.push((server.settings.slug.clone(), server.settings.name.clone()));
        }
    }
    let rows = bans
        .into_iter()
        .map(|b| {
            let ban = &b.view.ban;
            BanRow {
                id: ban.id.0,
                scope: match ban.scope {
                    BanScope::Global => "every server".into(),
                    BanScope::Server(id) => server_names
                        .get(&id)
                        .cloned()
                        .unwrap_or_else(|| format!("server #{}", id.0)),
                },
                name: ban
                    .name
                    .as_ref()
                    .map(|n| match n.mode() {
                        NameMode::Exact => n.value().to_owned(),
                        NameMode::Contains => format!("*{}*", n.value()),
                    })
                    .unwrap_or_default(),
                ip: ban.ip.map(|ip| ip.to_string()).unwrap_or_default(),
                ip_hidden: b.ip_hidden,
                both: ban.combine == Combine::All && ban.name.is_some() && ban.ip.is_some(),
                reason: ban.reason.clone(),
                by: actor(&ban.created_by, &names),
                created: when(ban.created_at),
                ends: match (&ban.revoked, ban.expires_at) {
                    (Some(revoked), _) => format!("revoked {}", when(revoked.at)),
                    (None, Some(at)) => when(at),
                    (None, None) => "never".into(),
                },
                status: match b.view.status {
                    BanStatus::Active => "active",
                    BanStatus::Expired => "expired",
                    BanStatus::Revoked => "revoked",
                },
                hits: b.view.hits,
                last_hit: b.view.last_hit_at.map(when).unwrap_or_default(),
                revocable: b.manageable && b.view.status == BanStatus::Active,
                extendable: b.manageable
                    && b.view.status == BanStatus::Active
                    && ban.expires_at.is_some(),
            }
        })
        .collect();
    Ok(BansPage {
        page: PageMeta::signed_in(me, "Bans", "/admin/bans"),
        rows,
        status: query.status.clone().unwrap_or_else(|| "active".into()),
        search: query.search.clone().unwrap_or_default(),
        server: query.server.clone().unwrap_or_default(),
        servers: servers
            .into_iter()
            .map(|s| (s.settings.slug, s.settings.name))
            .collect(),
        targets,
        statuses: [
            ("active", "active"),
            ("expiring", "ending within a day"),
            ("expired", "expired"),
            ("revoked", "revoked"),
            ("all", "all"),
        ],
        reasons: ban_reasons(admin, me).await?,
        prefill,
    })
}

/// One role checkbox: its value in text form (`server_admin@alpha`).
pub(crate) struct GridCell {
    pub value: String,
}

impl GridCell {
    pub fn checked(&self, values: &[String]) -> bool {
        values.contains(&self.value)
    }
}

/// A row of role checkboxes: every server, or one server. `None` where the role cannot be given.
pub(crate) struct GridRow {
    pub label: String,
    pub cells: Vec<Option<GridCell>>,
}

pub(crate) struct UserRow {
    pub id: i64,
    pub username: String,
    pub state: &'static str,
    pub state_class: &'static str,
    pub totp: bool,
    pub roles: Vec<String>,
    /// The roles in text form, to tick the checkboxes.
    pub values: Vec<String>,
    pub is_me: bool,
    pub disabled: bool,
}

#[derive(Template)]
#[template(path = "users.html")]
struct UsersPage {
    page: PageMeta,
    sudo_active: bool,
    sudo_needs_code: bool,
    users: Vec<UserRow>,
    columns: Vec<&'static str>,
    grid: Vec<GridRow>,
    admin_cell: GridCell,
    no_values: Vec<String>,
}

const GRID_ROLES: [Role; 4] = [
    Role::ServerAdmin,
    Role::ServerOperator,
    Role::Viewer,
    Role::Moderator,
];

pub(crate) async fn users(State(admin): State<Arc<Admin>>, me: Viewer) -> Response {
    match users_page(&admin, &me).await {
        Ok(page) => render(&page),
        Err(error) => error_page(Some(&me), error),
    }
}

async fn users_page(admin: &Admin, me: &SignedIn) -> ApiResult<UsersPage> {
    me.require(Permission::InstallUsers, On::Installation)?;
    let servers = admin.store().servers().await?;
    let slugs = server_slugs(admin.store()).await?;
    let names = server_names(admin.store()).await?;
    let mut grid = vec![GridRow {
        label: "Every server".into(),
        cells: GRID_ROLES
            .iter()
            .map(|r| {
                Some(GridCell {
                    value: format!("{}@all", role_name(*r)),
                })
            })
            .collect(),
    }];
    for server in &servers {
        grid.push(GridRow {
            label: server.settings.name.clone(),
            cells: GRID_ROLES
                .iter()
                .map(|r| {
                    (*r != Role::Moderator).then(|| GridCell {
                        value: format!("{}@{}", role_name(*r), server.settings.slug),
                    })
                })
                .collect(),
        });
    }
    let users = admin
        .store()
        .users()
        .await?
        .into_iter()
        .map(|u| {
            let (state, state_class) = if u.disabled {
                ("disabled", "failed")
            } else if !u.has_password() {
                ("awaiting password", "starting")
            } else {
                ("active", "running")
            };
            UserRow {
                id: u.id.0,
                is_me: u.id == me.user.id,
                state,
                state_class,
                totp: u.totp_enabled,
                roles: u
                    .assignments
                    .iter()
                    .map(|a| assignment(*a, &names))
                    .collect(),
                values: u.assignments.iter().map(|a| describe(*a, &slugs)).collect(),
                disabled: u.disabled,
                username: u.username,
            }
        })
        .collect();
    Ok(UsersPage {
        page: PageMeta::signed_in(me, "Users", "/admin/users"),
        sudo_active: me
            .session
            .sudo_until
            .is_some_and(|until| until > admin.now()),
        sudo_needs_code: me.user.totp_enabled,
        users,
        columns: GRID_ROLES.iter().map(|r| role_label(*r)).collect(),
        grid,
        admin_cell: GridCell {
            value: "installation_admin".into(),
        },
        no_values: Vec::new(),
    })
}

pub(crate) struct CheckRow {
    pub area: String,
    pub name: String,
    pub status: &'static str,
    pub label: &'static str,
    pub detail: String,
    pub fix: String,
}

#[derive(Template)]
#[template(path = "doctor.html")]
struct DoctorPage {
    page: PageMeta,
    checks: Vec<CheckRow>,
    problems: usize,
    warnings: usize,
    available: bool,
}

/// The host checks (`install.settings`).
pub(crate) async fn doctor(State(admin): State<Arc<Admin>>, me: Viewer) -> Response {
    if let Err(error) = me.require(Permission::InstallSettings, On::Installation) {
        return error_page(Some(&me), error);
    }
    let checks = match admin.doctor() {
        Some(doctor) => Some(doctor.run().await),
        None => None,
    };
    let count = |status| {
        checks
            .iter()
            .flatten()
            .filter(|c| c.status == status)
            .count()
    };
    render(&DoctorPage {
        page: PageMeta::signed_in(&me, "Doctor", "/admin/doctor"),
        problems: count(Status::Problem),
        warnings: count(Status::Warning),
        available: checks.is_some(),
        checks: checks
            .unwrap_or_default()
            .into_iter()
            .map(|c| CheckRow {
                status: match c.status {
                    Status::Ok => "running",
                    Status::Warning => "starting",
                    Status::Problem => "failed",
                    Status::Unknown => "",
                },
                label: c.status.label(),
                area: c.area,
                name: c.name,
                detail: c.detail,
                fix: c.fix.unwrap_or_default(),
            })
            .collect(),
    })
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct AuditFilter {
    action: Option<String>,
    before: Option<i64>,
}

pub(crate) struct AuditRow {
    pub at: String,
    pub actor: String,
    pub source: String,
    pub action: String,
    pub target: String,
    pub detail: String,
}

#[derive(Template)]
#[template(path = "audit.html")]
struct AuditPage {
    page: PageMeta,
    rows: Vec<AuditRow>,
    action: String,
    /// The next older page starts before this id.
    older: Option<i64>,
}

const AUDIT_PAGE: usize = 100;

pub(crate) async fn audit(
    State(admin): State<Arc<Admin>>,
    me: Viewer,
    Query(filter): Query<AuditFilter>,
) -> Response {
    let page = async {
        me.require(Permission::InstallAudit, On::Installation)?;
        let action = blank_to_none(filter.action);
        let records = admin
            .store()
            .audit(AuditQuery {
                before_id: filter.before,
                action_prefix: action.clone(),
                user: None,
                limit: AUDIT_PAGE,
            })
            .await?;
        let names = user_names(&admin).await?;
        let older = (records.len() == AUDIT_PAGE)
            .then(|| records.last().map(|r| r.id))
            .flatten();
        Ok::<_, ApiError>(AuditPage {
            page: PageMeta::signed_in(&me, "Audit log", "/admin/audit"),
            rows: records
                .into_iter()
                .map(|r| AuditRow {
                    at: when_exact(r.at),
                    actor: r.actor_name.unwrap_or_else(|| actor(&r.actor, &names)),
                    source: r.source.unwrap_or_default(),
                    action: r.action,
                    target: r.target.unwrap_or_default(),
                    detail: detail(&r.detail),
                })
                .collect(),
            action: action.unwrap_or_default(),
            older,
        })
    };
    match page.await {
        Ok(page) => render(&page),
        Err(error) => error_page(Some(&me), error),
    }
}

#[derive(Template)]
#[template(path = "installation_settings.html")]
struct InstallationSettingsPage {
    page: PageMeta,
    r: hd2sm_core::retention::Retention,
    /// IP addresses' days, empty when kept as long as the rest.
    ips: String,
    /// May forget a player (`players.view_ip` everywhere too).
    can_forget: bool,
    /// The public site's look.
    look: hd2sm_core::branding::SiteBranding,
    /// The four footer link slots (label, address), empty when unused.
    links: Vec<(String, String)>,
    /// The colour fields: (form name, label, value, hd2sm's light-mode value).
    colors: Vec<(&'static str, &'static str, String, &'static str)>,
}

pub(crate) async fn installation_settings(State(admin): State<Arc<Admin>>, me: Viewer) -> Response {
    if let Err(error) = me.require(Permission::InstallSettings, On::Installation) {
        return error_page(Some(&me), error);
    }
    let r = match crate::retention::settings(admin.store()).await {
        Ok(r) => r,
        Err(error) => return error_page(Some(&me), error.into()),
    };
    let look = match crate::branding::site(admin.store()).await {
        Ok(look) => look,
        Err(error) => return error_page(Some(&me), error.into()),
    };
    let mut links: Vec<(String, String)> = look
        .links
        .iter()
        .map(|l| (l.label.clone(), l.url.clone()))
        .collect();
    links.resize(
        hd2sm_core::branding::LINKS_MAX,
        (String::new(), String::new()),
    );
    let value = |c: &Option<hd2sm_core::branding::Color>| {
        c.as_ref()
            .map(|c| c.as_str().to_owned())
            .unwrap_or_default()
    };
    let t = &look.theme;
    let colors = vec![
        (
            "accent",
            "Accent (links, highlights)",
            value(&t.accent),
            "#2f5d8a",
        ),
        (
            "background",
            "Page background",
            value(&t.background),
            "#f6f5f1",
        ),
        (
            "panel",
            "Header, cards and tables",
            value(&t.panel),
            "#ffffff",
        ),
        ("text", "Text", value(&t.text), "#1d1f21"),
        ("muted", "Secondary text", value(&t.muted), "#6a6f75"),
    ];
    render(&InstallationSettingsPage {
        page: PageMeta::signed_in(&me, "Settings", "/admin/settings"),
        ips: r.ips_days.map(|d| d.to_string()).unwrap_or_default(),
        r,
        can_forget: me.can(Permission::PlayersViewIp, On::EveryServer),
        look,
        links,
        colors,
    })
}
