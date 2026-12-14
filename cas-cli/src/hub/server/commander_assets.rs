use axum::Router;
use axum::body::Body;
use axum::extract::OriginalUri;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;

fn commander_asset(bytes: &'static [u8], content_type: &'static str) -> Response {
    let mut response = Response::new(Body::from(bytes));
    response
        .headers_mut()
        .insert("content-type", HeaderValue::from_static(content_type));
    response.headers_mut().insert(
        "cache-control",
        HeaderValue::from_static("no-cache, no-store, must-revalidate"),
    );
    response
}

const COMMANDER_CHUNKS: &[(&str, &[u8])] =
    include!(concat!(env!("OUT_DIR"), "/commander_chunks.rs"));

/// cas-5c55: the theme specimen page, built into `dist/` by `vite.specimen.config.ts`.
/// `None` when this binary was built from a `dist/` that predates it.
const COMMANDER_THEME_SPECIMEN: Option<&[u8]> =
    include!(concat!(env!("OUT_DIR"), "/commander_theme_specimen.rs"));

/// cas-5c55: the files the headless capture renderer serves from its loopback
/// listener, by name under `/commander/`: the specimen page, its chunks and the
/// two font files. Embedded bytes only; nothing is read from disk.
pub(crate) fn commander_capture_asset(name: &str) -> Option<(&'static [u8], &'static str)> {
    if name == "theme-specimen.html" {
        return COMMANDER_THEME_SPECIMEN.map(|bytes| (bytes, "text/html; charset=utf-8"));
    }
    if let Some(mime) = crate::hub::chunk_assets::content_type(name) {
        return COMMANDER_CHUNKS.iter().find(|(asset, _)| *asset == name).map(|(_, bytes)| (*bytes, mime));
    }
    COMMANDER_BRAND_ASSETS
        .iter()
        .find(|(path, _, _)| path.strip_prefix("/commander/") == Some(name))
        .map(|&(_, bytes, content_type)| (bytes, content_type))
}

pub(super) async fn commander_chunk(OriginalUri(uri): OriginalUri) -> Response {
    // Use the original, encoded path: Path<String> would decode forbidden `%`
    // sequences before validation. Never consult the filesystem at runtime.
    let Some(name) = uri.path().strip_prefix("/commander/") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // cas-ffab: the specimen is embedded dist like the chunks, and the candidate
    // build's web check fetches every dist file from the hub.
    if name == "theme-specimen.html" {
        return match commander_capture_asset(name) {
            Some((bytes, mime)) => commander_asset(bytes, mime),
            None => StatusCode::NOT_FOUND.into_response(),
        };
    }
    let Some(mime) = crate::hub::chunk_assets::content_type(name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some((_, bytes)) = COMMANDER_CHUNKS.iter().find(|(asset, _)| *asset == name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut response = commander_asset(bytes, mime);
    response.headers_mut().insert(
        "cache-control",
        HeaderValue::from_static("public, max-age=31536000, immutable"),
    );
    response
}

pub(super) async fn commander_index() -> Response {
    commander_asset(
        include_bytes!("../../../../hub-web/dist/index.html"),
        "text/html; charset=utf-8",
    )
}

pub(super) async fn commander_javascript() -> Response {
    commander_asset(
        include_bytes!("../../../../hub-web/dist/app.js"),
        "text/javascript; charset=utf-8",
    )
}

pub(super) async fn commander_stylesheet() -> Response {
    commander_asset(
        include_bytes!("../../../../hub-web/dist/app.css"),
        "text/css; charset=utf-8",
    )
}

pub(super) async fn commander_favicon() -> Response {
    commander_asset(
        include_bytes!("../../../../hub-web/dist/favicon.svg"),
        "image/svg+xml",
    )
}

/// cas-8951: Cassy Cloud's PNG favicons, home-screen icons and web manifest;
/// cas-eaa3: the shared token stylesheet Explorer vendors (cassy-tokens.css).
/// `hub-web/scripts/render-brand-icons.mjs` renders the PNGs from favicon.svg.
const COMMANDER_BRAND_ASSETS: &[(&str, &[u8], &str)] = &[
    (
        "/commander/favicon-16.png",
        include_bytes!("../../../../hub-web/dist/favicon-16.png"),
        "image/png",
    ),
    (
        "/commander/favicon-32.png",
        include_bytes!("../../../../hub-web/dist/favicon-32.png"),
        "image/png",
    ),
    (
        "/commander/apple-touch-icon.png",
        include_bytes!("../../../../hub-web/dist/apple-touch-icon.png"),
        "image/png",
    ),
    (
        "/commander/icon-192.png",
        include_bytes!("../../../../hub-web/dist/icon-192.png"),
        "image/png",
    ),
    (
        "/commander/icon-512.png",
        include_bytes!("../../../../hub-web/dist/icon-512.png"),
        "image/png",
    ),
    (
        "/commander/icon-maskable-192.png",
        include_bytes!("../../../../hub-web/dist/icon-maskable-192.png"),
        "image/png",
    ),
    (
        "/commander/icon-maskable-512.png",
        include_bytes!("../../../../hub-web/dist/icon-maskable-512.png"),
        "image/png",
    ),
    (
        "/commander/cassy-tokens.css",
        include_bytes!("../../../../hub-web/dist/cassy-tokens.css"),
        "text/css; charset=utf-8",
    ),
    (
        "/commander/manifest.webmanifest",
        include_bytes!("../../../../hub-web/dist/manifest.webmanifest"),
        "application/manifest+json",
    ),
    // cas-4427: Commander's own UI and mono faces (hub-web/src/fonts.css), so
    // every host renders Inter and JetBrains Mono rather than a fallback.
    (
        "/commander/inter.woff2",
        include_bytes!("../../../../hub-web/dist/inter.woff2"),
        "font/woff2",
    ),
    (
        "/commander/jetbrains-mono.woff2",
        include_bytes!("../../../../hub-web/dist/jetbrains-mono.woff2"),
        "font/woff2",
    ),
];

pub(super) fn commander_brand_routes<S: Clone + Send + Sync + 'static>() -> Router<S> {
    COMMANDER_BRAND_ASSETS
        .iter()
        .fold(Router::new(), |router, &(path, bytes, content_type)| {
            router.route(
                path,
                get(move || async move { commander_asset(bytes, content_type) }),
            )
        })
}
