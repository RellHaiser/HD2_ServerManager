//! A server's own map list (`docs/02-plan.md` §8.5): its `mpmaplist.txt`, edited by the server's admins.
//!
//! | Method & path | |
//! |---|---|
//! | `GET /admin/api/servers/{slug}/map-list` | the text, whether it is the server's own, the maps by style, what it stands in for and how they differ |
//! | `PUT …/map-list` `{text}` | checks the text by the game's reading rules, keeps it for this server and puts it into the game folder |
//! | `DELETE …/map-list` | back to the mod's or base install's list |
//!
//! All need `server.config` on the server. The list is kept in the database and replaces the base's or a
//! mod's in every later rebuild; in the game folder it is always a file of its own, so the base install and
//! other servers never change with it. The game reads the list when the server starts. Only a server with
//! a built instance has a list of its own: hd2sm does not change folders it did not build.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use hd2sm_core::instance::{FileSource, INSTANCE_GAME_DIR};
use hd2sm_core::maplist::{MapCatalog, parse_mpmaplist};
use hd2sm_core::maplist_check::{MAP_LIST_FILE, catalog_changes, check_map_list};
use hd2sm_core::model::Style;
use hd2sm_core::text::{decode_cp1252, encode_cp1252};
use hd2sm_store::{InstanceRecord, ServerMapList, ServerRecord};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::Admin;
use super::config::configurable;
use super::session::CurrentUser;
use crate::error::{ApiError, ApiResult};
use crate::instances::{Builder, InheritedList, InstanceError, map_warnings, same_or_inside};

/// The largest request: the list itself may be 1 MB, and JSON escapes its quotes and line ends.
pub const BODY_MAX: usize = 3 * 1024 * 1024;

/// Problems named in an error message.
const PROBLEMS_SHOWN: usize = 6;

