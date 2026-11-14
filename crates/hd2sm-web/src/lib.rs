//! Web layer (`docs/02-plan.md` §10–§13).
//!
//! Two routers on separate listeners by default: the authenticated admin UI/API (TLS always, sessions,
//! CSRF, RBAC on every route and SSE stream, audit log) and the public site (no session, reads snapshots
//! only, rate limited). Pages are server-rendered with askama; htmx and uPlot are vendored and embedded.
//!
//! - [`admin`] — the admin JSON API: sign-in with TOTP, sessions, CSRF and `Origin` checks, security
//!   headers, first-run setup, RBAC on every route with server scoping, the audit log (Phase 2, step 2b);
//!   its router also serves the admin pages (`pages`: askama + htmx, step 2d).
//! - [`auth`] — password hashing, tokens, TOTP, login throttling.
//! - [`backend`] — what the web layer needs from the running manager.
//! - [`control`] — server and ban actions shared by the admin API and the loopback control API.
//! - [`ban_request`] — a ban as asked for by the CLI or an API.
//! - [`tls`] — the admin listener's certificate: self-signed (made on first run) or provided files.
//! - [`listener`] — serving a router over HTTPS (or plain HTTP behind a proxy) with a graceful stop.
//! - [`live`] — metric series with rollups, and the updates of the scoped event stream.
//! - [`roles`] — role assignments as text (`server_admin@alpha`), for the CLI, the API and the pages.
//!
//! Still to come: the public site with its signed form tokens and rate limits (Phase 5).

#![forbid(unsafe_code)]

pub mod admin;
pub mod auth;
pub mod backend;
pub mod ban_request;
pub mod branding;
pub mod control;
pub mod error;
pub mod instances;
pub mod jobs;
pub mod lifecycle;
pub mod listener;
pub mod live;
pub mod mods;
mod pages;
pub mod prometheus;
pub mod retention;
pub mod roles;
pub mod site;
pub mod tls;

pub use backend::{Backend, BoxFuture, Doctor};
pub use error::{ApiError, ApiResult};
