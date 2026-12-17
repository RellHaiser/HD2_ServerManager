//! Signing in and out, first-run setup, set-password links, re-authentication, and the user's own
//! account (password, TOTP, sessions).
//!
//! Failed sign-ins answer the same whatever went wrong (unknown user, wrong password, disabled account),
//! take about as long, are throttled per address and per username, and are audited with the reason but
//! never the password.

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use hd2sm_core::model::{Actor, UserId};
use hd2sm_core::rbac::{self, Assignment, On, Permission, PermissionLevel};
use hd2sm_store::users::check_username;
use hd2sm_store::{
    NewAudit, SessionStage, Store, StoreError, TokenPurpose, TokenRecord, UserRecord,
};
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::session::{self, AnySession, AwaitingTotp, Client, CurrentUser, Issued, SignedIn};
use super::{Admin, Pending};
use crate::auth::{
    PASSWORD_MAX, TotpKey, check_password, hash_password, new_token, secret_from_base32,
    secret_to_base32, token_hash, verify_password, verify_password_dummy,
};
use crate::error::{ApiError, ApiResult};

/// How long the first-run setup token works.
pub const SETUP_VALID: SignedDuration = SignedDuration::from_hours(1);
/// How long a set-password link works.
pub const LINK_VALID: SignedDuration = SignedDuration::from_hours(24);

/// On a database without accounts: voids earlier setup tokens and returns a new one, valid for
/// [`SETUP_VALID`]. `None` once any account exists.
pub async fn issue_setup_token(
    store: &Store,
    now: Timestamp,
) -> Result<Option<String>, StoreError> {
    if store.user_count().await? > 0 {
        return Ok(None);
    }
    store.void_tokens(TokenPurpose::Setup, None, now).await?;
    let token = new_token();
    let expires = now
        .checked_add(SETUP_VALID)
        .map_err(|e| StoreError::Invalid(e.to_string()))?;
    store
        .create_token(token_hash(&token), TokenPurpose::Setup, None, now, expires)
        .await?;
    Ok(Some(token))
}

/// A new one-time token to set `user`'s password, valid for [`LINK_VALID`]; older ones stop working.
pub async fn issue_password_link(
    store: &Store,
    user: UserId,
    now: Timestamp,
) -> Result<String, StoreError> {
    store
        .void_tokens(TokenPurpose::SetPassword, Some(user), now)
        .await?;
    let token = new_token();
    let expires = now
        .checked_add(LINK_VALID)
        .map_err(|e| StoreError::Invalid(e.to_string()))?;
    store
        .create_token(
            token_hash(&token),
            TokenPurpose::SetPassword,
            Some(user),
            now,
            expires,
        )
        .await?;
    Ok(token)
}

/// The admin site's page for a set-password token (served from step 2d).
pub fn password_link_path(token: &str) -> String {
    format!("/admin/set-password?token={token}")
}

/// The admin site's first-run page for a setup token (served from step 2d).
pub fn setup_path(token: &str) -> String {
    format!("/admin/setup?token={token}")
}

