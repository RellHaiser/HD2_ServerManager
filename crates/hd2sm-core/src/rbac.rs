//! Who may do what (`docs/02-plan.md` §9): permissions, built-in roles, and role assignments scoped to the
//! whole installation, to all servers, or to one server. Checks are always made on permissions, never on
//! role names, so custom roles can be added later without touching callers.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::model::ServerId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Permission {
    #[serde(rename = "install.settings")]
    InstallSettings,
    #[serde(rename = "install.users")]
    InstallUsers,
    #[serde(rename = "install.audit")]
    InstallAudit,
    #[serde(rename = "install.base_installs")]
    InstallBaseInstalls,
    #[serde(rename = "mods.manage")]
    ModsManage,
    #[serde(rename = "servers.create")]
    ServersCreate,
    #[serde(rename = "servers.delete")]
    ServersDelete,
    #[serde(rename = "bans.global.manage")]
    BansGlobalManage,
    #[serde(rename = "bans.view")]
    BansView,
    #[serde(rename = "server.view")]
    ServerView,
    #[serde(rename = "server.control")]
    ServerControl,
    #[serde(rename = "server.config")]
    ServerConfig,
    #[serde(rename = "server.instance")]
    ServerInstance,
    #[serde(rename = "server.console")]
    ServerConsole,
    #[serde(rename = "server.chat")]
    ServerChat,
    #[serde(rename = "server.public")]
    ServerPublic,
    #[serde(rename = "server.logs")]
    ServerLogs,
    #[serde(rename = "server.metrics")]
    ServerMetrics,
    #[serde(rename = "players.kick")]
    PlayersKick,
    #[serde(rename = "players.view_ip")]
    PlayersViewIp,
    #[serde(rename = "bans.server.manage")]
    BansServerManage,
}

/// Where a permission can be granted from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionLevel {
    /// Only an installation-scope assignment grants it.
    Installation,
    /// Installation or all-servers scope (global moderation).
    Moderation,
    /// Any scope; a server-scope assignment grants it on that server only.
    Server,
}

impl Permission {
    pub const ALL: [Permission; 21] = [
        Self::InstallSettings,
        Self::InstallUsers,
        Self::InstallAudit,
        Self::InstallBaseInstalls,
        Self::ModsManage,
        Self::ServersCreate,
        Self::ServersDelete,
        Self::BansGlobalManage,
        Self::BansView,
        Self::ServerView,
        Self::ServerControl,
        Self::ServerConfig,
        Self::ServerInstance,
        Self::ServerConsole,
        Self::ServerChat,
        Self::ServerPublic,
        Self::ServerLogs,
        Self::ServerMetrics,
        Self::PlayersKick,
        Self::PlayersViewIp,
        Self::BansServerManage,
    ];

    pub fn level(self) -> PermissionLevel {
        match self {
            Self::InstallSettings
            | Self::InstallUsers
            | Self::InstallAudit
            | Self::InstallBaseInstalls
            | Self::ModsManage
            | Self::ServersCreate
            | Self::ServersDelete => PermissionLevel::Installation,
            Self::BansGlobalManage | Self::BansView => PermissionLevel::Moderation,
            _ => PermissionLevel::Server,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    InstallationAdmin,
    ServerAdmin,
    ServerOperator,
    Moderator,
    Viewer,
}

impl Role {
    pub const ALL: [Role; 5] = [
        Self::InstallationAdmin,
        Self::ServerAdmin,
        Self::ServerOperator,
        Self::Moderator,
        Self::Viewer,
    ];

    pub fn permissions(self) -> &'static [Permission] {
        use Permission as P;
        match self {
            Self::InstallationAdmin => &Permission::ALL,
            Self::ServerAdmin => &[
                P::ServerView,
                P::ServerControl,
                P::ServerConfig,
                P::ServerInstance,
                P::ServerConsole,
                P::ServerChat,
                P::ServerPublic,
                P::ServerLogs,
                P::ServerMetrics,
                P::PlayersKick,
                P::PlayersViewIp,
                P::BansServerManage,
            ],
            Self::ServerOperator => &[
                P::ServerView,
                P::ServerControl,
                P::ServerChat,
                P::ServerLogs,
                P::ServerMetrics,
                P::PlayersKick,
                P::BansServerManage,
            ],
            Self::Moderator => &[
                P::BansGlobalManage,
                P::BansView,
                P::PlayersKick,
                P::PlayersViewIp,
                P::ServerView,
            ],
            Self::Viewer => &[P::ServerView, P::ServerLogs, P::ServerMetrics],
        }
    }

    pub fn has(self, permission: Permission) -> bool {
        self.permissions().contains(&permission)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "server")]
pub enum Scope {
    Installation,
    /// Every server, including ones created later.
    AllServers,
    Server(ServerId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum AssignmentError {
    #[error("the installation admin role can only be given for the whole installation")]
    InstallationAdminNeedsInstallationScope,
    #[error(
        "the moderator role moderates every server; give it for all servers or the installation"
    )]
    ModeratorNeedsWideScope,
}

/// A role given to a user at a scope. A user can hold several.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "AssignmentFields", into = "AssignmentFields")]
pub struct Assignment {
    role: Role,
    scope: Scope,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct AssignmentFields {
    role: Role,
    scope: Scope,
}

impl Assignment {
    pub fn new(role: Role, scope: Scope) -> Result<Self, AssignmentError> {
        match (role, scope) {
            (Role::InstallationAdmin, Scope::AllServers | Scope::Server(_)) => {
                Err(AssignmentError::InstallationAdminNeedsInstallationScope)
            }
            (Role::Moderator, Scope::Server(_)) => Err(AssignmentError::ModeratorNeedsWideScope),
            _ => Ok(Self { role, scope }),
        }
    }

