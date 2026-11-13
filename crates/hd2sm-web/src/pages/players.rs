//! The player history page: visits on the servers the user can see, searchable by name or IP, with the
//! names and IPs linked to a name. It uses the API's functions, so it follows the same rules (IPs only
//! with `players.view_ip`, IP searches only where the user sees IPs).

use std::sync::Arc;

use askama::Template;
use axum::extract::{Query, State};
use axum::response::Response;
use hd2sm_core::rbac::{On, Permission};
use hd2sm_store::VisitEnd;
use jiff::Timestamp;
use serde::Deserialize;

use super::format::{ban_link, duration, link, when};
use super::{PageMeta, Viewer, error_page, render};
use crate::admin::Admin;
use crate::admin::bans::manages;
use crate::admin::players::{PlayersQuery, VisitView, visible_aliases, visible_visits};
use crate::admin::session::SignedIn;
use crate::error::ApiResult;

/// Visits per page.
const PAGE: usize = 100;

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct PlayersPageQuery {
    #[serde(default)]
    search: String,
    #[serde(default)]
    server: String,
    before: Option<i64>,
    /// Show the names and IPs linked to this name.
    #[serde(default)]
    aliases: String,
}

pub(crate) struct VisitRow {
    pub name: String,
    /// The visits of this name.
    pub name_link: String,
    /// The names and IPs linked to this name, when the user may see IPs on the server.
    pub aliases_link: Option<String>,
    pub ip: String,
    pub ip_hidden: bool,
    pub server: String,
    pub server_link: String,
    pub slot: String,
    pub joined: String,
    pub length: String,
    pub on_now: bool,
    pub ended: String,
    pub ban: Option<String>,
}

pub(crate) struct AliasRow {
    pub name: String,
    pub name_link: String,
    pub ip: String,
    pub ip_link: String,
    pub visits: u32,
    pub last_seen: String,
    pub ban: Option<String>,
}

#[derive(Template)]
#[template(path = "players.html")]
struct PlayersPage {
    page: PageMeta,
    rows: Vec<VisitRow>,
    search: String,
    server: String,
    /// Servers the user can see, for the filter: (URL name, name).
    servers: Vec<(String, String)>,
    /// The user may see IPs on at least one server.
    show_ips: bool,
    older: Option<String>,
    /// The name whose aliases are shown (empty: none).
    aliases_for: String,
    aliases: Vec<AliasRow>,
    keep_days: i64,
}

fn ended(visit: &VisitView) -> String {
    match visit.ended {
        None => "on now".into(),
        Some(VisitEnd::Left) => "left".into(),
        Some(VisitEnd::Kicked) => match (visit.kick_rule, visit.kicked_ban) {
            (_, Some(ban)) => format!("kicked (ban #{})", ban.0),
            (Some(rule), None) => format!("kicked ({})", rule.label()),
            (None, None) => "kicked".into(),
        },
        Some(VisitEnd::ServerStopped) => "server stopped".into(),
        Some(VisitEnd::Unknown) => "unknown (hd2sm restarted)".into(),
    }
}

/// Servers (URL names) where the user may ban, and where they see IPs.
struct Allowed {
    ban: Vec<String>,
    ips: Vec<String>,
}

fn visit_row(visit: VisitView, allowed: &Allowed, now: Timestamp) -> VisitRow {
    let ip = visit.ip.map(|ip| ip.to_string()).unwrap_or_default();
    let end = visit.left_at.unwrap_or(now);
    VisitRow {
        name_link: link("/admin/players", &[("search", &visit.name)]),
        aliases_link: allowed
            .ips
            .contains(&visit.server)
            .then(|| link("/admin/players", &[("aliases", &visit.name)])),
        ip_hidden: visit.ip_hidden,
        server_link: format!("/admin/servers/{}", visit.server),
        slot: visit.slot.map(|s| s.to_string()).unwrap_or_default(),
        joined: when(visit.joined_at),
        length: duration(end.duration_since(visit.joined_at)),
        on_now: visit.ended.is_none(),
        ended: ended(&visit),
        ban: allowed
            .ban
            .contains(&visit.server)
            .then(|| ban_link(&visit.name, &ip, &visit.server)),
        name: visit.name,
        ip,
        server: visit.server_name,
    }
}

pub(crate) async fn players(
    State(admin): State<Arc<Admin>>,
    me: Viewer,
    Query(query): Query<PlayersPageQuery>,
) -> Response {
    match players_page(&admin, &me, query).await {
        Ok(page) => render(&page),
        Err(error) => error_page(Some(&me), error),
    }
}

async fn players_page(
    admin: &Admin,
    me: &SignedIn,
    query: PlayersPageQuery,
) -> ApiResult<PlayersPage> {
    let now = admin.now();
    let visibility = me.visibility();
    let servers: Vec<_> = admin
        .store()
        .servers()
        .await?
        .into_iter()
        .filter(|s| visibility.includes(s.id))
        .collect();
    let slugs = |keep: &dyn Fn(hd2sm_core::model::ServerId) -> bool| -> Vec<String> {
        servers
            .iter()
            .filter(|s| keep(s.id))
            .map(|s| s.settings.slug.clone())
            .collect()
    };
    let allowed = Allowed {
        ban: slugs(&|id| manages(me, id)),
        ips: slugs(&|id| me.can(Permission::PlayersViewIp, On::Server(id))),
    };
    let show_ips = !allowed.ips.is_empty();
    let can_ban_anywhere =
        !allowed.ban.is_empty() || me.can(Permission::BansGlobalManage, On::Installation);

    let aliases_for = query.aliases.trim().to_owned();
    let aliases = if aliases_for.is_empty() {
        Vec::new()
    } else {
        visible_aliases(admin, me, &aliases_for)
            .await?
            .into_iter()
            .map(|alias| {
                let ip = alias.ip.to_string();
                AliasRow {
                    name_link: link("/admin/players", &[("search", &alias.name)]),
                    ip_link: link("/admin/players", &[("search", &ip)]),
                    visits: alias.visits,
                    last_seen: when(alias.last_seen),
                    ban: can_ban_anywhere.then(|| ban_link(&alias.name, &ip, "")),
                    name: alias.name,
                    ip,
                }
            })
            .collect()
    };

    let search = query.search.trim().to_owned();
    let visits = visible_visits(
        admin,
        me,
        &PlayersQuery {
            search: (!search.is_empty()).then(|| search.clone()),
            server: (!query.server.is_empty()).then(|| query.server.clone()),
            before: query.before,
            limit: Some(PAGE),
        },
    )
    .await?;
    let older = (visits.len() == PAGE).then(|| {
        let before = visits.last().map(|v| v.id.to_string()).unwrap_or_default();
        link(
            "/admin/players",
            &[
                ("search", &search),
                ("server", &query.server),
                ("before", &before),
            ],
        )
    });
    let rows = visits
        .into_iter()
        .map(|visit| visit_row(visit, &allowed, now))
        .collect();
    Ok(PlayersPage {
        page: PageMeta::signed_in(me, "Players", "/admin/players"),
        rows,
        search,
        server: query.server,
        servers: servers
            .into_iter()
            .map(|s| (s.settings.slug, s.settings.name))
            .collect(),
        show_ips,
        older,
        aliases_for,
        aliases,
        keep_days: crate::retention::settings(admin.store())
            .await
            .map(|r| i64::from(r.visits_days))
            .unwrap_or_default(),
    })
}
