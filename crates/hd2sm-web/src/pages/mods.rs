//! The Mods page (`mods.manage`): the library with every version, uploading a new version, editing a
//! mod's details and removing versions. Changes go through the JSON API (`admin::mods`).

use std::sync::Arc;

use askama::Template;
use axum::extract::State;
use axum::response::Response;
use hd2sm_core::mods::ClientPackage;
use hd2sm_core::rbac::{On, Permission};

use super::format::{bytes, when};
use super::{PageMeta, Viewer, error_page, render};
use crate::admin::Admin;

pub(crate) struct VersionRow {
    pub version: String,
    pub files: u64,
    pub size: String,
    /// What the files are: "maps/ (120), mpmaplist.txt".
    pub contents: String,
    pub client: String,
    pub client_link: Option<String>,
    pub executable: Vec<String>,
    pub notes: String,
    pub added: String,
    pub added_by: String,
}

pub(crate) struct ModRow {
    pub slug: String,
    pub name: String,
    pub description: String,
    pub author: String,
    pub homepage: String,
    pub versions: Vec<VersionRow>,
}

#[derive(Template)]
#[template(path = "mods.html")]
struct ModsPage {
    page: PageMeta,
    rows: Vec<ModRow>,
    library: bool,
    max_upload_mb: u64,
}

fn contents(top: &[(String, usize)]) -> String {
    let mut parts: Vec<String> = top
        .iter()
        .take(6)
        .map(|(name, count)| {
            if name.ends_with('/') {
                format!("{name} ({count})")
            } else {
                name.clone()
            }
        })
        .collect();
    if top.len() > 6 {
        parts.push(format!("… {} more", top.len() - 6));
    }
    parts.join(", ")
}

pub(crate) async fn mods_page(State(admin): State<Arc<Admin>>, me: Viewer) -> Response {
    if let Err(error) = me.require(Permission::ModsManage, On::Installation) {
        return error_page(Some(&me), error);
    }
    let views = match crate::admin::mods::views(&admin).await {
        Ok(views) => views,
        Err(error) => return error_page(Some(&me), error),
    };
    let rows = views
        .into_iter()
        .map(|m| ModRow {
            slug: m.slug,
            name: m.info.name,
            description: m.info.description,
            author: m.info.author,
            homepage: m.info.homepage.unwrap_or_default(),
            versions: m
                .versions
                .into_iter()
                .map(|v| VersionRow {
                    contents: contents(&v.top_level),
                    client_link: match &v.client {
                        ClientPackage::Url { url } => Some(url.clone()),
                        _ => None,
                    },
                    client: match &v.client {
                        ClientPackage::Url { .. } => "a link".to_owned(),
                        other => other.label(),
                    },
                    version: v.version,
                    files: v.files,
                    size: bytes(v.bytes),
                    executable: v.executable,
                    notes: v.notes,
                    added: when(v.added_at),
                    added_by: v.added_by,
                })
                .collect(),
        })
        .collect();
    render(&ModsPage {
        page: PageMeta::signed_in(&me, "Mods", "/admin/mods"),
        rows,
        library: admin.mod_library().is_some(),
        max_upload_mb: admin.config().max_upload_bytes / 1024 / 1024,
    })
}