    pub fn installation_admin() -> Self {
        Self {
            role: Role::InstallationAdmin,
            scope: Scope::Installation,
        }
    }

    pub fn role(self) -> Role {
        self.role
    }

    pub fn scope(self) -> Scope {
        self.scope
    }

    /// Whether this assignment alone grants `permission` on `on`.
    pub fn grants(self, permission: Permission, on: On) -> bool {
        if !self.role.has(permission) {
            return false;
        }
        match (permission.level(), self.scope) {
            (_, Scope::Installation) => true,
            (PermissionLevel::Installation, _) => false,
            (_, Scope::AllServers) => true,
            (PermissionLevel::Moderation, Scope::Server(_)) => false,
            (PermissionLevel::Server, Scope::Server(id)) => on == On::Server(id),
        }
    }
}

impl TryFrom<AssignmentFields> for Assignment {
    type Error = AssignmentError;
    fn try_from(fields: AssignmentFields) -> Result<Self, AssignmentError> {
        Self::new(fields.role, fields.scope)
    }
}

impl From<Assignment> for AssignmentFields {
    fn from(assignment: Assignment) -> Self {
        Self {
            role: assignment.role,
            scope: assignment.scope,
        }
    }
}

/// What a permission is checked against. Installation and moderation permissions ignore it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum On {
    Installation,
    /// Every server at once (lists, "start all", global views).
    EveryServer,
    Server(ServerId),
}

pub fn is_allowed(assignments: &[Assignment], permission: Permission, on: On) -> bool {
    assignments.iter().any(|a| a.grants(permission, on))
}

pub fn is_installation_admin(assignments: &[Assignment]) -> bool {
    assignments.contains(&Assignment::installation_admin())
}

/// Servers a user can see at all. Lists, events, metrics and live streams are filtered by this.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Visibility {
    All,
    Only(BTreeSet<ServerId>),
}

impl Visibility {
    pub fn includes(&self, server: ServerId) -> bool {
        match self {
            Self::All => true,
            Self::Only(servers) => servers.contains(&server),
        }
    }
}

pub fn visible_servers(assignments: &[Assignment]) -> Visibility {
    let mut servers = BTreeSet::new();
    for assignment in assignments {
        if !assignment.role.has(Permission::ServerView) {
            continue;
        }
        match assignment.scope {
            Scope::Installation | Scope::AllServers => return Visibility::All,
            Scope::Server(id) => {
                servers.insert(id);
            }
        }
    }
    Visibility::Only(servers)
}