/// An account as the API shows it (never the password hash or TOTP secret).
#[derive(Debug, Clone, Serialize)]
pub struct UserView {
    pub id: UserId,
    pub username: String,
    pub has_password: bool,
    pub totp_enabled: bool,
    pub disabled: bool,
    pub must_change_password: bool,
    pub roles: Vec<Assignment>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl From<&UserRecord> for UserView {
    fn from(user: &UserRecord) -> Self {
        Self {
            id: user.id,
            username: user.username.clone(),
            has_password: user.has_password(),
            totp_enabled: user.totp_enabled,
            disabled: user.disabled,
            must_change_password: user.must_change_password,
            roles: user.assignments.clone(),
            created_at: user.created_at,
            updated_at: user.updated_at,
        }
    }
}

/// The throttle key for a username (bounded: it comes from the request).
fn user_key(username: &str) -> String {
    let name: String = username.chars().take(64).collect();
    format!("user:{}", name.to_lowercase())
}

/// A username from a request, cut for the audit log.
fn audit_name(username: &str) -> String {
    username.chars().take(64).collect()
}

/// At most this many Argon2 runs at once: each takes about 19 MiB and a core for tens of milliseconds, so
/// a flood of sign-ins waits its turn instead of exhausting memory (security review A2).
static ARGON2_TURNS: LazyLock<tokio::sync::Semaphore> =
    LazyLock::new(|| tokio::sync::Semaphore::new(4));

/// The throttle key for a signed-in user re-entering their password: not the sign-in key, so someone
/// who only knows the username cannot lock a signed-in admin out of sudo (security review A5).
fn reauth_key(user: UserId) -> String {
    format!("reauth:{user:?}")
}

/// Checks a password on the blocking pool, one of [`ARGON2_TURNS`] at a time. The throttle is checked
/// again once it is this request's turn, so failures recorded while it waited count (many requests sent
/// at once do not all get past the first check). Without a hash, or for an over-long password, a dummy
/// check takes the same time and fails.
async fn password_matches(
    admin: &Admin,
    keys: &[&str],
    hash: Option<String>,
    password: String,
) -> ApiResult<bool> {
    let _turn = ARGON2_TURNS.acquire().await.map_err(ApiError::internal)?;
    admin.throttled(keys)?;
    Ok(tokio::task::spawn_blocking(move || match hash {
        Some(hash) if password.chars().count() <= PASSWORD_MAX => verify_password(&hash, &password),
        _ => {
            let cut: String = password.chars().take(PASSWORD_MAX).collect();
            verify_password_dummy(&cut);
            false
        }
    })
    .await
    .unwrap_or(false))
}

/// Checks the policy and hashes on the blocking pool.
async fn new_password_hash(admin: &Admin, password: String, username: &str) -> ApiResult<String> {
    check_password(&password, username, admin.password_min()).map_err(ApiError::bad_request)?;
    let _turn = ARGON2_TURNS.acquire().await.map_err(ApiError::internal)?;
    tokio::task::spawn_blocking(move || hash_password(&password))
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::internal)
}

/// Whether `code` is the user's current TOTP code, used for the first time.
async fn totp_matches(admin: &Admin, user: &UserRecord, code: &str) -> ApiResult<bool> {
    let Some(secret) = admin.store().totp_secret(user.id).await? else {
        return Ok(false);
    };
    let key = TotpKey::new(secret, &user.username, &admin.config().totp_issuer)
        .map_err(ApiError::internal)?;
    match key.check(code, admin.now()) {
        Some(step) => Ok(admin.store().use_totp_step(user.id, step).await?),
        None => Ok(false),
    }
}

/// The signed-in user re-entering their password (throttled like a sign-in).
async fn confirm_password(admin: &Admin, me: &SignedIn, password: String) -> ApiResult<()> {
    let ip_key = me.client.throttle_key();
    let user_key = reauth_key(me.user.id);
    admin.throttled(&[&ip_key, &user_key])?;
    if password_matches(
        admin,
        &[&ip_key, &user_key],
        me.user.password_hash.clone(),
        password,
    )
    .await?
    {
        admin.succeeded(&user_key);
        Ok(())
    } else {
        admin.failed(&[&ip_key, &user_key]);
        admin
            .audit(
                me.audit(admin.now(), "account.reauth_failed")
                    .with(json!({ "reason": "wrong password" })),
            )
            .await;
        Err(ApiError::forbidden("wrong password").with_code("wrong_password"))
    }
}

/// A new session id and CSRF token for the signed-in user (after a privilege change).
async fn rotate(admin: &Admin, me: &SignedIn) -> ApiResult<Issued> {
    session::issue(
        admin,
        me.user.id,
        SessionStage::Full,
        &me.client,
        Some(me.session.id_hash),
    )
    .await
}

#[derive(Deserialize)]
pub struct LoginBody {
    username: String,
    password: String,
}

