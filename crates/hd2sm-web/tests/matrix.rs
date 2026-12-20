//! Route × role: every admin API route, called by every built-in role at its typical scope, must allow
//! exactly what the route's documented permission allows (`docs/02-plan.md` §9, §13). A server the user
//! may not see must answer 404, a missing permission 403, and a refused request must change nothing.
//!
//! The table below is the specification under test: each route with the permission and target it needs.
//! The expected outcome comes from `hd2sm-core::rbac` (itself unit-tested); the test checks that each
//! route really enforces what the table says.

mod common;

use common::{Rig, Session};
use hd2sm_core::bans::BanScope;
use hd2sm_core::model::UserId;
use hd2sm_core::rbac::{self, Assignment, On, Permission as P, Role, Scope};
use serde_json::{Value, json};

const MAP_LIST: &str = r#"<MAP_LIST><GAMESTYLE type="hd2multiplayer"><MAP name="Alps3" dir="Alps3_mp"></MAP></GAMESTYLE></MAP_LIST>"#;

#[derive(Debug, Clone, Copy)]
enum Target {
    Installation,
    EveryServer,
    Alpha,
    Bravo,
}

#[derive(Debug, Clone, Copy)]
enum Needs {
    /// Any signed-in user.
    Anyone,
    Perm(P, Target),
    /// Listing all bans: `bans.view`, or managing bans of some server.
    BanList,
    /// One server's bans: visible, and `bans.view` / managing its bans.
    ServerBanList(Target),
    /// Creating or revoking a server's ban: visible, and `bans.server.manage` on it or
    /// `bans.global.manage`.
    ServerBanManage(Target),
    /// Searching player history by IP, or aliases: `players.view_ip` on some server the user can see.
    ViewIpSomewhere,
    /// Forgetting a player: `install.settings` and `players.view_ip` on every server.
    SettingsAndViewIpEverywhere,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Outcome {
    Allowed,
    Forbidden,
    Hidden,
}

struct Case {
    method: &'static str,
    path: String,
    body: Option<Value>,
    needs: Needs,
}

fn case(method: &'static str, path: impl Into<String>, body: Option<Value>, needs: Needs) -> Case {
    Case {
        method,
        path: path.into(),
        body,
        needs,
    }
}

fn assign(role: Role, scope: Scope) -> Assignment {
    Assignment::new(role, scope).unwrap()
}

struct World {
    rig: Rig,
    /// Holds the instances folder the rebuild and check jobs use (they fail: the game is not on disk).
    _dir: hd2sm_win::testing::Scratch,
    personas: Vec<(&'static str, Vec<Assignment>, Session)>,
    victim: UserId,
    global_ban: i64,
    alpha_ban: i64,
    bravo_ban: i64,
    /// Timed bans (7 days): global, alpha, bravo.
    timed_bans: (i64, i64, i64),
    /// A whitelist entry of alpha and of bravo.
    whitelist: (i64, i64),
    /// (active, spare) profiles of alpha and bravo.
    alpha_profiles: (i64, i64),
    bravo_profiles: (i64, i64),
}

/// The same installation every time (so ids match): servers alpha and bravo, one user per role, a victim
/// for user management (viewer on bravo), and a global, an alpha and a bravo ban.
async fn world() -> World {
    let dir = hd2sm_win::testing::scratch();
    let rig = Rig::new(hd2sm_web::admin::AdminConfig {
        require_totp_for_admins: false,
        // Never created: removing a version whose folder is missing only forgets it.
        mods_dir: Some(dir.path().join("mods")),
        instances_dir: Some(dir.path().join("instances")),
        ..Default::default()
    })
    .await;
    let base = rig
        .store()
        .add_base_install(
            "Vanilla".into(),
            dir.path().join("base"),
            vec![],
            vec![hd2sm_core::instance::FileEntry {
                path: "HD2DS_SabreSquadron.exe".into(),
                size: 1,
                sha256: "00".repeat(32),
            }],
            false,
            rig.now(),
        )
        .await
        .unwrap();
    // Both servers have a map list of their own, and just enough on disk to change it or go back.
    std::fs::create_dir_all(dir.path().join("base")).unwrap();
    std::fs::write(dir.path().join("base").join("mpmaplist.txt"), MAP_LIST).unwrap();
    for (server, slug) in [(rig.alpha, "alpha"), (rig.bravo, "bravo")] {
        let instance = dir.path().join("instances").join(slug);
        std::fs::create_dir_all(instance.join("game")).unwrap();
        let manifest = json!({
            "format": hd2sm_core::instance::MANIFEST_FORMAT,
            "server": slug,
            "base": {
                "id": base.id, "name": "Vanilla", "path": dir.path().join("base"),
                "scanned_at": rig.now()
            },
            "built_at": rig.now(),
            "files": []
        });
        std::fs::write(instance.join("instance.json"), manifest.to_string()).unwrap();
        let own = hd2sm_store::ServerMapList {
            text: MAP_LIST.replace("Alps3", "Brest"),
            stands_for: None,
            updated_by: "test".into(),
            updated_at: rig.now(),
        };
        rig.store().set_map_list(server, Some(own)).await.unwrap();
        rig.store()
            .set_instance_plan(server, base.id, vec![], rig.now())
            .await
            .unwrap();
        rig.store()
            .save_instance(
                server,
                hd2sm_store::NewInstance {
                    base_id: base.id,
                    mods: vec![],
                    path: dir.path().join("instances").join(slug),
                    game_dir: dir.path().join("instances").join(slug).join("game"),
                    files: 1,
                    bytes: 1,
                    linked: 1,
                    symlinked: 0,
                    conflicts: 0,
                    replaced_base: 0,
                },
                rig.now(),
            )
            .await
            .unwrap();
    }
    rig.store()
        .add_mod_version(
            "cmp".into(),
            Some(hd2sm_core::mods::ModInfo {
                name: "Combined Mod Pack".into(),
                description: String::new(),
                author: String::new(),
                homepage: None,
            }),
            hd2sm_store::NewModVersion {
                version: "1.0".into(),
                notes: String::new(),
                executable: vec![],
                client: hd2sm_core::mods::ClientPackage::None,
                added_by: "test".into(),
                files: vec![hd2sm_core::instance::FileEntry {
                    path: "maps/a.dta".into(),
                    size: 1,
                    sha256: "00".repeat(32),
                }],
            },
            rig.now(),
        )
        .await
        .unwrap();
    let alpha = Scope::Server(rig.alpha);
    let roles: [(&'static str, Vec<Assignment>); 7] = [
        ("installation admin", vec![Assignment::installation_admin()]),
        (
            "server admin on alpha",
            vec![assign(Role::ServerAdmin, alpha)],
        ),
        (
            "operator on alpha",
            vec![assign(Role::ServerOperator, alpha)],
        ),
        (
            "moderator",
            vec![assign(Role::Moderator, Scope::AllServers)],
        ),
        ("viewer on alpha", vec![assign(Role::Viewer, alpha)]),
        (
            "viewer everywhere",
            vec![assign(Role::Viewer, Scope::AllServers)],
        ),
        ("no roles", vec![]),
    ];
    let mut personas = Vec::new();
    for (i, (name, assignments)) in roles.into_iter().enumerate() {
        let id = rig.user(&format!("user{i}"), assignments.clone()).await;
        personas.push((name, assignments, rig.session(id, true).await));
    }
    let victim = rig
        .user(
            "victim",
            vec![assign(Role::Viewer, Scope::Server(rig.bravo))],
        )
        .await;
    let global_ban = rig.ban(BanScope::Global).await.id.0;
    let alpha_ban = rig.ban(BanScope::Server(rig.alpha)).await.id.0;
    let bravo_ban = rig.ban(BanScope::Server(rig.bravo)).await.id.0;
    let mut whitelist = Vec::new();
    for server in [rig.alpha, rig.bravo] {
        let draft = hd2sm_core::access::WhitelistDraft {
            name: Some(
                hd2sm_core::bans::NameMatcher::new(hd2sm_core::bans::NameMode::Exact, "Member")
                    .unwrap(),
            ),
            ip: None,
            note: String::new(),
        };
        whitelist.push(
            rig.store()
                .add_whitelist_entry(server, draft, hd2sm_core::model::Actor::System, rig.now())
                .await
                .unwrap()
                .id,
        );
    }
    let timed_bans = (
        rig.timed_ban(BanScope::Global).await.id.0,
        rig.timed_ban(BanScope::Server(rig.alpha)).await.id.0,
        rig.timed_ban(BanScope::Server(rig.bravo)).await.id.0,
    );
    let mut profiles = Vec::new();
    for server in [rig.alpha, rig.bravo] {
        profiles.push((
            rig.add_profile(server, "Main").await,
            rig.add_profile(server, "Spare").await,
        ));
        rig.add_schedule(server).await;
        // So calling off a restart has something to call off.
        let at = rig.now() + jiff::SignedDuration::from_hours(3);
        rig.fake
            .with_snapshot(server, |s| s.next_restart = Some(at));
        rig.store()
            .set_server_maintenance(
                server,
                hd2sm_core::schedule::Maintenance {
                    windows: vec![hd2sm_core::schedule::MaintenanceWindow {
                        days: hd2sm_core::schedule::Weekdays::EVERY_DAY,
                        start: jiff::civil::time(3, 0, 0, 0),
                        minutes: 60,
                    }],
                    until: None,
                },
                rig.now(),
            )
            .await
            .unwrap();
    }
    rig.store()
        .set_global_maintenance(hd2sm_core::schedule::Maintenance {
            windows: vec![hd2sm_core::schedule::MaintenanceWindow {
                days: hd2sm_core::schedule::Weekdays::EVERY_DAY,
                start: jiff::civil::time(3, 0, 0, 0),
                minutes: 60,
            }],
            until: None,
        })
        .await
        .unwrap();
    rig.store()
        .set_setting(
            "restart_all",
            &json!({ "schedules": [{
                "rule": { "kind": "daily", "at": "04:00", "days": ["monday"] },
                "wait_for_empty_minutes": null,
                "announce": true
            }] }),
        )
        .await
        .unwrap();
    World {
        _dir: dir,
        alpha_profiles: profiles[0],
        bravo_profiles: profiles[1],
        rig,
        personas,
        victim,
        global_ban,
        alpha_ban,
        bravo_ban,
        timed_bans,
        whitelist: (whitelist[0], whitelist[1]),
    }
}

fn cases(w: &World) -> Vec<Case> {
    use Needs::*;
    use Target::*;
    let victim = w.victim.0;
    let viewer_everywhere = json!([{ "role": "viewer", "scope": { "kind": "all_servers" } }]);
    let mut cases = vec![
        case("GET", "/admin/api/me", None, Anyone),
        case("GET", "/admin/api/me/sessions", None, Anyone),
        case("GET", "/admin/api/servers", None, Anyone),
        case(
            "GET",
            "/admin/api/events",
            None,
            Perm(P::ServerLogs, EveryServer),
        ),
        case("GET", "/admin/api/bans", None, BanList),
        case("GET", "/admin/api/players", None, Anyone),
        case(
            "GET",
            "/admin/api/players?search=198.51.100.7",
            None,
            ViewIpSomewhere,
        ),
        case(
            "GET",
            "/admin/api/players/aliases?name=Player1",
            None,
            ViewIpSomewhere,
        ),
        case(
            "POST",
            "/admin/api/bans",
            Some(json!({ "ip": "203.0.113.9", "reason": "Testing" })),
            Perm(P::BansGlobalManage, Installation),
        ),
        case(
            "POST",
            format!("/admin/api/bans/{}/revoke", w.global_ban),
            Some(json!({ "reason": "Lifted" })),
            Perm(P::BansGlobalManage, Installation),
        ),
        case(
            "POST",
            format!("/admin/api/bans/{}/extend", w.timed_bans.0),
            Some(json!({ "minutes": 60 })),
            Perm(P::BansGlobalManage, Installation),
        ),
        case(
            "POST",
            format!("/admin/api/bans/{}/permanent", w.timed_bans.0),
            None,
            Perm(P::BansGlobalManage, Installation),
        ),
        case("GET", "/admin/api/bans?status=expiring", None, BanList),
        case(
            "GET",
            "/admin/api/users",
            None,
            Perm(P::InstallUsers, Installation),
        ),
        case(
            "GET",
            format!("/admin/api/users/{victim}"),
            None,
            Perm(P::InstallUsers, Installation),
        ),
        case(
            "POST",
            "/admin/api/users",
            Some(json!({ "username": "newbie", "roles": viewer_everywhere })),
            Perm(P::InstallUsers, Installation),
        ),
        case(
            "PUT",
            format!("/admin/api/users/{victim}/roles"),
            Some(json!({ "roles": viewer_everywhere })),
            Perm(P::InstallUsers, Installation),
        ),
        case(
            "DELETE",
            format!("/admin/api/users/{victim}"),
            None,
            Perm(P::InstallUsers, Installation),
        ),
        case(
            "GET",
            "/admin/api/audit",
            None,
            Perm(P::InstallAudit, Installation),
        ),
        case(
            "GET",
            "/admin/api/host/metrics?range=1h",
            None,
            Perm(P::ServerMetrics, EveryServer),
        ),
        case(
            "GET",
            "/admin/api/doctor",
            None,
            Perm(P::InstallSettings, Installation),
        ),
        case(
            "POST",
            "/admin/api/restart-all",
            Some(json!({})),
            Perm(P::ServerControl, EveryServer),
        ),
        case(
            "GET",
            "/admin/api/maintenance",
            None,
            Perm(P::InstallSettings, Installation),
        ),
        case(
            "GET",
            "/admin/api/settings/retention",
            None,
            Perm(P::InstallSettings, Installation),
        ),
        case(
            "PUT",
            "/admin/api/settings/retention",
            Some(json!({ "visits_days": 60 })),
            Perm(P::InstallSettings, Installation),
        ),
        case(
            "POST",
            "/admin/api/players/forget",
            Some(json!({ "name": "Nobody" })),
            SettingsAndViewIpEverywhere,
        ),
        // Deleting a server is checked in tests/lifecycle.rs (it has to be stopped).
        case(
            "POST",
            "/admin/api/servers",
            Some(json!({ "slug": "charlie", "name": "Charlie", "port": 29011, "base": "Vanilla" })),
            Perm(P::ServersCreate, Installation),
        ),
        case(
            "POST",
            "/admin/api/maintenance",
            Some(json!({ "minutes": 30 })),
            Perm(P::InstallSettings, Installation),
        ),
        case(
            "DELETE",
            "/admin/api/maintenance",
            None,
            Perm(P::InstallSettings, Installation),
        ),
        case(
            "POST",
            "/admin/api/maintenance/windows",
            Some(json!({ "days": ["sunday"], "start": "02:00", "minutes": 90 })),
            Perm(P::InstallSettings, Installation),
        ),
        case(
            "DELETE",
            "/admin/api/maintenance/windows/0",
            None,
            Perm(P::InstallSettings, Installation),
        ),
        case(
            "GET",
            "/admin/api/restart-all/schedules",
            None,
            Perm(P::InstallSettings, Installation),
        ),
        case(
            "POST",
            "/admin/api/restart-all/schedules",
            Some(json!({ "kind": "every", "hours": 12 })),
            Perm(P::InstallSettings, Installation),
        ),
        case(
            "DELETE",
            "/admin/api/restart-all/schedules/0",
            None,
            Perm(P::InstallSettings, Installation),
        ),
        case(
            "GET",
            "/admin/api/base-installs",
            None,
            Perm(P::InstallBaseInstalls, Installation),
        ),
        // Uploading and adding mods are checked in tests/mods.rs (they need a real zip).
        case(
            "GET",
            "/admin/api/mods",
            None,
            Perm(P::ModsManage, Installation),
        ),
        case(
            "PATCH",
            "/admin/api/mods/cmp",
            Some(json!({ "name": "CMP" })),
            Perm(P::ModsManage, Installation),
        ),
        case(
            "DELETE",
            "/admin/api/mods/cmp/versions/1.0",
            None,
            Perm(P::ModsManage, Installation),
        ),
        case(
            "DELETE",
            "/admin/api/mods/cmp",
            None,
            Perm(P::ModsManage, Installation),
        ),
    ];
    for action in ["disable", "enable", "link", "reset-totp", "sign-out"] {
        cases.push(case(
            "POST",
            format!("/admin/api/users/{victim}/{action}"),
            None,
            Perm(P::InstallUsers, Installation),
        ));
    }
    for (slug, target, ban, timed, entry, (main, spare)) in [
        (
            "alpha",
            Alpha,
            w.alpha_ban,
            w.timed_bans.1,
            w.whitelist.0,
            w.alpha_profiles,
        ),
        (
            "bravo",
            Bravo,
            w.bravo_ban,
            w.timed_bans.2,
            w.whitelist.1,
            w.bravo_profiles,
        ),
    ] {
        let server = format!("/admin/api/servers/{slug}");
        let config =
            |method, path: String, body| case(method, path, body, Perm(P::ServerConfig, target));
        let profiles = format!("{server}/profiles");
        cases.extend([
            config("GET", profiles.clone(), None),
            config(
                "POST",
                profiles.clone(),
                Some(json!({ "name": "Created", "rotation": ["Alps3"] })),
            ),
            config("GET", format!("{profiles}/{main}"), None),
            config(
                "PUT",
                format!("{profiles}/{main}"),
                Some(json!({ "max_clients": 12, "password": "letmein1" })),
            ),
            config("POST", format!("{profiles}/{spare}/activate"), None),
            config(
                "POST",
                format!("{profiles}/{main}/duplicate"),
                Some(json!({})),
            ),
            config("DELETE", format!("{profiles}/{spare}"), None),
            config("GET", format!("{server}/maps"), None),
            config("GET", format!("{server}/map-list"), None),
            config(
                "PUT",
                format!("{server}/map-list"),
                Some(json!({ "text": MAP_LIST.replace("Alps3", "Desert1") })),
            ),
            config("DELETE", format!("{server}/map-list"), None),
            config("GET", format!("{server}/whitelist"), None),
            config(
                "POST",
                format!("{server}/whitelist"),
                Some(json!({ "name": "Friend", "note": "test" })),
            ),
            config("DELETE", format!("{server}/whitelist/{entry}"), None),
            case(
                "GET",
                format!("{server}/metrics?range=24h"),
                None,
                Perm(P::ServerMetrics, target),
            ),
            config("GET", format!("{server}/settings"), None),
            config(
                "PATCH",
                server.clone(),
                Some(json!({ "name": "Renamed", "appeal_hint": "discord.example" })),
            ),
            config(
                "PUT",
                format!("{server}/announcements"),
                Some(json!({ "mode": "rotate", "interval_seconds": 300, "messages": ["Welcome"] })),
            ),
            config(
                "PUT",
                format!("{server}/watchdog"),
                Some(json!({
                    "watchdog": true, "start_attempts": 3, "start_timeout_seconds": 120,
                    "unresponsive_after_seconds": 60, "hang_restart_after_seconds": 120,
                    "cpu_runaway_percent": 80.0, "cpu_runaway_seconds": 40,
                    "window_hang_after_seconds": 30, "crash_loop_crashes": 5,
                    "crash_loop_within_seconds": 900, "stop_grace_seconds": 10
                })),
            ),
            config(
                "POST",
                format!("{server}/schedules"),
                Some(json!({ "kind": "daily", "at": "04:30", "days": ["monday"] })),
            ),
            config("DELETE", format!("{server}/schedules/0"), None),
        ]);
        let instance =
            |method, path: String, body| case(method, path, body, Perm(P::ServerInstance, target));
        cases.extend([
            instance("GET", format!("{server}/instance"), None),
            instance(
                "PUT",
                format!("{server}/instance/plan"),
                Some(json!({ "base": "Vanilla", "mods": [] })),
            ),
            instance("POST", format!("{server}/instance/rebuild"), None),
            instance("POST", format!("{server}/instance/verify"), None),
            // Calling off a waiting rebuild is checked in tests/instance.rs (it needs one waiting).
            case(
                "GET",
                format!("{server}/public"),
                None,
                Perm(P::ServerPublic, target),
            ),
            case(
                "PUT",
                format!("{server}/public"),
                Some(json!({ "listing": "listed", "description": "Welcome" })),
                Perm(P::ServerPublic, target),
            ),
        ]);
        cases.extend([
            case("GET", server.clone(), None, Perm(P::ServerView, target)),
            case(
                "GET",
                format!("{server}/players"),
                None,
                Perm(P::ServerView, target),
            ),
            case(
                "GET",
                format!("/admin/api/players?server={slug}"),
                None,
                Perm(P::ServerView, target),
            ),
            case(
                "GET",
                format!("/admin/api/players?server={slug}&search=198.51.100.7"),
                None,
                Perm(P::PlayersViewIp, target),
            ),
            case(
                "GET",
                format!("{server}/events"),
                None,
                Perm(P::ServerLogs, target),
            ),
            case(
                "POST",
                format!("{server}/chat"),
                Some(json!({ "text": "hello" })),
                Perm(P::ServerChat, target),
            ),
            case(
                "POST",
                format!("{server}/console"),
                Some(json!({ "line": "listplayers" })),
                Perm(P::ServerConsole, target),
            ),
            case(
                "POST",
                format!("{server}/players/3/kick"),
                None,
                Perm(P::PlayersKick, target),
            ),
            case(
                "GET",
                format!("/admin/api/bans?server={slug}"),
                None,
                ServerBanList(target),
            ),
            case(
                "POST",
                "/admin/api/bans",
                Some(json!({ "name": "Cheater", "reason": "Testing", "server": slug })),
                ServerBanManage(target),
            ),
            case(
                "POST",
                format!("/admin/api/bans/{ban}/revoke"),
                Some(json!({ "reason": "Lifted" })),
                ServerBanManage(target),
            ),
            case(
                "POST",
                format!("/admin/api/bans/{timed}/extend"),
                Some(json!({ "minutes": 60 })),
                ServerBanManage(target),
            ),
            case(
                "POST",
                format!("/admin/api/bans/{timed}/permanent"),
                None,
                ServerBanManage(target),
            ),
        ]);
        for action in [
            "start",
            "stop",
            "restart",
            "next-map",
            "restart-round",
            "cancel-restart",
        ] {
            cases.push(case(
                "POST",
                format!("{server}/{action}"),
                None,
                Perm(P::ServerControl, target),
            ));
        }
        cases.push(case(
            "POST",
            format!("{server}/restart-when-empty"),
            Some(json!({ "max_wait_minutes": 30 })),
            Perm(P::ServerControl, target),
        ));
        cases.extend([
            case(
                "GET",
                format!("{server}/maintenance"),
                None,
                Perm(P::ServerConfig, target),
            ),
            case(
                "POST",
                format!("{server}/maintenance"),
                Some(json!({ "minutes": 30 })),
                Perm(P::ServerControl, target),
            ),
            case(
                "DELETE",
                format!("{server}/maintenance"),
                None,
                Perm(P::ServerControl, target),
            ),
            case(
                "POST",
                format!("{server}/maintenance/windows"),
                Some(json!({ "days": ["sunday"], "start": "02:00", "minutes": 90 })),
                Perm(P::ServerConfig, target),
            ),
            case(
                "DELETE",
                format!("{server}/maintenance/windows/0"),
                None,
                Perm(P::ServerConfig, target),
            ),
        ]);
    }
    cases
}

fn expect(assignments: &[Assignment], needs: Needs, w: &World) -> Outcome {
    let allowed = |p: P, on: On| rbac::is_allowed(assignments, p, on);
    let visible = rbac::visible_servers(assignments);
    let server = |t: Target| match t {
        Target::Alpha => w.rig.alpha,
        Target::Bravo => w.rig.bravo,
        other => panic!("{other:?} is not a server"),
    };
    let manages = |s| {
        allowed(P::BansServerManage, On::Server(s))
            || allowed(P::BansGlobalManage, On::Installation)
    };
    let verdict = |ok: bool| {
        if ok {
            Outcome::Allowed
        } else {
            Outcome::Forbidden
        }
    };
    match needs {
        Needs::Anyone => Outcome::Allowed,
        Needs::ViewIpSomewhere => verdict(
            [w.rig.alpha, w.rig.bravo]
                .into_iter()
                .any(|s| visible.includes(s) && allowed(P::PlayersViewIp, On::Server(s))),
        ),
        Needs::SettingsAndViewIpEverywhere => verdict(
            allowed(P::InstallSettings, On::Installation)
                && allowed(P::PlayersViewIp, On::EveryServer),
        ),
        Needs::BanList => verdict(
            allowed(P::BansView, On::Installation)
                || [w.rig.alpha, w.rig.bravo].into_iter().any(manages),
        ),
        Needs::ServerBanList(t) | Needs::ServerBanManage(t) if !visible.includes(server(t)) => {
            Outcome::Hidden
        }
        Needs::ServerBanList(t) => {
            verdict(allowed(P::BansView, On::Installation) || manages(server(t)))
        }
        Needs::ServerBanManage(t) => verdict(manages(server(t))),
        Needs::Perm(p, Target::Installation) => verdict(allowed(p, On::Installation)),
        Needs::Perm(p, Target::EveryServer) => verdict(allowed(p, On::EveryServer)),
        Needs::Perm(p, t) => {
            let id = server(t);
            if visible.includes(id) {
                verdict(allowed(p, On::Server(id)))
            } else {
                Outcome::Hidden
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_route_allows_exactly_its_permission() {
    let template = world().await;
    let cases = cases(&template);
    let mut failures = Vec::new();
    let mut seen = std::collections::HashMap::new();
    for case in &cases {
        for persona in 0..template.personas.len() {
            // A fresh installation for each call, so earlier calls (a deleted user, a revoked ban) do
            // not change the answer.
            let w = world().await;
            let (name, assignments, session) = &w.personas[persona];
            let expected = expect(assignments, case.needs, &w);
            *seen.entry(expected).or_insert(0) += 1;
            let audit_before = w.rig.audit_actions().await.len();
            let reply = w
                .rig
                .call(case.method, &case.path, Some(session), case.body.clone())
                .await;
            let ok = match expected {
                Outcome::Allowed => reply.status.is_success(),
                Outcome::Forbidden => reply.status == 403,
                Outcome::Hidden => reply.status == 404,
            };
            let what = format!("{} {} as {name}", case.method, case.path);
            if !ok {
                failures.push(format!(
                    "{what}: expected {expected:?}, got {} {}",
                    reply.status, reply.json
                ));
            }
            if expected != Outcome::Allowed {
                if w.rig.fake.effects() != 0 {
                    failures.push(format!("{what}: refused, but reached the servers"));
                }
                if w.rig.audit_actions().await.len() != audit_before {
                    failures.push(format!("{what}: refused, but audited as done"));
                }
            } else if case.method != "GET" && w.rig.audit_actions().await.len() == audit_before {
                failures.push(format!("{what}: changed something without an audit entry"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    for outcome in [Outcome::Allowed, Outcome::Forbidden, Outcome::Hidden] {
        assert!(seen.get(&outcome).copied().unwrap_or(0) > 10, "{seen:?}");
    }
}
