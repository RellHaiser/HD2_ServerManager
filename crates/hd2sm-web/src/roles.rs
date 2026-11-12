//! Role assignments as text, shared by the CLI, the API and the admin pages: `ROLE` or `ROLE@SERVER`, with
//! `ROLE@all` for every server. `installation_admin` is always for the whole installation; other roles
//! without `@` cover every server.

use std::collections::HashMap;

use hd2sm_core::model::ServerId;
use hd2sm_core::rbac::{Assignment, Role, Scope};
use hd2sm_store::{Store, StoreError};
use serde::Deserialize;

pub fn role_name(role: Role) -> &'static str {
    match role {
        Role::InstallationAdmin => "installation_admin",
        Role::ServerAdmin => "server_admin",
        Role::ServerOperator => "server_operator",
        Role::Moderator => "moderator",
        Role::Viewer => "viewer",
    }
}

/// For people: "Server admin".
pub fn role_label(role: Role) -> &'static str {
    match role {
        Role::InstallationAdmin => "Installation admin",
        Role::ServerAdmin => "Server admin",
        Role::ServerOperator => "Server operator",
        Role::Moderator => "Moderator",
        Role::Viewer => "Viewer",
    }
}

pub fn parse_role(text: &str) -> Option<Role> {
    Role::ALL.into_iter().find(|r| role_name(*r) == text.trim())
}

/// A role assignment from its text form; servers are looked up by URL name.
pub async fn parse(store: &Store, text: &str) -> Result<Assignment, String> {
    let (role_text, server) = match text.split_once('@') {
        Some((role, server)) => (role, Some(server.trim())),
        None => (text, None),
    };
    let role = parse_role(role_text).ok_or_else(|| {
        format!(
            "unknown role {:?}: installation_admin, server_admin, server_operator, moderator or viewer",
            role_text.trim()
        )
    })?;
    let scope = match (role, server) {
        (Role::InstallationAdmin, None) => Scope::Installation,
        (_, None | Some("all")) => Scope::AllServers,
        (_, Some(slug)) => match store.server_by_slug(slug.to_owned()).await {
            Ok(server) => Scope::Server(server.id),
            Err(StoreError::NotFound(_)) => return Err(format!("no server {slug:?}")),
            Err(error) => return Err(error.to_string()),
        },
    };
    Assignment::new(role, scope).map_err(|e| format!("{text}: {e}"))
}

/// URL names of the stored servers, for [`describe`].
pub async fn server_slugs(store: &Store) -> Result<HashMap<ServerId, String>, StoreError> {
    Ok(store
        .servers()
        .await?
        .into_iter()
        .map(|s| (s.id, s.settings.slug))
        .collect())
}

/// `ROLE`, `ROLE@all` or `ROLE@<server>`.
pub fn describe(assignment: Assignment, slugs: &HashMap<ServerId, String>) -> String {
    let role = role_name(assignment.role());
    match assignment.scope() {
        Scope::Installation => role.to_owned(),
        Scope::AllServers => format!("{role}@all"),
        Scope::Server(id) => match slugs.get(&id) {
            Some(slug) => format!("{role}@{slug}"),
            None => format!("{role}@#{}", id.0),
        },
    }
}

/// An assignment in a request: the JSON form (`{"role": …, "scope": …}`) or the text form.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum AssignmentSpec {
    Text(String),
    Object(Assignment),
}

impl AssignmentSpec {
    pub async fn resolve(self, store: &Store) -> Result<Assignment, String> {
        match self {
            Self::Object(assignment) => Ok(assignment),
            Self::Text(text) => parse(store, &text).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use hd2sm_core::model::GamePort;
    use hd2sm_core::secrets::PlainSealer;
    use hd2sm_store::NewServer;

    use super::*;

    #[tokio::test]
    async fn text_forms_round_trip() {
        let store = Store::open_in_memory(Arc::new(PlainSealer)).await.unwrap();
        let alpha = NewServer::new(
            "alpha",
            "Alpha",
            GamePort::new(11001).unwrap(),
            "C:/g".into(),
        );
        store.create_server(alpha).await.unwrap();
        let slugs = server_slugs(&store).await.unwrap();
        for (text, shown) in [
            ("installation_admin", "installation_admin"),
            ("server_admin@alpha", "server_admin@alpha"),
            ("viewer", "viewer@all"),
            ("viewer@all", "viewer@all"),
            (" moderator ", "moderator@all"),
        ] {
            let assignment = parse(&store, text).await.unwrap();
            assert_eq!(describe(assignment, &slugs), shown, "{text}");
        }
        for bad in [
            "root",
            "server_admin@nowhere",
            "installation_admin@alpha",
            "moderator@alpha",
            "",
        ] {
            assert!(parse(&store, bad).await.is_err(), "{bad:?}");
        }
    }
}