pub async fn login(
    State(admin): State<Arc<Admin>>,
    client: Client,
    headers: HeaderMap,
    Json(body): Json<LoginBody>,
) -> ApiResult<Response> {
    let ip_key = client.throttle_key();
    let user_key = user_key(&body.username);
    admin.throttled(&[&ip_key, &user_key])?;
    let user = match check_username(&body.username) {
        Ok(()) => admin.store().user_by_name(body.username.clone()).await?,
        Err(_) => None,
    };
    let hash = user.as_ref().and_then(|u| u.password_hash.clone());
    let right = password_matches(&admin, &[&ip_key, &user_key], hash, body.password).await?;
    let refusal = match &user {
        None => Some("unknown user"),
        Some(u) if !u.has_password() => Some("no password set yet"),
        Some(_) if !right => Some("wrong password"),
        Some(u) if u.disabled => Some("account disabled"),
        Some(_) => None,
    };
    let now = admin.now();
    let Some(user) = user.filter(|_| refusal.is_none()) else {
        admin.failed(&[&ip_key, &user_key]);
        admin
            .audit(
                NewAudit::new(now, Actor::Public, "login.failed")
                    .by(&audit_name(&body.username))
                    .from(&client.source())
                    .with(json!({ "reason": refusal })),
            )
            .await;
        return Err(
            ApiError::unauthorized("wrong username or password").with_code("wrong_credentials")
        );
    };
    // With TOTP the account's failures are cleared only once the code is right too: a known password must
    // not reset the count of guesses at the code (security review A1).
    if !user.totp_enabled {
        admin.succeeded(&user_key);
    }
    if let Some(previous) = session::from_cookie(&admin, &headers).await? {
        admin.store().delete_session(previous.id_hash).await?;
    }
    if user.totp_enabled {
        let issued =
            session::issue(&admin, user.id, SessionStage::AwaitingTotp, &client, None).await?;
        return Ok(issued.reply(StatusCode::OK, json!({})));
    }
    let issued = session::issue(&admin, user.id, SessionStage::Full, &client, None).await?;
    admin
        .audit(
            NewAudit::new(now, Actor::User(user.id), "login")
                .by(&user.username)
                .from(&client.source())
                .with(json!({ "totp": false })),
        )
        .await;
    Ok(issued.reply(
        StatusCode::OK,
        json!({ "requires": admin.pending_all(&user) }),
    ))
}

#[derive(Deserialize)]
pub struct CodeBody {
    code: String,
}

pub async fn login_totp(
    State(admin): State<Arc<Admin>>,
    awaiting: AwaitingTotp,
    Json(body): Json<CodeBody>,
) -> ApiResult<Response> {
    let user = admin.store().user(awaiting.session.user).await?;
    let ip_key = awaiting.client.throttle_key();
    let user_key = user_key(&user.username);
    admin.throttled(&[&ip_key, &user_key])?;
    let now = admin.now();
    if user.disabled {
        admin
            .store()
            .delete_session(awaiting.session.id_hash)
            .await?;
        return Err(
            ApiError::unauthorized("wrong username or password").with_code("wrong_credentials")
        );
    }
    if !totp_matches(&admin, &user, &body.code).await? {
        admin.failed(&[&ip_key, &user_key]);
        admin
            .audit(
                NewAudit::new(now, Actor::Public, "login.failed")
                    .by(&user.username)
                    .from(&awaiting.client.source())
                    .with(json!({ "reason": "wrong TOTP code" })),
            )
            .await;
        return Err(ApiError::unauthorized("wrong code").with_code("wrong_code"));
    }
    admin.succeeded(&user_key);
    let issued = session::issue(
        &admin,
        user.id,
        SessionStage::Full,
        &awaiting.client,
        Some(awaiting.session.id_hash),
    )
    .await?;
    admin
        .audit(
            NewAudit::new(now, Actor::User(user.id), "login")
                .by(&user.username)
                .from(&awaiting.client.source())
                .with(json!({ "totp": true })),
        )
        .await;
    Ok(issued.reply(
        StatusCode::OK,
        json!({ "requires": admin.pending_all(&user) }),
    ))
}