/// Whether `granter` may give `assignment` to someone: they need `install.users` and must themselves
/// hold every permission the assignment would grant, at least as widely.
pub fn can_grant(granter: &[Assignment], assignment: Assignment) -> bool {
    if !is_allowed(granter, Permission::InstallUsers, On::Installation) {
        return false;
    }
    let on = match assignment.scope {
        Scope::Installation => On::Installation,
        Scope::AllServers => On::EveryServer,
        Scope::Server(id) => On::Server(id),
    };
    assignment.role.permissions().iter().all(|&permission| {
        let wide_enough = match (permission.level(), assignment.scope) {
            // Installation-scope grants need the granter's own installation-scope grant.
            (_, Scope::Installation) => granter
                .iter()
                .any(|a| a.scope == Scope::Installation && a.role.has(permission)),
            _ => true,
        };
        wide_enough && is_allowed(granter, permission, on)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: ServerId = ServerId(1);
    const B: ServerId = ServerId(2);

    fn assign(role: Role, scope: Scope) -> Assignment {
        Assignment::new(role, scope).unwrap()
    }

    fn targets() -> [On; 4] {
        [
            On::Installation,
            On::EveryServer,
            On::Server(A),
            On::Server(B),
        ]
    }

    #[test]
    fn role_permission_lists() {
        let ids = |role: Role| -> Vec<String> {
            role.permissions()
                .iter()
                .map(|p| {
                    serde_json::to_string(p)
                        .unwrap()
                        .trim_matches('"')
                        .to_owned()
                })
                .collect()
        };
        assert_eq!(ids(Role::InstallationAdmin).len(), 21);
        assert_eq!(
            ids(Role::ServerAdmin),
            [
                "server.view",
                "server.control",
                "server.config",
                "server.instance",
                "server.console",
                "server.chat",
                "server.public",
                "server.logs",
                "server.metrics",
                "players.kick",
                "players.view_ip",
                "bans.server.manage"
            ]
        );
        assert_eq!(
            ids(Role::ServerOperator),
            [
                "server.view",
                "server.control",
                "server.chat",
                "server.logs",
                "server.metrics",
                "players.kick",
                "bans.server.manage"
            ]
        );
        assert_eq!(
            ids(Role::Moderator),
            [
                "bans.global.manage",
                "bans.view",
                "players.kick",
                "players.view_ip",
                "server.view"
            ]
        );
        assert_eq!(
            ids(Role::Viewer),
            ["server.view", "server.logs", "server.metrics"]
        );
    }

    #[test]
    fn installation_admin_may_do_everything_everywhere() {
        let admin = [Assignment::installation_admin()];
        for permission in Permission::ALL {
            for on in targets() {
                assert!(is_allowed(&admin, permission, on), "{permission:?} {on:?}");
            }
        }
        assert!(is_installation_admin(&admin));
    }

    #[test]
    fn server_scope_stays_on_its_server() {
        for role in [Role::ServerAdmin, Role::ServerOperator, Role::Viewer] {
            let user = [assign(role, Scope::Server(A))];
            for permission in Permission::ALL {
                let on_a = is_allowed(&user, permission, On::Server(A));
                let expected =
                    role.has(permission) && permission.level() == PermissionLevel::Server;
                assert_eq!(on_a, expected, "{role:?} {permission:?}");
                assert!(!is_allowed(&user, permission, On::Server(B)));
                assert!(!is_allowed(&user, permission, On::EveryServer));
                if permission.level() == PermissionLevel::Server {
                    assert!(!is_allowed(&user, permission, On::Installation));
                }
            }
        }
    }

    #[test]
    fn all_servers_scope_covers_servers_and_moderation_but_not_installation() {
        for role in [
            Role::ServerAdmin,
            Role::ServerOperator,
            Role::Moderator,
            Role::Viewer,
        ] {
            let user = [assign(role, Scope::AllServers)];
            for permission in Permission::ALL {
                for on in targets() {
                    let expected =
                        role.has(permission) && permission.level() != PermissionLevel::Installation;
                    assert_eq!(
                        is_allowed(&user, permission, on),
                        expected,
                        "{role:?} {permission:?} {on:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn assignment_scopes_are_checked() {
        assert_eq!(
            Assignment::new(Role::InstallationAdmin, Scope::AllServers),
            Err(AssignmentError::InstallationAdminNeedsInstallationScope)
        );
        assert_eq!(
            Assignment::new(Role::Moderator, Scope::Server(A)),
            Err(AssignmentError::ModeratorNeedsWideScope)
        );
        assert!(Assignment::new(Role::ServerAdmin, Scope::Installation).is_ok());
        let json = r#"{"role":"installation_admin","scope":{"kind":"server","server":1}}"#;
        assert!(serde_json::from_str::<Assignment>(json).is_err());
        let ok = assign(Role::ServerAdmin, Scope::Server(A));
        let back: Assignment = serde_json::from_str(&serde_json::to_string(&ok).unwrap()).unwrap();
        assert_eq!(back, ok);
    }

    #[test]
    fn several_assignments_add_up() {
        let user = [
            assign(Role::ServerAdmin, Scope::Server(A)),
            assign(Role::Viewer, Scope::AllServers),
        ];
        assert!(is_allowed(&user, Permission::ServerConfig, On::Server(A)));
        assert!(!is_allowed(&user, Permission::ServerConfig, On::Server(B)));
        assert!(is_allowed(&user, Permission::ServerMetrics, On::Server(B)));
        assert_eq!(visible_servers(&user), Visibility::All);
        assert!(!is_installation_admin(&user));
    }

    #[test]
    fn visibility() {
        let user = [
            assign(Role::ServerOperator, Scope::Server(A)),
            assign(Role::Viewer, Scope::Server(B)),
        ];
        let visible = visible_servers(&user);
        assert!(visible.includes(A) && visible.includes(B));
        assert!(!visible.includes(ServerId(3)));
        assert_eq!(visible_servers(&[]), Visibility::Only(BTreeSet::new()));
    }

    #[test]
    fn granting() {
        let admin = [Assignment::installation_admin()];
        for role in Role::ALL {
            for scope in [Scope::Installation, Scope::AllServers, Scope::Server(A)] {
                if let Ok(assignment) = Assignment::new(role, scope) {
                    assert!(can_grant(&admin, assignment), "{role:?} {scope:?}");
                }
            }
        }
        let server_admin = [assign(Role::ServerAdmin, Scope::AllServers)];
        assert!(!can_grant(
            &server_admin,
            assign(Role::Viewer, Scope::Server(A))
        ));
    }
}
