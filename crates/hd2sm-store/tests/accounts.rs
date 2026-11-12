//! Accounts: users, role assignments, sessions, one-time tokens and the audit log (Phase 2).

use std::path::PathBuf;
use std::sync::Arc;

use hd2sm_core::model::{Actor, GamePort, UserId};
use hd2sm_core::rbac::{Assignment, Role, Scope};
use hd2sm_core::secrets::{SealError, Sealer};
use hd2sm_store::users::Hash;
use hd2sm_store::{
    AuditQuery, NewAudit, NewServer, NewSession, SessionStage, Store, StoreError, TokenPurpose,
};
use jiff::{SignedDuration, Timestamp};

struct XorSealer;

impl Sealer for XorSealer {
    fn scheme(&self) -> &'static str {
        "test-xor"
    }
    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, SealError> {
        Ok(plain.iter().map(|b| b ^ 0x5A).collect())
    }
    fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, SealError> {
        self.seal(sealed)
    }
}

async fn memory() -> Store {
    Store::open_in_memory(Arc::new(XorSealer)).await.unwrap()
}

fn t(seconds: i64) -> Timestamp {
    "2026-11-11T12:00:00Z"
        .parse::<Timestamp>()
        .unwrap()
        .checked_add(SignedDuration::from_secs(seconds))
        .unwrap()
}

fn admin() -> Vec<Assignment> {
    vec![Assignment::installation_admin()]
}

fn hash(byte: u8) -> Hash {
    [byte; 32]
}

fn session(id: u8, user: UserId, stage: SessionStage, at: Timestamp) -> NewSession {
    NewSession {
        id_hash: hash(id),
        user,
        stage,
        csrf_token: format!("csrf-{id}"),
        created_at: at,
        expires_at: at.checked_add(SignedDuration::from_hours(12)).unwrap(),
        ip: Some("192.0.2.10".into()),
        user_agent: Some("test".into()),
    }
}

#[tokio::test]
async fn users_are_unique_ignoring_case_and_carry_their_assignments() {
    let store = memory().await;
    assert_eq!(store.user_count().await.unwrap(), 0);
    let server = store
        .create_server(NewServer::new(
            "alpha",
            "Alpha",
            GamePort::new(11001).unwrap(),
            PathBuf::from("C:/game"),
        ))
        .await
        .unwrap();
    let assignments = vec![
        Assignment::new(Role::ServerAdmin, Scope::Server(server.id)).unwrap(),
        Assignment::new(Role::Viewer, Scope::AllServers).unwrap(),
    ];
    let alice = store
        .create_user("Alice".into(), assignments.clone(), t(0))
        .await
        .unwrap();
    assert_eq!(alice.assignments, assignments);
    assert!(!alice.has_password() && !alice.totp_enabled && !alice.disabled);

    assert!(matches!(
        store.create_user("alice".into(), Vec::new(), t(1)).await,
        Err(StoreError::Conflict(message)) if message.contains("taken")
    ));
    for bad in ["", "a b", "x".repeat(33).as_str(), "naïve", "a/b"] {
        assert!(
            matches!(
                store.create_user(bad.into(), Vec::new(), t(1)).await,
                Err(StoreError::Invalid(_))
            ),
            "{bad:?}"
        );
    }
    let found = store.user_by_name("ALICE".into()).await.unwrap().unwrap();
    assert_eq!(found.id, alice.id);
    assert!(store.user_by_name("bob".into()).await.unwrap().is_none());

    // Deleting a server drops the assignments scoped to it.
    store.delete_server(server.id).await.unwrap();
    let alice = store.user(alice.id).await.unwrap();
    assert_eq!(
        alice.assignments,
        [Assignment::new(Role::Viewer, Scope::AllServers).unwrap()]
    );
    assert!(matches!(
        store.user(UserId(99)).await,
        Err(StoreError::NotFound(_))
    ));
}