pub async fn logout(State(admin): State<Arc<Admin>>, any: AnySession) -> ApiResult<Response> {
    if let Some(session) = any.session {
        admin.store().delete_session(session.id_hash).await?;
        if session.stage == SessionStage::Full
            && let Ok(user) = admin.store().user(session.user).await
        {
            admin
                .audit(
                    NewAudit::new(admin.now(), Actor::User(user.id), "logout")
                        .by(&user.username)
                        .from(&any.client.source()),
                )
                .await;
        }
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    response
        .headers_mut()
        .insert(header::SET_COOKIE, session::clear_cookie());
    Ok(response)
}

/// Effective permissions, for showing only the buttons that work.
#[derive(Debug, Serialize)]
pub struct PermissionsView {
    /// Installation and moderation permissions.
    pub installation: Vec<Permission>,
    /// Server permissions held on every server.
    pub every_server: Vec<Permission>,
    /// Server permissions per visible server (by URL name).
    pub servers: BTreeMap<String, Vec<Permission>>,
}

#[derive(Debug, Serialize)]
pub struct SessionView {
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
    pub idle_ends_at: Timestamp,
    pub sudo_until: Option<Timestamp>,
}

#[derive(Debug, Serialize)]
pub struct MeView {
    pub user: UserView,
    pub requires: Vec<Pending>,
    pub permissions: PermissionsView,
    pub csrf_token: String,
    pub session: SessionView,
}

fn allowed(assignments: &[Assignment], server_level: bool, on: On) -> Vec<Permission> {
    Permission::ALL
        .into_iter()
        .filter(|p| (p.level() == PermissionLevel::Server) == server_level)
        .filter(|p| rbac::is_allowed(assignments, *p, on))
        .collect()
}

pub async fn me(State(admin): State<Arc<Admin>>, me: SignedIn) -> ApiResult<Json<MeView>> {
    let assignments = me.assignments();
    let visibility = me.visibility();
    let servers = admin
        .store()
        .servers()
        .await?
        .into_iter()
        .filter(|s| visibility.includes(s.id))
        .map(|s| {
            (
                s.settings.slug,
                allowed(assignments, true, On::Server(s.id)),
            )
        })
        .collect();
    let session = &me.session;
    Ok(Json(MeView {
        user: UserView::from(&me.user),
        requires: admin.pending_all(&me.user),
        permissions: PermissionsView {
            installation: allowed(assignments, false, On::Installation),
            every_server: allowed(assignments, true, On::EveryServer),
            servers,
        },
        csrf_token: session.csrf_token.clone(),
        session: SessionView {
            created_at: session.created_at,
            expires_at: session.expires_at,
            idle_ends_at: session::later(session.last_seen_at, session::IDLE)?
                .min(session.expires_at),
            sudo_until: session.sudo_until,
        },
    }))
}

#[derive(Deserialize)]
pub struct PasswordChange {
    current: String,
    new: String,
}

/// Changes the own password; ends every other session of the account.
pub async fn change_password(
    State(admin): State<Arc<Admin>>,
    me: SignedIn,
    Json(body): Json<PasswordChange>,
) -> ApiResult<Response> {
    confirm_password(&admin, &me, body.current).await?;
    let hash = new_password_hash(&admin, body.new, &me.user.username).await?;
    let now = admin.now();
    admin
        .store()
        .set_password_hash(me.user.id, hash, false, now)
        .await?;
    admin
        .store()
        .void_tokens(TokenPurpose::SetPassword, Some(me.user.id), now)
        .await?;
    let issued = rotate(&admin, &me).await?;
    let ended = admin
        .store()
        .delete_sessions_of(me.user.id, Some(issued.id_hash))
        .await?;
    admin
        .audit(
            me.audit(now, "account.password")
                .with(json!({ "other_sessions_ended": ended })),
        )
        .await;
    let user = admin.store().user(me.user.id).await?;
    Ok(issued.reply(
        StatusCode::OK,
        json!({ "other_sessions_ended": ended, "requires": admin.pending_all(&user) }),
    ))
}

#[derive(Debug, Serialize)]
pub struct NewTotp {
    /// For typing into an authenticator app.
    pub secret: String,
    /// `otpauth://` URL, for a QR code.
    pub url: String,
}

/// A fresh secret to set up an authenticator app with. Nothing is stored until `POST /admin/api/me/totp`
/// sends it back with a code it produced.
pub async fn new_totp(State(admin): State<Arc<Admin>>, me: SignedIn) -> ApiResult<Json<NewTotp>> {
    let secret = TotpKey::generate();
    let key = TotpKey::new(
        secret.clone(),
        &me.user.username,
        &admin.config().totp_issuer,
    )
    .map_err(ApiError::internal)?;
    Ok(Json(NewTotp {
        secret: secret_to_base32(&secret),
        url: key.url().map_err(ApiError::internal)?,
    }))
}

#[derive(Deserialize)]
pub struct EnableTotp {
    /// A code from the current device, when moving to a new one.
    #[serde(default)]
    current_code: Option<String>,
    secret: String,
    code: String,
    password: String,
}

/// Turns TOTP on (or moves it to a new device).
pub async fn enable_totp(
    State(admin): State<Arc<Admin>>,
    me: SignedIn,
    Json(body): Json<EnableTotp>,
) -> ApiResult<Response> {
    confirm_password(&admin, &me, body.password).await?;
    if me.user.totp_enabled {
        // Moving to a new device takes a code from the current one: a stolen session and the password
        // must not be enough to swap in another second factor (security review A9).
        let current = body.current_code.as_deref().unwrap_or_default();
        if !totp_matches(&admin, &me.user, current).await? {
            return Err(wrong_current_code(&admin, &me).await);
        }
    }
    let secret = secret_from_base32(&body.secret)
        .filter(|s| s.len() >= 16)
        .ok_or_else(|| {
            ApiError::bad_request("that is not a secret from GET /admin/api/me/totp/new")
        })?;
    let key = TotpKey::new(
        secret.clone(),
        &me.user.username,
        &admin.config().totp_issuer,
    )
    .map_err(ApiError::internal)?;
    let now = admin.now();
    let step = key.check(&body.code, now).ok_or_else(|| {
        ApiError::bad_request(
            "the code does not match: check the app's entry and that the device's clock is right",
        )
        .with_code("wrong_code")
    })?;
    admin
        .store()
        .set_totp_secret(me.user.id, Some(secret), now)
        .await?;
    admin.store().use_totp_step(me.user.id, step).await?;
    let issued = rotate(&admin, &me).await?;
    let ended = admin
        .store()
        .delete_sessions_of(me.user.id, Some(issued.id_hash))
        .await?;
    admin
        .audit(me.audit(now, "account.totp_enable").with(json!({
            "replaced": me.user.totp_enabled,
            "other_sessions_ended": ended,
        })))
        .await;
    let user = admin.store().user(me.user.id).await?;
    Ok(issued.reply(
        StatusCode::OK,
        json!({ "requires": admin.pending_all(&user) }),
    ))
}

#[derive(Deserialize)]
pub struct DisableTotp {
    password: String,
    /// A code from the device being turned off.
    #[serde(default)]
    code: String,
}

/// A wrong code from the current device while changing TOTP: counted and audited like a wrong password.
async fn wrong_current_code(admin: &Admin, me: &SignedIn) -> ApiError {
    let ip_key = me.client.throttle_key();
    let user_key = reauth_key(me.user.id);
    admin.failed(&[&ip_key, &user_key]);
    admin
        .audit(
            me.audit(admin.now(), "account.reauth_failed")
                .with(json!({ "reason": "wrong TOTP code" })),
        )
        .await;
    ApiError::forbidden("the code from your current device is wrong").with_code("wrong_code")
}

pub async fn disable_totp(
    State(admin): State<Arc<Admin>>,
    me: SignedIn,
    Json(body): Json<DisableTotp>,
) -> ApiResult<Response> {
    if !me.user.totp_enabled {
        return Err(ApiError::conflict("TOTP is not set up"));
    }
    if admin.totp_required(&me.user) {
        return Err(ApiError::conflict(
            "installation admins must keep TOTP; set up a new device instead (POST /admin/api/me/totp)",
        ));
    }
    confirm_password(&admin, &me, body.password).await?;
    if !totp_matches(&admin, &me.user, &body.code).await? {
        return Err(wrong_current_code(&admin, &me).await);
    }
    let now = admin.now();
    admin.store().set_totp_secret(me.user.id, None, now).await?;
    let issued = rotate(&admin, &me).await?;
    let ended = admin
        .store()
        .delete_sessions_of(me.user.id, Some(issued.id_hash))
        .await?;
    admin
        .audit(
            me.audit(now, "account.totp_disable")
                .with(json!({ "other_sessions_ended": ended })),
        )
        .await;
    Ok(issued.reply(StatusCode::OK, json!({})))
}

#[derive(Deserialize)]
pub struct SudoBody {
    password: String,
    #[serde(default)]
    code: Option<String>,
}

/// Re-authentication: password (and TOTP code, if set up) again. User management then works for
/// [`session::SUDO`].
pub async fn sudo(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Json(body): Json<SudoBody>,
) -> ApiResult<Response> {
    confirm_password(&admin, &me, body.password).await?;
    let now = admin.now();
    if me.user.totp_enabled
        && !totp_matches(&admin, &me.user, body.code.as_deref().unwrap_or("")).await?
    {
        let ip_key = me.client.throttle_key();
        admin.failed(&[&ip_key, &user_key(&me.user.username)]);
        admin
            .audit(
                me.audit(now, "account.reauth_failed")
                    .with(json!({ "reason": "wrong TOTP code" })),
            )
            .await;
        return Err(ApiError::forbidden("wrong code").with_code("wrong_code"));
    }
    let issued = rotate(&admin, &me).await?;
    let until = session::later(now, session::SUDO)?;
    admin
        .store()
        .set_session_sudo(issued.id_hash, until)
        .await?;
    admin.audit(me.audit(now, "account.sudo")).await;
    Ok(issued.reply(StatusCode::OK, json!({ "sudo_until": until })))
}

#[derive(Debug, Serialize)]
pub struct SessionInfo {
    pub current: bool,
    pub stage: SessionStage,
    pub created_at: Timestamp,
    pub last_seen_at: Timestamp,
    pub expires_at: Timestamp,
    pub ip: Option<String>,
    pub user_agent: Option<String>,
}

pub async fn sessions(
    State(admin): State<Arc<Admin>>,
    me: SignedIn,
) -> ApiResult<Json<Vec<SessionInfo>>> {
    Ok(Json(
        admin
            .store()
            .sessions_of(me.user.id)
            .await?
            .into_iter()
            .map(|s| SessionInfo {
                current: s.id_hash == me.session.id_hash,
                stage: s.stage,
                created_at: s.created_at,
                last_seen_at: s.last_seen_at,
                expires_at: s.expires_at,
                ip: s.ip,
                user_agent: s.user_agent,
            })
            .collect(),
    ))
}

pub async fn sign_out_others(
    State(admin): State<Arc<Admin>>,
    me: SignedIn,
) -> ApiResult<Json<serde_json::Value>> {
    let ended = admin
        .store()
        .delete_sessions_of(me.user.id, Some(me.session.id_hash))
        .await?;
    admin
        .audit(
            me.audit(admin.now(), "account.sign_out_others")
                .with(json!({ "ended": ended })),
        )
        .await;
    Ok(Json(json!({ "ended": ended })))
}

/// Whether first-run setup is open (no accounts yet).
pub async fn setup_state(State(admin): State<Arc<Admin>>) -> ApiResult<Json<serde_json::Value>> {
    let open = admin.store().user_count().await? == 0;
    Ok(Json(json!({ "open": open })))
}

#[derive(Deserialize)]
pub struct SetupBody {
    token: String,
    username: String,
    password: String,
}

/// First run: the holder of the setup token creates the first installation admin, who then signs in
/// (and sets up TOTP).
pub async fn setup(
    State(admin): State<Arc<Admin>>,
    client: Client,
    Json(body): Json<SetupBody>,
) -> ApiResult<(StatusCode, Json<UserView>)> {
    let ip_key = client.throttle_key();
    admin.throttled(&[&ip_key])?;
    if admin.store().user_count().await? > 0 {
        return Err(ApiError::conflict("setup is done: sign in instead").with_code("setup_done"));
    }
    let now = admin.now();
    let hash = token_hash(body.token.trim());
    let bad_token = || {
        ApiError::unauthorized(
            "the setup token is wrong or expired (restarting hd2sm prints a new one)",
        )
        .with_code("bad_token")
    };
    if admin
        .store()
        .check_token(hash, TokenPurpose::Setup, now, false)
        .await?
        .is_none()
    {
        admin.failed(&[&ip_key]);
        admin
            .audit(NewAudit::new(now, Actor::Public, "setup.failed").from(&client.source()))
            .await;
        return Err(bad_token());
    }
    check_username(&body.username)?;
    let password_hash = new_password_hash(&admin, body.password, &body.username).await?;
    if admin
        .store()
        .check_token(hash, TokenPurpose::Setup, now, true)
        .await?
        .is_none()
    {
        return Err(bad_token());
    }
    let user = admin
        .store()
        .create_user(body.username, vec![Assignment::installation_admin()], now)
        .await?;
    admin
        .store()
        .set_password_hash(user.id, password_hash, false, now)
        .await?;
    admin
        .store()
        .void_tokens(TokenPurpose::Setup, None, now)
        .await?;
    if let Some(path) = &admin.config().setup_token_file {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => tracing::warn!("cannot delete {}: {error}", path.display()),
        }
    }
    let user = admin.store().user(user.id).await?;
    admin
        .audit(
            NewAudit::new(now, Actor::User(user.id), "setup")
                .by(&user.username)
                .from(&client.source())
                .on(format!("user:{}", user.username)),
        )
        .await;
    Ok((StatusCode::CREATED, Json(UserView::from(&user))))
}