#[derive(Debug, Clone, Serialize)]
pub struct StyleMaps {
    pub style: &'static str,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct StyleChange {
    pub style: &'static str,
    pub only_here: Vec<String>,
    pub only_there: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MapListView {
    /// The server has a list of its own.
    pub own: bool,
    /// The list in use: the server's own, else the one in its game folder.
    pub text: String,
    pub maps: Vec<StyleMaps>,
    pub updated_by: Option<String>,
    pub updated_at: Option<Timestamp>,
    /// Where the list comes from without one of the server's own ("the base install", "cmp 2.4.8").
    pub inherited_from: Option<String>,
    /// That list is not the one the server's own was saved against.
    pub inherited_changed: bool,
    /// How the maps differ from it (only with a list of its own).
    pub changes: Vec<StyleChange>,
    /// The game folder holds this list (not when the last write failed).
    pub in_place: bool,
    /// Why it cannot be changed, if so.
    pub locked: Option<String>,
    /// Profile rotations with maps the list lacks.
    pub map_warnings: Vec<String>,
}

fn counts(catalog: &MapCatalog) -> Vec<StyleMaps> {
    Style::ALL
        .iter()
        .map(|style| StyleMaps {
            style: style.display_name(),
            count: catalog.maps(*style).len(),
        })
        .collect()
}

fn failed(error: InstanceError) -> ApiError {
    match error {
        InstanceError::Store(error) => error.into(),
        other => ApiError::internal(other),
    }
}

/// The server's instance when it runs from it, and what builds it; else why its list cannot be changed.
async fn editable(
    admin: &Admin,
    server: &ServerRecord,
) -> ApiResult<Result<(Builder, InstanceRecord), String>> {
    let Some(builder) = admin.builder().cloned() else {
        return Ok(Err("this installation cannot build instances".into()));
    };
    let Some(instance) = admin.store().instance(server.id).await? else {
        return Ok(Err(
            "the server has no instance of its own yet: build one on its Instance tab first".into(),
        ));
    };
    if !same_or_inside(
        &server.settings.game_dir,
        &instance.path.join(INSTANCE_GAME_DIR),
    ) {
        return Ok(Err(
            "the server does not run from its instance: rebuild it on its Instance tab first"
                .into(),
        ));
    }
    Ok(Ok((builder, instance)))
}

async fn in_game_folder(server: &ServerRecord) -> Option<Vec<u8>> {
    let path = server.settings.game_dir.join(MAP_LIST_FILE);
    tokio::task::spawn_blocking(move || std::fs::read(path).ok())
        .await
        .ok()
        .flatten()
}

pub(crate) async fn view(admin: &Admin, server: &ServerRecord) -> ApiResult<MapListView> {
    let store = admin.store();
    let own = store.map_list(server.id).await?;
    let placed = in_game_folder(server).await;
    let (inherited, locked) = match editable(admin, server).await? {
        Ok((builder, instance)) => (
            builder
                .inherited_map_list(store, &instance)
                .await
                .map_err(failed)?,
            None,
        ),
        Err(why) => (None, Some(why)),
    };
    let text = match &own {
        Some(own) => own.text.clone(),
        None => placed.as_deref().map(decode_cp1252).unwrap_or_default(),
    };
    let catalog = parse_mpmaplist(&text);
    let changes = match (&own, &inherited) {
        (Some(_), Some(inherited)) => {
            catalog_changes(&catalog, &parse_mpmaplist(&decode_cp1252(&inherited.bytes)))
                .into_iter()
                .map(|(style, only_here, only_there)| StyleChange {
                    style,
                    only_here,
                    only_there,
                })
                .collect()
        }
        _ => Vec::new(),
    };
    Ok(MapListView {
        own: own.is_some(),
        maps: counts(&catalog),
        in_place: match &own {
            Some(own) => placed.as_deref() == Some(encode_cp1252(&own.text).as_slice()),
            None => true,
        },
        inherited_changed: own
            .as_ref()
            .is_some_and(|own| own.stands_for != inherited.as_ref().map(|i| i.sha256.clone())),
        inherited_from: inherited.map(|i| i.source.label()),
        updated_by: own.as_ref().map(|o| o.updated_by.clone()),
        updated_at: own.as_ref().map(|o| o.updated_at),
        changes,
        text,
        locked,
        map_warnings: map_warnings(store, server, &server.settings.game_dir).await?,
    })
}

pub async fn show(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
) -> ApiResult<Json<MapListView>> {
    let server = configurable(&admin, &me, &slug).await?;
    Ok(Json(view(&admin, &server).await?))
}

/// What a change needs: the instance, and no rebuild or check running in its folder.
async fn to_change(
    admin: &Admin,
    server: &ServerRecord,
) -> ApiResult<(Builder, InstanceRecord, Option<InheritedList>)> {
    let (builder, instance) = editable(admin, server).await?.map_err(ApiError::conflict)?;
    if admin.jobs().running(server.id) {
        return Err(ApiError::conflict(
            "a rebuild or check of this server is running: try again when it is done",
        ));
    }
    let inherited = builder
        .inherited_map_list(admin.store(), &instance)
        .await
        .map_err(failed)?;
    Ok((builder, instance, inherited))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MapListBody {
    pub text: String,
}

#[derive(Debug, Serialize)]
pub struct Saved {
    /// `false`: the text was the same as the inherited list, so the server uses that one.
    pub own: bool,
    pub maps: usize,
    pub warnings: Vec<String>,
}

pub async fn save(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
    Json(body): Json<MapListBody>,
) -> ApiResult<Json<Saved>> {
    let server = configurable(&admin, &me, &slug).await?;
    let checked = check_map_list(&body.text).map_err(|problems| {
        let more = problems.len().saturating_sub(PROBLEMS_SHOWN);
        let mut shown: Vec<String> = problems.into_iter().take(PROBLEMS_SHOWN).collect();
        if more > 0 {
            shown.push(format!("and {more} more"));
        }
        ApiError::bad_request(format!(
            "The game could not use this list. {}",
            shown.join("; ")
        ))
        .with_code("bad_map_list")
    })?;
    let (builder, instance, inherited) = to_change(&admin, &server).await?;
    let bytes = checked.bytes();
    if let Some(inherited) = inherited.as_ref().filter(|i| i.bytes == bytes) {
        // The server has no list of its own and needs none: nothing to do.
        if admin.store().map_list(server.id).await?.is_some() {
            let source = inherited.source.clone();
            go_back(&admin, &me, &server, &builder, &instance, bytes, source).await?;
        }
    } else {
        admin
            .store()
            .set_map_list(
                server.id,
                Some(ServerMapList {
                    text: checked.text.clone(),
                    stands_for: inherited.as_ref().map(|i| i.sha256.clone()),
                    updated_by: me.user.username.clone(),
                    updated_at: admin.now(),
                }),
            )
            .await?;
        admin
            .audit(
                me.audit(admin.now(), "server.map_list")
                    .on(format!("server:{slug}"))
                    .with(json!({
                        "maps": checked.catalog.total_maps(),
                        "bytes": bytes.len(),
                    })),
            )
            .await;
        builder
            .place_map_list(admin.store(), &instance, bytes, FileSource::Server)
            .await
            .map_err(not_placed)?;
        return saved(
            &admin,
            &server,
            true,
            checked.catalog.total_maps(),
            checked.notes,
        )
        .await;
    }
    saved(
        &admin,
        &server,
        false,
        checked.catalog.total_maps(),
        checked.notes,
    )
    .await
}

async fn saved(
    admin: &Admin,
    server: &ServerRecord,
    own: bool,
    maps: usize,
    mut warnings: Vec<String>,
) -> ApiResult<Json<Saved>> {
    warnings.extend(map_warnings(admin.store(), server, &server.settings.game_dir).await?);
    Ok(Json(Saved {
        own,
        maps,
        warnings,
    }))
}

fn not_placed(error: InstanceError) -> ApiError {
    ApiError::internal(format!(
        "saved, but the file in the game folder could not be replaced: {error}. Save again, or rebuild the instance"
    ))
}

async fn go_back(
    admin: &Admin,
    me: &CurrentUser,
    server: &ServerRecord,
    builder: &Builder,
    instance: &InstanceRecord,
    bytes: Vec<u8>,
    source: FileSource,
) -> ApiResult<()> {
    admin.store().set_map_list(server.id, None).await?;
    admin
        .audit(
            me.audit(admin.now(), "server.map_list_reset")
                .on(format!("server:{}", server.settings.slug))
                .with(json!({ "from": source.label() })),
        )
        .await;
    builder
        .place_map_list(admin.store(), instance, bytes, source)
        .await
        .map_err(not_placed)
}

pub async fn reset(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
) -> ApiResult<Json<MapListView>> {
    let server = configurable(&admin, &me, &slug).await?;
    let (builder, instance, inherited) = to_change(&admin, &server).await?;
    if admin.store().map_list(server.id).await?.is_none() {
        return Err(ApiError::conflict("the server has no map list of its own"));
    }
    let inherited = inherited.ok_or_else(|| {
        ApiError::conflict(
            "neither the base install nor the server's mods have a map list to go back to",
        )
    })?;
    go_back(
        &admin,
        &me,
        &server,
        &builder,
        &instance,
        inherited.bytes,
        inherited.source,
    )
    .await?;
    Ok(Json(view(&admin, &server).await?))
}
