//! Mod library routes (`docs/02-plan.md` §8.3, Phase 4c), all `mods.manage` on the installation.
//! Uploads come in two steps: the zip itself, then the request that adds it as a version (unpacked and
//! checked then). Executable content is refused here; it can only be added at the host
//! (`hd2sm mod add`).
//!
//! | Method & path | |
//! |---|---|
//! | `GET /admin/api/mods` | every mod with its versions |
//! | `POST /admin/api/mods/uploads` (the zip as the request body) → `{upload, bytes}` | kept for a day |
//! | `POST /admin/api/mods` `{upload, slug, version, name?, description?, author?, homepage?, notes?, client, client_upload?, client_url?}` | `client`: `none`, `server`, `zip` (`client_upload`), `url` (`client_url`); `name` is needed for a new mod and replaces the details of an existing one |
//! | `PATCH /admin/api/mods/{slug}` `{name, description?, author?, homepage?}` | |
//! | `DELETE /admin/api/mods/{slug}/versions/{version}` · `DELETE /admin/api/mods/{slug}` | deletes the files too |

use std::sync::Arc;

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use futures_util::StreamExt;
use hd2sm_core::mods::{ClientPackage, ModInfo};
use hd2sm_core::rbac::{On, Permission};
use hd2sm_store::{ModRecord, ModVersionRecord};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::io::AsyncWriteExt;

use super::Admin;
use super::session::CurrentUser;
use crate::error::{ApiError, ApiResult};
use crate::mods::{AddVersion, ClientChoice, Library, LibraryError, Source};

#[derive(Debug, Clone, Serialize)]
pub struct VersionView {
    pub version: String,
    pub files: u64,
    pub bytes: u64,
    pub executable: Vec<String>,
    pub client: ClientPackage,
    pub notes: String,
    pub added_by: String,
    pub added_at: Timestamp,
    pub top_level: Vec<(String, usize)>,
}

