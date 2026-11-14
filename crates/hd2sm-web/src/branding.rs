//! The public site's own look, shared by the admin site (where it is set) and the public site (where it
//! shows): the stored settings, the image files and serving them. The rules are in
//! [`hd2sm_core::branding`].
//!
//! Images live in the branding folder (`data\branding`), each named by its SHA-256, so the same image is
//! stored once and a name can be cached for ever. Images nothing refers to any more are deleted an hour
//! after they were last written ([`sweep`]), which leaves time to save a form after uploading.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use hd2sm_core::branding::{ImageKind, SiteBranding, inspect_image, is_image_name};
use hd2sm_store::{Store, StoreError};
use sha2::{Digest, Sha256};

/// The settings key of the site's look.
pub const SETTING: &str = "public.branding";

/// How long an image nothing uses is kept.
pub const UNUSED_KEPT: Duration = Duration::from_secs(3600);

/// At most this many images are stored.
pub const IMAGES_MAX: usize = 200;

pub async fn site(store: &Store) -> Result<SiteBranding, StoreError> {
    Ok(store.setting(SETTING).await?.unwrap_or_default())
}

/// Checks and stores an image; its name.
pub fn store_image(dir: &Path, bytes: &[u8]) -> Result<String, String> {
    let info = inspect_image(bytes)?;
    let hash: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let name = format!("{hash}.{}", info.kind.extension());
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(&name);
    if path.is_file() {
        // The same bytes are there already; mark them as just used.
        let _ = std::fs::File::options()
            .append(true)
            .open(&path)
            .and_then(|f| f.set_modified(SystemTime::now()));
        return Ok(name);
    }
    let stored = std::fs::read_dir(dir)
        .map(|entries| entries.flatten().count())
        .unwrap_or(0);
    if stored >= IMAGES_MAX {
        return Err(format!(
            "at most {IMAGES_MAX} images are kept; unused ones go after an hour"
        ));
    }
    let temporary = dir.join(format!("{name}.part"));
    std::fs::write(&temporary, bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&temporary, &path).map_err(|e| e.to_string())?;
    Ok(name)
}

/// Whether an image is stored.
pub fn has_image(dir: &Path, name: &str) -> bool {
    is_image_name(name) && dir.join(name).is_file()
}

/// Deletes images that neither the site nor any server's page uses and that were last written more than
/// [`UNUSED_KEPT`] ago; how many.
pub async fn sweep(store: &Store, dir: &Path) -> Result<usize, StoreError> {
    let mut used: Vec<String> = site(store).await?.logo.into_iter().collect();
    for (_, settings) in store.all_public_settings().await? {
        used.extend(settings.branding.banner);
    }
    let dir = dir.to_owned();
    Ok(tokio::task::spawn_blocking(move || {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return 0;
        };
        let now = SystemTime::now();
        let mut deleted = 0;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let stale = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|at| now.duration_since(at).ok())
                .is_some_and(|age| age > UNUSED_KEPT);
            let ours = is_image_name(&name) || name.ends_with(".part");
            if ours && stale && !used.contains(&name) && std::fs::remove_file(entry.path()).is_ok()
            {
                deleted += 1;
            }
        }
        deleted
    })
    .await
    .unwrap_or(0))
}

/// An image as an answer: its type from its name, cached for ever (the name is its hash).
pub async fn image_response(dir: Option<&PathBuf>, name: &str) -> Response {
    let kind = name
        .rsplit_once('.')
        .and_then(|(_, extension)| ImageKind::from_extension(extension));
    let (Some(dir), Some(kind), true) = (dir, kind, is_image_name(name)) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match tokio::fs::read(dir.join(name)).await {
        Ok(bytes) => {
            let mut response = bytes.into_response();
            let headers = response.headers_mut();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static(kind.content_type()),
            );
            headers.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=31536000, immutable"),
            );
            response
        }
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}
