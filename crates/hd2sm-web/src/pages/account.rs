//! Signing in (password, then the TOTP code), first-run setup, set-password links, and the own account
//! (password, TOTP, sessions).

use std::sync::Arc;

use askama::Template;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use hd2sm_store::{SessionStage, StoreError, TokenPurpose};
use serde::Deserialize;

use super::format::{assignment, qr_svg, when};
use super::{AccountViewer, PageMeta, error_page, render};
use crate::admin::{Admin, Pending, session};
use crate::auth::{TotpKey, secret_to_base32, token_hash};
use crate::error::ApiError;

#[derive(Debug, Default, Deserialize)]
pub(crate) struct LoginQuery {
    /// Shown after first-run setup.
    setup: Option<String>,
    /// Shown after a password was set through a link.
    password: Option<String>,
}

#[derive(Template)]
#[template(path = "login.html")]
struct LoginPage {
    page: PageMeta,
    notice: Option<&'static str>,
}

pub(crate) async fn login(
    State(admin): State<Arc<Admin>>,
    headers: HeaderMap,
    Query(query): Query<LoginQuery>,
) -> Response {
    if let Ok(Some(session)) = session::from_cookie(&admin, &headers).await
        && session.stage == SessionStage::Full
    {
        return Redirect::to("/admin/").into_response();
    }
    let notice = if query.setup.is_some() {
        Some("The first admin account is ready. Sign in to set up two-step sign-in.")
    } else if query.password.is_some() {
        Some("Your password is set. Sign in with it.")
    } else {
        None
    };
    render(&LoginPage {
        page: PageMeta::public("Sign in"),
        notice,
    })
}

#[derive(Template)]
#[template(path = "login_totp.html")]
struct TotpStepPage {
    page: PageMeta,
}

