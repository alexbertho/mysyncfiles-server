//! Native web files are read from disk on every request, without a build step.
//! Pages reference them with a version derived from their contents, so browsers
//! can keep them and still see every edit or deployment on the next page load.
use super::{ApiError, ServerState};
use crate::local_fs::Mirror;
use axum::{
    Router,
    extract::{RawQuery, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use std::{io::Read, sync::Arc};

const MAX_ASSET_BYTES: u64 = 1024 * 1024;
const IMMUTABLE: &str = "public, max-age=31536000, immutable";
const ASSETS: &[(&str, &str)] = &[
    ("theme.js", "text/javascript; charset=utf-8"),
    ("status.css", "text/css; charset=utf-8"),
    ("status.js", "text/javascript; charset=utf-8"),
    ("atlas.js", "text/javascript; charset=utf-8"),
    ("conflicts.js", "text/javascript; charset=utf-8"),
    ("editor.js", "text/javascript; charset=utf-8"),
    ("editor.css", "text/css; charset=utf-8"),
    ("atlas-icons.svg", "image/svg+xml"),
    ("atlas-icons.LICENSE", "text/plain; charset=utf-8"),
    ("atlas-brand.png", "image/png"),
    ("atlas-brand-dark.png", "image/png"),
];

pub(super) fn router() -> Router<Arc<ServerState>> {
    let mut router = Router::new();
    // Explicit public routes keep secrets or editor backups out of HTTP, even
    // if they are accidentally placed in the web directory.
    for &(name, content_type) in ASSETS {
        router = router.route(
            &format!("/{name}"),
            get(
                move |State(state): State<Arc<ServerState>>, RawQuery(query): RawQuery| async move {
                    let bytes = read(&state, name).await?;
                    // Only the exact contents may be kept: an address from
                    // another deployment must not pin these ones.
                    let current = query.is_some_and(|query| query == version(&bytes));
                    let mut response =
                        ([(header::CONTENT_TYPE, content_type)], bytes).into_response();
                    if current {
                        response
                            .headers_mut()
                            .insert(header::CACHE_CONTROL, IMMUTABLE.parse().unwrap());
                    }
                    Ok::<Response, ApiError>(response)
                },
            ),
        );
    }
    router
}

fn version(contents: &[u8]) -> String {
    format!("v={}", &crate::auth_protocol::hash(contents)[..16])
}

/// Reads one file and versions the assets it references. Pages reference style
/// sheets, which reference images: the version of each covers the next.
fn load(root: &Mirror, name: &str) -> anyhow::Result<Vec<u8>> {
    let file = root
        .read(name)?
        .ok_or_else(|| anyhow::anyhow!("missing web asset"))?;
    anyhow::ensure!(
        file.metadata()?.len() <= MAX_ASSET_BYTES,
        "web asset too large"
    );
    let mut bytes = Vec::new();
    file.take(MAX_ASSET_BYTES + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() as u64 <= MAX_ASSET_BYTES, "web asset too large");
    let referenced = if name.ends_with(".html") {
        ""
    } else if name.ends_with(".css") {
        ".png"
    } else {
        return Ok(bytes);
    };
    let mut text = String::from_utf8(bytes)?;
    for (asset, _) in ASSETS
        .iter()
        .filter(|(asset, _)| asset.ends_with(referenced))
    {
        let mut versioned = None;
        for end in ['"', '\'', '#'] {
            let address = format!("/{asset}{end}");
            if !text.contains(&address) {
                continue;
            }
            // An unreadable asset fails on its own address, not here.
            if versioned.is_none() {
                versioned = load(root, asset).ok().map(|contents| version(&contents));
            }
            if let Some(version) = &versioned {
                text = text.replace(&address, &format!("/{asset}?{version}{end}"));
            }
        }
    }
    Ok(text.into_bytes())
}

pub(super) async fn read(
    state: &Arc<ServerState>,
    name: &'static str,
) -> Result<Vec<u8>, ApiError> {
    state
        .blocking(move |state| {
            let contents = (|| -> anyhow::Result<Vec<u8>> {
                let bytes = load(&Mirror::open(&state.web_dir)?, name)?;
                if name == "index.html" {
                    let label = crate::device_auth::server_name(&state)?;
                    let label = label
                        .replace('&', "&amp;")
                        .replace('<', "&lt;")
                        .replace('>', "&gt;")
                        .replace('"', "&quot;")
                        .replace('\'', "&#39;");
                    let html = String::from_utf8(bytes)?
                        .replace("MySyncFiles</a>", &format!("{label}</a>"))
                        .replace(
                            "compact-brand-name\">MySyncFiles</span>",
                            &format!("compact-brand-name\">{label}</span>"),
                        )
                        .replace(
                            "Fichiers · MySyncFiles</title>",
                            &format!("Fichiers · {label}</title>"),
                        );
                    return Ok(html.into_bytes());
                }
                Ok(bytes)
            })();
            contents.map_err(|error| {
                eprintln!("cannot read web asset {name}: {error:#}");
                ApiError(StatusCode::SERVICE_UNAVAILABLE, "web_unavailable".into())
            })
        })
        .await
}