#[tokio::test]
async fn the_last_installation_admin_stays() {
    let store = memory().await;
    // First run: no admin yet, so nothing to protect.
    let first = store
        .create_user("first".into(), Vec::new(), t(0))
        .await
        .unwrap();
    store.set_disabled(first.id, true, t(1)).await.unwrap();
    store.set_disabled(first.id, false, t(2)).await.unwrap();
    store
        .set_assignments(first.id, admin(), t(3))
        .await
        .unwrap();

    let conflict = |result: Result<_, StoreError>| matches!(result, Err(StoreError::Conflict(m)) if m.contains("last"));
    assert!(conflict(store.set_disabled(first.id, true, t(4)).await));
    assert!(conflict(
        store
            .set_assignments(first.id, Vec::new(), t(4))
            .await
            .map(|_| ())
    ));
    assert!(conflict(store.delete_user(first.id).await));
    assert!(!store.user(first.id).await.unwrap().disabled, "rolled back");

    // With a second admin, either one can go.
    let second = store
        .create_user("second".into(), admin(), t(5))
        .await
        .unwrap();
    store.set_disabled(first.id, true, t(6)).await.unwrap();
    assert!(conflict(store.delete_user(second.id).await));
    store.set_disabled(first.id, false, t(7)).await.unwrap();
    store.delete_user(second.id).await.unwrap();
    assert_eq!(store.users().await.unwrap().len(), 1);
}

#[tokio::test]
async fn passwords_and_totp_secrets() {
    let store = memory().await;
    let user = store
        .create_user("alice".into(), admin(), t(0))
        .await
        .unwrap();
    store
        .set_password_hash(
            user.id,
            "$argon2id$v=19$m=19456,t=2,p=1$c2FsdA$aGFzaA".into(),
            true,
            t(1),
        )
        .await
        .unwrap();
    let user = store.user(user.id).await.unwrap();
    assert!(user.has_password() && user.must_change_password);
    assert_eq!(
        serde_json::to_value(&user).unwrap().get("password_hash"),
        None,
        "never serialized"
    );

    assert_eq!(store.totp_secret(user.id).await.unwrap(), None);
    store
        .set_totp_secret(user.id, Some(b"12345678901234567890".to_vec()), t(2))
        .await
        .unwrap();
    assert!(store.user(user.id).await.unwrap().totp_enabled);
    assert_eq!(
        store.totp_secret(user.id).await.unwrap().as_deref(),
        Some(&b"12345678901234567890"[..])
    );
    assert!(store.use_totp_step(user.id, 100).await.unwrap());
    assert!(
        !store.use_totp_step(user.id, 100).await.unwrap(),
        "replayed code"
    );
    assert!(
        !store.use_totp_step(user.id, 99).await.unwrap(),
        "older code"
    );
    assert!(store.use_totp_step(user.id, 101).await.unwrap());
    store.set_totp_secret(user.id, None, t(3)).await.unwrap();
    assert!(!store.user(user.id).await.unwrap().totp_enabled);
}

#[tokio::test]
async fn sessions_rotate_expire_and_end_with_their_user() {
    let store = memory().await;
    let user = store
        .create_user("alice".into(), Vec::new(), t(0))
        .await
        .unwrap();
    store
        .create_session(session(1, user.id, SessionStage::AwaitingTotp, t(0)))
        .await
        .unwrap();
    let pending = store.session(hash(1)).await.unwrap().unwrap();
    assert_eq!(pending.stage, SessionStage::AwaitingTotp);

    // The TOTP code gives a new session id.
    store
        .replace_session(hash(1), session(2, user.id, SessionStage::Full, t(10)))
        .await
        .unwrap();
    assert!(store.session(hash(1)).await.unwrap().is_none());
    store.touch_session(hash(2), t(100)).await.unwrap();
    store.set_session_sudo(hash(2), t(400)).await.unwrap();
    let full = store.session(hash(2)).await.unwrap().unwrap();
    assert_eq!(
        (full.stage, full.last_seen_at, full.sudo_until),
        (SessionStage::Full, t(100), Some(t(400)))
    );

    store
        .create_session(session(3, user.id, SessionStage::Full, t(20)))
        .await
        .unwrap();
    assert_eq!(store.sessions_of(user.id).await.unwrap().len(), 2);
    assert_eq!(
        store
            .delete_sessions_of(user.id, Some(hash(2)))
            .await
            .unwrap(),
        1
    );
    assert!(store.session(hash(2)).await.unwrap().is_some());

    // Idle for too long (last seen before t(50)) or past the absolute end.
    store
        .create_session(session(4, user.id, SessionStage::Full, t(60)))
        .await
        .unwrap();
    assert_eq!(store.purge_sessions(t(70), t(50)).await.unwrap(), 0);
    assert_eq!(store.purge_sessions(t(70), t(150)).await.unwrap(), 2);
    store
        .create_session(session(5, user.id, SessionStage::Full, t(0)))
        .await
        .unwrap();
    let after_twelve_hours = t(12 * 3600 + 1);
    assert_eq!(
        store
            .purge_sessions(after_twelve_hours, t(0))
            .await
            .unwrap(),
        1
    );

    // Disabling a user ends their sessions.
    store
        .create_session(session(6, user.id, SessionStage::Full, t(0)))
        .await
        .unwrap();
    store.set_disabled(user.id, true, t(1)).await.unwrap();
    assert!(store.sessions_of(user.id).await.unwrap().is_empty());
}

