//! A server's Map list tab (`server.config`): its `mpmaplist.txt` as text, where it comes from, and how it
//! differs from the base install's or mod's. Changes go through `admin::map_list`.

use std::sync::Arc;

use askama::Template;
use axum::extract::{Path, State};
use axum::response::Response;

use super::format::when;
use super::{PageMeta, Tabs, Viewer, error_page, render};
use crate::admin::Admin;
use crate::admin::config::configurable;
use crate::admin::map_list::{MapListView, view};

#[derive(Template)]
#[template(path = "map_list.html")]
struct MapListPage {
    page: PageMeta,
    slug: String,
    name: String,
    tabs: Tabs,
    list: MapListView,
    inherited_from: String,
    saved: String,
}

pub(crate) async fn map_list_page(
    State(admin): State<Arc<Admin>>,
    me: Viewer,
    Path(slug): Path<String>,
) -> Response {
    let server = match configurable(&admin, &me, &slug).await {
        Ok(server) => server,
        Err(error) => return error_page(Some(&me), error),
    };
    let list = match view(&admin, &server).await {
        Ok(list) => list,
        Err(error) => return error_page(Some(&me), error),
    };
    render(&MapListPage {
        page: PageMeta::signed_in(&me, &server.settings.name, "/admin/"),
        slug: server.settings.slug.clone(),
        name: server.settings.name.clone(),
        tabs: Tabs::of(&me, server.id),
        inherited_from: list.inherited_from.clone().unwrap_or_default(),
        saved: match (&list.updated_by, list.updated_at) {
            (Some(by), Some(at)) => format!("saved by {by} on {}", when(at)),
            _ => String::new(),
        },
        list,
    })
}
