//! A server's *Public page* tab (`server.public`): listing, description and self-service settings.
//! Changes go through `PUT /admin/api/servers/{slug}/public`.

use std::sync::Arc;

use askama::Template;
use axum::extract::{Path, State};
use axum::response::Response;
use hd2sm_core::public::{Listing, PublicSettings};
use hd2sm_core::rbac::Permission;

use super::{PageMeta, Tabs, Viewer, error_page, render};
use crate::admin::Admin;
use crate::admin::servers::server_for;

#[derive(Template)]
#[template(path = "public_settings.html")]
struct PublicPage {
    page: PageMeta,
    slug: String,
    name: String,
    tabs: Tabs,
    settings: PublicSettings,
    listings: Vec<(&'static str, &'static str, bool)>,
    /// The accent colour field's value.
    accent: String,
}

pub(crate) async fn public_page(
    State(admin): State<Arc<Admin>>,
    me: Viewer,
    Path(slug): Path<String>,
) -> Response {
    let server = match server_for(&admin, &me, &slug, Permission::ServerPublic).await {
        Ok(server) => server,
        Err(error) => return error_page(Some(&me), error),
    };
    let settings = match admin.store().public_settings(server.id).await {
        Ok(settings) => settings,
        Err(error) => return error_page(Some(&me), error.into()),
    };
    let listings = [
        ("listed", Listing::Listed),
        ("unlisted", Listing::Unlisted),
        ("hidden", Listing::Hidden),
    ]
    .into_iter()
    .map(|(value, listing)| (value, listing.label(), listing == settings.listing))
    .collect();
    render(&PublicPage {
        page: PageMeta::signed_in(&me, &server.settings.name, "/admin/"),
        slug: server.settings.slug.clone(),
        name: server.settings.name.clone(),
        tabs: Tabs::of(&me, server.id),
        accent: settings
            .branding
            .accent
            .as_ref()
            .map(|c| c.as_str().to_owned())
            .unwrap_or_default(),
        settings,
        listings,
    })
}