#[derive(Deserialize)]
pub struct TokenQuery {
    token: String,
}

/// The token's account, if the token is valid (and, with `consume`, uses it up).
async fn link_user(
    admin: &Admin,
    client: &Client,
    token: &str,
    consume: bool,
) -> ApiResult<(TokenRecord, UserRecord)> {
    let found = admin
        .store()
        .check_token(
            token_hash(token.trim()),
            TokenPurpose::SetPassword,
            admin.now(),
            consume,
        )
        .await?;
    let user = match found.as_ref().and_then(|t| t.user) {
        Some(id) => match admin.store().user(id).await {
            Ok(user) => Some(user),
            Err(StoreError::NotFound(_)) => None,
            Err(error) => return Err(error.into()),
        },
        None => None,
    };
    match (found, user) {
        (Some(token), Some(user)) => Ok((token, user)),
        _ => {
            admin.failed(&[&client.throttle_key()]);
            Err(ApiError::not_found(
                "this link is wrong, used or expired: ask an admin for a new one",
            )
            .with_code("bad_token"))
        }
    }
}

pub async fn password_link(
    State(admin): State<Arc<Admin>>,
    client: Client,
    Query(query): Query<TokenQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    admin.throttled(&[&client.throttle_key()])?;
    let (token, user) = link_user(&admin, &client, &query.token, false).await?;
    Ok(Json(
        json!({ "username": user.username, "expires_at": token.expires_at }),
    ))
}

#[derive(Deserialize)]
pub struct SetPasswordBody {
    token: String,
    password: String,
}

/// Sets the password through a one-time link; ends the account's sessions.
pub async fn set_password(
    State(admin): State<Arc<Admin>>,
    client: Client,
    Json(body): Json<SetPasswordBody>,
) -> ApiResult<StatusCode> {
    admin.throttled(&[&client.throttle_key()])?;
    let (_, user) = link_user(&admin, &client, &body.token, false).await?;
    let hash = new_password_hash(&admin, body.password, &user.username).await?;
    let (_, user) = link_user(&admin, &client, &body.token, true).await?;
    let now = admin.now();
    admin
        .store()
        .set_password_hash(user.id, hash, false, now)
        .await?;
    let ended = admin.store().delete_sessions_of(user.id, None).await?;
    admin
        .audit(
            NewAudit::new(now, Actor::User(user.id), "account.password_set")
                .by(&user.username)
                .from(&client.source())
                .with(json!({ "via": "link", "sessions_ended": ended })),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}
