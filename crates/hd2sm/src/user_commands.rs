//! `hd2sm user …`: accounts from the host's command line (`docs/02-plan.md` §9, §12.2).
//!
//! Passwords are never typed here or shown: each account gets a one-time link to set its own, valid for
//! 24 hours ([`LINK_VALID`]), and a new link voids the older ones. Every change is written to the audit log
//! as done at the host (`Actor::Host`, source `cli`). The store keeps the last enabled installation admin.
//! Roles use the text form of `hd2sm_web::roles` (`server_admin@alpha`, `viewer@all`).

use anyhow::{anyhow, bail};
use hd2sm_core::model::Actor;
use hd2sm_core::rbac::Assignment;
use hd2sm_store::{NewAudit, Store, UserRecord};
use hd2sm_web::admin::account::{LINK_VALID, issue_password_link, password_link_path};
use hd2sm_web::roles;
use jiff::Timestamp;

use crate::cli::UserCommand;

pub async fn run(store: &Store, command: UserCommand) -> anyhow::Result<()> {
    let now = Timestamp::now();
    match command {
        UserCommand::Create {
            username,
            admin,
            roles,
        } => {
            let mut assignments = parse_roles(store, &roles).await?;
            if admin && !assignments.contains(&Assignment::installation_admin()) {
                assignments.insert(0, Assignment::installation_admin());
            }
            let user = store.create_user(username, assignments, now).await?;
            let roles = describe(store, &user.assignments).await?;
            audit(
                store,
                now,
                "user.create",
                &user.username,
                serde_json::json!({ "roles": roles }),
            )
            .await?;
            println!("created {} ({})", user.username, roles_text(&roles));
            print_link(store, &user, now).await?;
        }
        UserCommand::List => {
            println!("{:<24} {:<18} ROLES", "USER", "STATE");
            for user in store.users().await? {
                let roles = describe(store, &user.assignments).await?;
                println!(
                    "{:<24} {:<18} {}",
                    user.username,
                    state(&user),
                    roles_text(&roles)
                );
            }
        }
        UserCommand::Roles { username, roles } => {
            let user = find(store, &username).await?;
            let assignments = parse_roles(store, &roles).await?;
            let user = store.set_assignments(user.id, assignments, now).await?;
            let roles = describe(store, &user.assignments).await?;
            audit(
                store,
                now,
                "user.roles",
                &user.username,
                serde_json::json!({ "roles": roles }),
            )
            .await?;
            println!("{} now has: {}", user.username, roles_text(&roles));
        }
        UserCommand::Link { username } => {
            let user = find(store, &username).await?;
            audit(
                store,
                now,
                "user.link",
                &user.username,
                serde_json::Value::Null,
            )
            .await?;
            print_link(store, &user, now).await?;
        }
        UserCommand::Disable { username } => {
            let user = find(store, &username).await?;
            store.set_disabled(user.id, true, now).await?;
            audit(
                store,
                now,
                "user.disable",
                &user.username,
                serde_json::Value::Null,
            )
            .await?;
            println!("{} is disabled and signed out", user.username);
        }
        UserCommand::Enable { username } => {
            let user = find(store, &username).await?;
            store.set_disabled(user.id, false, now).await?;
            audit(
                store,
                now,
                "user.enable",
                &user.username,
                serde_json::Value::Null,
            )
            .await?;
            println!("{} is enabled", user.username);
        }
        UserCommand::Delete { username } => {
            let user = find(store, &username).await?;
            store.delete_user(user.id).await?;
            audit(
                store,
                now,
                "user.delete",
                &user.username,
                serde_json::Value::Null,
            )
            .await?;
            println!("deleted {}", user.username);
        }
    }
    Ok(())
}

async fn find(store: &Store, username: &str) -> anyhow::Result<UserRecord> {
    store
        .user_by_name(username.to_owned())
        .await?
        .ok_or_else(|| anyhow!("no account {username:?}"))
}

fn state(user: &UserRecord) -> &'static str {
    match (user.disabled, user.has_password(), user.totp_enabled) {
        (true, _, _) => "disabled",
        (false, false, _) => "awaiting password",
        (false, true, true) => "active, TOTP",
        (false, true, false) => "active",
    }
}

/// `ROLE` or `ROLE@SERVER` (`ROLE@all` for every server). Without a server, server roles cover all
/// servers; installation admin always covers the installation.
pub async fn parse_roles(store: &Store, texts: &[String]) -> anyhow::Result<Vec<Assignment>> {
    if texts.iter().any(|r| r.trim().is_empty()) {
        bail!("an empty --role");
    }
    let mut assignments = Vec::new();
    for text in texts {
        let assignment = roles::parse(store, text).await.map_err(|e| anyhow!(e))?;
        if !assignments.contains(&assignment) {
            assignments.push(assignment);
        }
    }
    Ok(assignments)
}