/// The second sign-in step; it posts with the waiting session's CSRF token.
pub(crate) async fn login_totp(State(admin): State<Arc<Admin>>, headers: HeaderMap) -> Response {
    match session::from_cookie(&admin, &headers).await {
        Ok(Some(waiting)) if waiting.stage == SessionStage::AwaitingTotp => {
            let mut page = PageMeta::public("Sign in");
            page.csrf = Some(waiting.csrf_token);
            render(&TotpStepPage { page })
        }
        Ok(Some(_)) => Redirect::to("/admin/").into_response(),
        Ok(None) => Redirect::to("/admin/login").into_response(),
        Err(error) => error_page(None, error),
    }
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct TokenQuery {
    token: Option<String>,
}

#[derive(Template)]
#[template(path = "setup.html")]
struct SetupPage {
    page: PageMeta,
    token: String,
    open: bool,
    min: usize,
}

pub(crate) async fn setup(
    State(admin): State<Arc<Admin>>,
    Query(query): Query<TokenQuery>,
) -> Response {
    let open = match admin.store().user_count().await {
        Ok(count) => count == 0,
        Err(error) => return error_page(None, error.into()),
    };
    render(&SetupPage {
        page: PageMeta::public("First-run setup"),
        token: query.token.unwrap_or_default().trim().to_owned(),
        open,
        min: admin.password_min(),
    })
}

#[derive(Template)]
#[template(path = "set_password.html")]
struct SetPasswordPage {
    page: PageMeta,
    token: String,
    /// `None` when the link is wrong, used or expired.
    username: Option<String>,
    min: usize,
}

pub(crate) async fn set_password(
    State(admin): State<Arc<Admin>>,
    Query(query): Query<TokenQuery>,
) -> Response {
    let token = query.token.unwrap_or_default().trim().to_owned();
    let username = if token.is_empty() {
        None
    } else {
        let found = admin
            .store()
            .check_token(
                token_hash(&token),
                TokenPurpose::SetPassword,
                admin.now(),
                false,
            )
            .await;
        match found {
            Ok(Some(record)) => match record.user {
                Some(id) => match admin.store().user(id).await {
                    Ok(user) => Some(user.username),
                    Err(StoreError::NotFound(_)) => None,
                    Err(error) => return error_page(None, error.into()),
                },
                None => None,
            },
            Ok(None) => None,
            Err(error) => return error_page(None, error.into()),
        }
    };
    render(&SetPasswordPage {
        page: PageMeta::public("Set your password"),
        token,
        username,
        min: admin.password_min(),
    })
}

pub(crate) struct SessionRow {
    pub current: bool,
    pub created: String,
    pub last_seen: String,
    pub ip: String,
    pub agent: String,
}

#[derive(Template)]
#[template(path = "account.html")]
struct AccountPage {
    page: PageMeta,
    notice: Option<&'static str>,
    pending: Vec<&'static str>,
    roles: Vec<String>,
    totp_enabled: bool,
    totp_required: bool,
    sessions: Vec<SessionRow>,
    min: usize,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct AccountQuery {
    done: Option<String>,
}

pub(crate) async fn account(
    State(admin): State<Arc<Admin>>,
    me: AccountViewer,
    Query(query): Query<AccountQuery>,
) -> Response {
    let loaded = async {
        let names = super::server_names(admin.store()).await?;
        let sessions = admin.store().sessions_of(me.user.id).await?;
        Ok::<_, ApiError>((names, sessions))
    };
    let (names, sessions) = match loaded.await {
        Ok(found) => found,
        Err(error) => return error_page(Some(&me), error),
    };
    let notice = match query.done.as_deref() {
        Some("password") => Some("Your password is changed. Your other sessions were signed out."),
        Some("totp-off") => Some("Two-step sign-in is off."),
        _ => None,
    };
    let pending = admin
        .pending_all(&me.user)
        .into_iter()
        .map(|p| match p {
            Pending::PasswordChange => "Change your password before going on.",
            Pending::TotpEnrolment => {
                "Installation admins must use two-step sign-in: set it up before going on."
            }
        })
        .collect();
    render(&AccountPage {
        page: PageMeta::signed_in(&me, "Your account", "/admin/account"),
        notice,
        pending,
        roles: me
            .user
            .assignments
            .iter()
            .map(|a| assignment(*a, &names))
            .collect(),
        totp_enabled: me.user.totp_enabled,
        totp_required: admin.totp_required(&me.user),
        sessions: sessions
            .into_iter()
            .map(|s| SessionRow {
                current: s.id_hash == me.session.id_hash,
                created: when(s.created_at),
                last_seen: when(s.last_seen_at),
                ip: s.ip.unwrap_or_default(),
                agent: s.user_agent.unwrap_or_default(),
            })
            .collect(),
        min: admin.password_min(),
    })
}

#[derive(Template)]
#[template(path = "totp.html")]
struct TotpPage {
    page: PageMeta,
    secret: String,
    grouped: String,
    qr: String,
    replacing: bool,
    required: bool,
}

/// TOTP enrolment: a fresh secret as a QR code and as text. Nothing is stored until the form sends it
/// back with a code from the app (`POST /admin/api/me/totp`).
pub(crate) async fn totp(State(admin): State<Arc<Admin>>, me: AccountViewer) -> Response {
    let secret = TotpKey::generate();
    let url = TotpKey::new(
        secret.clone(),
        &me.user.username,
        &admin.config().totp_issuer,
    )
    .and_then(|key| key.url());
    let url = match url {
        Ok(url) => url,
        Err(error) => return error_page(Some(&me), ApiError::internal(error)),
    };
    let text = secret_to_base32(&secret);
    let grouped = text
        .as_bytes()
        .chunks(4)
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .collect::<Vec<_>>()
        .join(" ");
    render(&TotpPage {
        page: PageMeta::signed_in(&me, "Two-step sign-in", "/admin/account"),
        secret: text,
        grouped,
        qr: qr_svg(&url).unwrap_or_default(),
        replacing: me.user.totp_enabled,
        required: admin.totp_required(&me.user),
    })
}
