//! The Base installs page: what `hd2sm base` registered (read-only here).

use std::sync::Arc;

use askama::Template;
use axum::extract::State;
use axum::response::Response;
use hd2sm_core::rbac::{On, Permission};

use super::format::{bytes, when};
use super::{PageMeta, Viewer, error_page, render};
use crate::admin::Admin;

/// A server without a known build: off Windows it is the port's, which needs none.
const UNKNOWN_BUILD: &str = if cfg!(windows) {
    "build not recognised"
} else {
    "the port's server"
};

pub(crate) struct BaseRow {
    pub name: String,
    pub path: String,
    pub files: u64,
    pub size: String,
    pub protected: bool,
    /// (exe file, build or note)
    pub exes: Vec<(String, String)>,
    pub scanned: String,
}

#[derive(Template)]
#[template(path = "base_installs.html")]
struct BasePage {
    page: PageMeta,
    rows: Vec<BaseRow>,
}

pub(crate) async fn base_installs(State(admin): State<Arc<Admin>>, me: Viewer) -> Response {
    if let Err(error) = me.require(Permission::InstallBaseInstalls, On::Installation) {
        return error_page(Some(&me), error);
    }
    let bases = match admin.store().base_installs().await {
        Ok(bases) => bases,
        Err(error) => return error_page(Some(&me), error.into()),
    };
    render(&BasePage {
        page: PageMeta::signed_in(&me, "Base installs", "/admin/base-installs"),
        rows: bases
            .into_iter()
            .map(|b| BaseRow {
                name: b.name,
                path: b.path.display().to_string(),
                files: b.files,
                size: bytes(b.bytes),
                protected: b.protected,
                exes: b
                    .exes
                    .into_iter()
                    .map(|e| {
                        (
                            e.file,
                            e.build
                                .map_or(UNKNOWN_BUILD.to_owned(), |b| format!("build {b}")),
                        )
                    })
                    .collect(),
                scanned: when(b.scanned_at),
            })
            .collect(),
    })
}