/// Assignments as `ROLE`, `ROLE@all` or `ROLE@<server slug>`.
pub async fn describe(store: &Store, assignments: &[Assignment]) -> anyhow::Result<Vec<String>> {
    let slugs = roles::server_slugs(store).await?;
    Ok(assignments
        .iter()
        .map(|a| roles::describe(*a, &slugs))
        .collect())
}

fn roles_text(roles: &[String]) -> String {
    if roles.is_empty() {
        "no roles".to_owned()
    } else {
        roles.join(", ")
    }
}

async fn audit(
    store: &Store,
    now: Timestamp,
    action: &str,
    username: &str,
    detail: serde_json::Value,
) -> anyhow::Result<()> {
    store
        .append_audit(
            NewAudit::new(now, Actor::Host, action)
                .from("cli")
                .on(format!("user:{username}"))
                .with(detail),
        )
        .await?;
    Ok(())
}

/// Creates a set-password link (voiding older ones) and prints it.
async fn print_link(store: &Store, user: &UserRecord, now: Timestamp) -> anyhow::Result<()> {
    let token = issue_password_link(store, user.id, now).await?;
    println!(
        "one-time link to set {}'s password (valid {} hours, works once):\n  {}\n\
         Open it on the admin site (the address hd2sm run logs as \"admin site on …\").",
        user.username,
        LINK_VALID.as_hours(),
        password_link_path(&token),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use hd2sm_core::secrets::PlainSealer;
    use hd2sm_store::{AuditQuery, NewServer};

    use super::*;

    async fn store() -> Store {
        let store = Store::open_in_memory(Arc::new(PlainSealer)).await.unwrap();
        store
            .create_server(NewServer::new(
                "alpha",
                "Alpha",
                hd2sm_core::model::GamePort::new(11001).unwrap(),
                std::path::PathBuf::from("C:/game"),
            ))
            .await
            .unwrap();
        store
    }

    #[tokio::test]
    async fn roles_parse_and_describe() {
        let store = store().await;
        let roles: Vec<String> = [
            "installation_admin",
            "server_admin@alpha",
            "viewer",
            "moderator",
        ]
        .map(String::from)
        .to_vec();
        let assignments = parse_roles(&store, &roles).await.unwrap();
        assert_eq!(
            describe(&store, &assignments).await.unwrap(),
            [
                "installation_admin",
                "server_admin@alpha",
                "viewer@all",
                "moderator@all"
            ]
        );
        for bad in [
            "root",
            "server_admin@nowhere",
            "installation_admin@alpha",
            "moderator@alpha",
            "",
        ] {
            assert!(
                parse_roles(&store, &[bad.to_owned()]).await.is_err(),
                "{bad:?}"
            );
        }
    }

    #[tokio::test]
    async fn commands_change_accounts_and_audit_them() {
        let store = store().await;
        run(
            &store,
            UserCommand::Create {
                username: "alice".into(),
                admin: true,
                roles: Vec::new(),
            },
        )
        .await
        .unwrap();
        run(
            &store,
            UserCommand::Create {
                username: "bob".into(),
                admin: false,
                roles: vec!["server_operator@alpha".into()],
            },
        )
        .await
        .unwrap();
        let bob = store.user_by_name("bob".into()).await.unwrap().unwrap();
        assert_eq!(
            describe(&store, &bob.assignments).await.unwrap(),
            ["server_operator@alpha"]
        );

        run(
            &store,
            UserCommand::Disable {
                username: "alice".into(),
            },
        )
        .await
        .expect_err("the last installation admin stays enabled");
        run(
            &store,
            UserCommand::Link {
                username: "bob".into(),
            },
        )
        .await
        .unwrap();
        run(
            &store,
            UserCommand::Delete {
                username: "bob".into(),
            },
        )
        .await
        .unwrap();

        let actions: Vec<String> = store
            .audit(AuditQuery {
                limit: 10,
                ..AuditQuery::default()
            })
            .await
            .unwrap()
            .into_iter()
            .map(|a| format!("{} {}", a.action, a.target.unwrap_or_default()))
            .collect();
        assert_eq!(
            actions,
            [
                "user.delete user:bob",
                "user.link user:bob",
                "user.create user:bob",
                "user.create user:alice"
            ]
        );
    }
}