#[tokio::test]
async fn tokens_work_once_and_only_for_their_purpose() {
    let store = memory().await;
    let user = store
        .create_user("alice".into(), Vec::new(), t(0))
        .await
        .unwrap();
    store
        .create_token(
            hash(7),
            TokenPurpose::SetPassword,
            Some(user.id),
            t(0),
            t(3600),
        )
        .await
        .unwrap();
    let check = |purpose, now, consume| store.check_token(hash(7), purpose, now, consume);
    assert!(
        check(TokenPurpose::Setup, t(1), false)
            .await
            .unwrap()
            .is_none()
    );
    let peek = check(TokenPurpose::SetPassword, t(1), false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(peek.user, Some(user.id));
    assert!(
        check(TokenPurpose::SetPassword, t(2), true)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        check(TokenPurpose::SetPassword, t(3), true)
            .await
            .unwrap()
            .is_none(),
        "used"
    );

    store
        .create_token(hash(8), TokenPurpose::Setup, None, t(0), t(3600))
        .await
        .unwrap();
    assert!(
        store
            .check_token(hash(8), TokenPurpose::Setup, t(3600), false)
            .await
            .unwrap()
            .is_none(),
        "expired"
    );
    store
        .create_token(hash(9), TokenPurpose::Setup, None, t(0), t(3600))
        .await
        .unwrap();
    assert_eq!(
        store
            .void_tokens(TokenPurpose::Setup, None, t(5))
            .await
            .unwrap(),
        2
    );
    assert!(
        store
            .check_token(hash(9), TokenPurpose::Setup, t(6), false)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn the_audit_log_appends_and_filters() {
    let store = memory().await;
    let alice = UserId(1);
    store
        .append_audit(
            NewAudit::new(t(0), Actor::Host, "user.create")
                .from("cli")
                .on("user:alice".into()),
        )
        .await
        .unwrap();
    store
        .append_audit(
            NewAudit::new(t(1), Actor::User(alice), "login.ok")
                .by("alice")
                .from("192.0.2.10"),
        )
        .await
        .unwrap();
    store
        .append_audit(
            NewAudit::new(t(2), Actor::User(alice), "server.stop")
                .by("alice")
                .on("server:3".into())
                .with(serde_json::json!({ "slug": "alpha" })),
        )
        .await
        .unwrap();
    store
        .append_audit(NewAudit::new(t(3), Actor::Public, "login.failed").from("198.51.100.4"))
        .await
        .unwrap();

    let all = store
        .audit(AuditQuery {
            limit: 10,
            ..AuditQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(
        all.iter().map(|a| a.action.as_str()).collect::<Vec<_>>(),
        ["login.failed", "server.stop", "login.ok", "user.create"]
    );
    assert_eq!(all[1].detail["slug"], "alpha");
    assert_eq!(all[3].actor, Actor::Host);
    let default_page = store.audit(AuditQuery::default()).await.unwrap();
    assert_eq!(default_page.len(), 4, "a limit of 0 means the default page");

    let logins = store
        .audit(AuditQuery {
            action_prefix: Some("login.".into()),
            limit: 10,
            ..AuditQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(logins.len(), 2);
    let by_alice = store
        .audit(AuditQuery {
            user: Some(alice),
            limit: 10,
            ..AuditQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(by_alice.len(), 2);
    let older = store
        .audit(AuditQuery {
            before_id: Some(all[1].id),
            limit: 1,
            ..AuditQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(older[0].action, "login.ok");
}