impl From<ModVersionRecord> for VersionView {
    fn from(v: ModVersionRecord) -> Self {
        Self {
            version: v.version,
            files: v.files,
            bytes: v.bytes,
            executable: v.executable,
            client: v.client,
            notes: v.notes,
            added_by: v.added_by,
            added_at: v.added_at,
            top_level: v.top_level,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ModView {
    pub slug: String,
    #[serde(flatten)]
    pub info: ModInfo,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    /// Newest first.
    pub versions: Vec<VersionView>,
}

impl From<LibraryError> for ApiError {
    fn from(error: LibraryError) -> Self {
        match error {
            LibraryError::Store(error) => error.into(),
            LibraryError::Exists(message) => ApiError::conflict(message),
            LibraryError::Package(error) => ApiError::bad_request(error),
            LibraryError::Invalid(message) => ApiError::bad_request(message),
            error @ LibraryError::Io { .. } => ApiError::internal(error),
        }
    }
}

fn library(admin: &Admin) -> ApiResult<&Library> {
    admin.mod_library().ok_or_else(|| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "the mod library is not set up on this installation",
        )
    })
}

/// Every mod with its versions, for the API and the Mods page.
pub(crate) async fn views(admin: &Admin) -> ApiResult<Vec<ModView>> {
    let mut out = Vec::new();
    for record in admin.store().mods().await? {
        let versions = admin.store().mod_versions(record.id).await?;
        out.push(ModView {
            slug: record.slug,
            info: record.info,
            created_at: record.created_at,
            updated_at: record.updated_at,
            versions: versions.into_iter().map(VersionView::from).collect(),
        });
    }
    Ok(out)
}

pub async fn list(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
) -> ApiResult<Json<Vec<ModView>>> {
    me.require(Permission::ModsManage, On::Installation)?;
    Ok(Json(views(&admin).await?))
}

/// Streams the request body to a new upload file, up to the configured size.
pub async fn upload(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    body: Body,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    me.require(Permission::ModsManage, On::Installation)?;
    let library = library(&admin)?.clone();
    {
        let library = library.clone();
        let _ =
            tokio::task::spawn_blocking(move || library.sweep(std::time::SystemTime::now())).await;
    }
    let (id, path) = library.new_upload().map_err(ApiError::internal)?;
    let max = admin.config().max_upload_bytes;
    let result = async {
        let mut file = tokio::fs::File::create_new(&path)
            .await
            .map_err(ApiError::internal)?;
        let mut stream = body.into_data_stream();
        let mut size = 0u64;
        let mut first = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| ApiError::bad_request(format!("the upload broke off: {e}")))?;
            size += chunk.len() as u64;
            if size > max {
                return Err(ApiError::new(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    format!(
                        "uploads are at most {} MB here (mods.max_upload_mb in hd2sm.toml); larger mods can be added at the host with hd2sm mod add",
                        max / 1024 / 1024
                    ),
                ));
            }
            if first.len() < 4 {
                first.extend(chunk.iter().take(4 - first.len()));
            }
            file.write_all(&chunk).await.map_err(ApiError::internal)?;
        }
        file.flush().await.map_err(ApiError::internal)?;
        if !(first.starts_with(b"PK\x03\x04") || first.starts_with(b"PK\x05\x06")) {
            return Err(ApiError::bad_request("that is not a zip file"));
        }
        Ok(size)
    }
    .await;
    match result {
        Ok(bytes) => Ok((
            StatusCode::CREATED,
            Json(json!({ "upload": id, "bytes": bytes })),
        )),
        Err(error) => {
            let _ = tokio::fs::remove_file(&path).await;
            Err(error)
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientKind {
    None,
    Server,
    Zip,
    Url,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddRequest {
    pub upload: String,
    pub slug: String,
    pub version: String,
    pub name: Option<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub author: String,
    pub homepage: Option<String>,
    #[serde(default)]
    pub notes: String,
    pub client: ClientKind,
    pub client_upload: Option<String>,
    pub client_url: Option<String>,
}

pub async fn add(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Json(request): Json<AddRequest>,
) -> ApiResult<(StatusCode, Json<ModView>)> {
    me.require(Permission::ModsManage, On::Installation)?;
    let library = library(&admin)?;
    let source = library.upload(&request.upload)?;
    let client = match request.client {
        ClientKind::None => ClientChoice::None,
        ClientKind::Server => ClientChoice::Server,
        ClientKind::Zip => {
            let id = request
                .client_upload
                .as_deref()
                .ok_or_else(|| ApiError::bad_request("choose the players' zip"))?;
            ClientChoice::Zip(library.upload(id)?)
        }
        ClientKind::Url => ClientChoice::Url(
            request
                .client_url
                .clone()
                .filter(|u| !u.trim().is_empty())
                .ok_or_else(|| ApiError::bad_request("give the link players download from"))?
                .trim()
                .to_owned(),
        ),
    };
    let info = request
        .name
        .filter(|n| !n.trim().is_empty())
        .map(|name| ModInfo {
            name,
            description: request.description,
            author: request.author,
            homepage: request.homepage,
        });
    let slug = request.slug.trim().to_owned();
    let (record, version) = library
        .add_version(
            admin.store(),
            AddVersion {
                slug: slug.clone(),
                version: request.version.trim().to_owned(),
                info,
                notes: request.notes,
                source: Source::Zip(source),
                client,
                allow_executables: false,
                added_by: me.user.username.clone(),
                uploads: true,
            },
            admin.now(),
        )
        .await?;
    admin
        .audit(
            me.audit(admin.now(), "mod.add")
                .on(format!("mod:{slug}"))
                .with(json!({
                    "version": version.version,
                    "files": version.files,
                    "bytes": version.bytes,
                    "client": version.client,
                })),
        )
        .await;
    Ok((StatusCode::CREATED, Json(one(&admin, record).await?)))
}

async fn one(admin: &Admin, record: ModRecord) -> ApiResult<ModView> {
    let versions = admin.store().mod_versions(record.id).await?;
    Ok(ModView {
        slug: record.slug,
        info: record.info,
        created_at: record.created_at,
        updated_at: record.updated_at,
        versions: versions.into_iter().map(VersionView::from).collect(),
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InfoRequest {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub author: String,
    pub homepage: Option<String>,
}

pub async fn update(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
    Json(request): Json<InfoRequest>,
) -> ApiResult<Json<ModView>> {
    me.require(Permission::ModsManage, On::Installation)?;
    let record = admin
        .store()
        .update_mod_info(
            slug.clone(),
            ModInfo {
                name: request.name,
                description: request.description,
                author: request.author,
                homepage: request.homepage,
            },
            admin.now(),
        )
        .await?;
    admin
        .audit(
            me.audit(admin.now(), "mod.update")
                .on(format!("mod:{slug}"))
                .with(serde_json::to_value(&record.info).unwrap_or_default()),
        )
        .await;
    Ok(Json(one(&admin, record).await?))
}

pub async fn remove_version(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path((slug, version)): Path<(String, String)>,
) -> ApiResult<Json<serde_json::Value>> {
    me.require(Permission::ModsManage, On::Installation)?;
    let removed = library(&admin)?
        .remove_version(admin.store(), &slug, &version)
        .await?;
    admin
        .audit(
            me.audit(admin.now(), "mod.remove_version")
                .on(format!("mod:{slug}"))
                .with(json!({ "version": removed.version, "files": removed.files })),
        )
        .await;
    Ok(Json(json!({ "removed": removed.version })))
}

pub async fn remove(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    me.require(Permission::ModsManage, On::Installation)?;
    let removed = library(&admin)?.remove_mod(admin.store(), &slug).await?;
    admin
        .audit(
            me.audit(admin.now(), "mod.remove")
                .on(format!("mod:{slug}"))
                .with(json!({ "name": removed.info.name })),
        )
        .await;
    Ok(Json(json!({ "removed": removed.slug })))
}
