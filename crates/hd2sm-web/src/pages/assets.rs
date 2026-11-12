//! Static files embedded in the binary: htmx and uPlot (vendored, see `assets/vendor/README.md`), the
//! site's own script and stylesheet, and the vendored licences. Served with an ETag so browsers revalidate
//! cheaply after an upgrade.

use axum::extract::Path;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use sha2::{Digest, Sha256};

pub const HTMX: &str = "htmx-2.0.11.min.js";
pub const UPLOT_JS: &str = "uPlot-1.6.32.iife.min.js";
pub const UPLOT_CSS: &str = "uPlot-1.6.32.min.css";

struct Asset {
    name: &'static str,
    content_type: &'static str,
    body: &'static [u8],
}

const JS: &str = "text/javascript; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";

const LICENSES: &str = concat!(
    "Third-party software in the hd2sm admin site\n",
    "============================================\n\n",
    "htmx 2.0.11 (https://htmx.org), Zero-Clause BSD:\n\n",
    include_str!("../../assets/vendor/htmx-LICENSE.txt"),
    "\n\n--------------------------------------------\n\n",
    "uPlot 1.6.32 (https://github.com/leeoniya/uPlot), MIT:\n\n",
    include_str!("../../assets/vendor/uPlot-LICENSE.txt"),
    "\n"
);

static ASSETS: &[Asset] = &[
    Asset {
        name: HTMX,
        content_type: JS,
        body: include_bytes!("../../assets/vendor/htmx-2.0.11.min.js"),
    },
    Asset {
        name: UPLOT_JS,
        content_type: JS,
        body: include_bytes!("../../assets/vendor/uPlot-1.6.32.iife.min.js"),
    },
    Asset {
        name: UPLOT_CSS,
        content_type: CSS,
        body: include_bytes!("../../assets/vendor/uPlot-1.6.32.min.css"),
    },
    Asset {
        name: "admin.js",
        content_type: JS,
        body: include_bytes!("../../assets/admin.js"),
    },
    Asset {
        name: "admin.css",
        content_type: CSS,
        body: include_bytes!("../../assets/admin.css"),
    },
    Asset {
        name: "licenses.txt",
        content_type: "text/plain; charset=utf-8",
        body: LICENSES.as_bytes(),
    },
];

fn etag(body: &[u8]) -> String {
    let digest = Sha256::digest(body);
    let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("\"{hex}\"")
}

pub(crate) async fn serve(Path(name): Path<String>, headers: HeaderMap) -> Response {
    let Some(asset) = ASSETS.iter().find(|a| a.name == name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let tag = etag(asset.body);
    let cache = [
        (
            header::ETAG,
            HeaderValue::from_str(&tag).unwrap_or(HeaderValue::from_static("\"\"")),
        ),
        (header::CACHE_CONTROL, HeaderValue::from_static("no-cache")),
    ];
    let unchanged = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == tag));
    if unchanged {
        return (StatusCode::NOT_MODIFIED, cache).into_response();
    }
    (
        cache,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static(asset.content_type),
        )],
        asset.body,
    )
        .into_response()
}
