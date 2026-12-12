use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;
use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{OriginalUri, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, options, post};
use futures_util::{SinkExt, StreamExt, stream};
use serde::{Deserialize, Serialize};

use super::{
    AuthContext, AuthStore, DaemonConnector, HealthResponse, HubAction, HubAuthorizer, HubRequest,
    HubSession, MachineEventBus, MachineIdentity, MachineMetadata, PairingExchange,
    PairingExchangeError, ProxyFrame, ProxyFrameKind, Scope, SessionCatalog, SessionReadModel,
    TransportSecurity, ViewerRecvError, required_scope,
};
use crate::ui::factory::{ClientMessage, DaemonMessage, MessageAttribution, valid_session_name};

#[path = "composer_upload.rs"]
mod composer_upload;
#[path = "secret_request.rs"]
pub(super) mod secret_request;
#[path = "account_routes.rs"]
mod account_routes;
#[path = "gateway_accounts.rs"]
pub(super) mod gateway_accounts;
#[path = "artifact_proxy.rs"]
pub(crate) mod artifact_proxy;
#[path = "command_receipts.rs"]
mod command_receipts;
#[path = "session_models.rs"]
mod session_models;
#[path = "local_image.rs"]
mod local_image;

#[path = "dismissed_sessions.rs"]
mod dismissed_sessions;
#[path = "launch_timing.rs"]
mod launch_timing;
#[path = "theme_routes.rs"]
mod theme_routes;
pub use theme_routes::watch_theme;

const MACHINE_PROTOCOL_VERSION: u32 = 2;
const MACHINE_PROTOCOL_MAGIC: &[u8; 4] = b"CAS2";

#[derive(Default)]
struct PublicationState {
    metadata: MachineMetadata,
    effective_origins: Vec<String>,
}

#[derive(Clone)]
pub struct HubState<R: SessionReadModel> {
    catalog: SessionCatalog<R>,
    authorizer: Arc<dyn HubAuthorizer>,
    machine: MachineIdentity,
    connector: DaemonConnector,
    events: MachineEventBus,
    auth: Option<AuthStore>,
    publication: Arc<Mutex<PublicationState>>,
    response_transport: TransportSecurity,
    launches: Arc<Mutex<HashMap<std::path::PathBuf, (String, Instant, String)>>>,
    /// Outcomes of recent structured operations by (device, op_id), so a
    /// retried op_id replays its first outcome instead of running again
    /// (cas-566b). Held across the whole operation, which also serializes
    /// operations on this hub.
    operations: Arc<tokio::sync::Mutex<HashMap<(String, String), OperationReplay>>>,
    recovery: super::connection_recovery::RecoveryTelemetry,
    /// Commander usage counts beside the auth store (cas-0b3d).
    usage: Option<super::usage::UsageStore>,
    #[cfg(test)]
    artifact_cloud_client: Option<crate::artifacts::cloud::ArtifactUploadClient>,
    /// Visual reply page tickets (cas-3aff).
    pages: super::visual_pages::PageTickets,
    /// Theme scene tickets, apart from `pages` so one can't open the other.
    scenes: super::visual_pages::PageTickets,
    #[cfg(test)]
    artifact_stream_clock: Option<Arc<dyn Fn() -> Instant + Send + Sync>>,
}

impl<R: SessionReadModel> HubState<R> {
    pub fn new(
        catalog: SessionCatalog<R>,
        authorizer: Arc<dyn HubAuthorizer>,
        machine: MachineIdentity,
        connector: DaemonConnector,
        events: MachineEventBus,
    ) -> Self {
        Self {
            catalog,
            authorizer,
            machine,
            connector,
            events,
            auth: None,
            publication: Arc::new(Mutex::new(PublicationState::default())),
            response_transport: TransportSecurity::Plaintext,
            launches: Arc::new(Mutex::new(HashMap::new())),
            operations: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            recovery: super::connection_recovery::RecoveryTelemetry::default(),
            usage: None,
            #[cfg(test)]
            artifact_cloud_client: None,
            pages: super::visual_pages::PageTickets::default(),
            scenes: super::visual_pages::PageTickets::default(),
            #[cfg(test)]
            artifact_stream_clock: None,
        }
    }

    pub fn with_auth(mut self, auth: AuthStore) -> Self {
        self.usage = Some(super::usage::UsageStore::new(auth.root()));
        self.auth = Some(auth);
        self
    }

    #[cfg(test)]
    pub(crate) fn with_artifact_cloud_client(mut self, client: crate::artifacts::cloud::ArtifactUploadClient) -> Self {
        self.artifact_cloud_client = Some(client);
        self
    }

    #[cfg(test)]
    pub(crate) fn with_artifact_stream_clock(mut self, clock: Arc<dyn Fn() -> Instant + Send + Sync>) -> Self {
        self.artifact_stream_clock = Some(clock);
        self
    }

    pub fn with_machine_metadata(self, metadata: MachineMetadata) -> Self {
        self.publication.lock().unwrap().metadata = metadata;
        self
    }

    pub fn with_effective_origin(self, origin: impl Into<String>) -> Self {
        self.publication.lock().unwrap().effective_origins.push(origin.into());
        self
    }

    /// All router clones observe the recovered endpoint and accept its origin.
    pub(crate) fn publish_tailscale_transport(&self, public_url: &str) {
        let mut publication = self.publication.lock().unwrap();
        publication.metadata.transport = super::MachineTransport {
            kind: "tailscale_serve".to_owned(), public_url: Some(public_url.to_owned()),
        };
        let origin = public_url.trim_end_matches('/').to_owned();
        if !publication.effective_origins.contains(&origin) {
            publication.effective_origins.push(origin);
        }
    }

    /// Bind response policy to the server-owned listener, never request headers.
    pub fn with_response_transport(mut self, transport: TransportSecurity) -> Self {
        self.response_transport = transport;
        self
    }
}

pub fn router<R: SessionReadModel>(state: HubState<R>) -> Router {
    let response_transport = state.response_transport;
    let recovery = (state.recovery.clone(), state.auth.clone());
    Router::new()
        .route("/", get(commander_index))
        .route("/commander", get(commander_index))
        .route("/commander/", get(commander_index))
        .route("/commander/app.js", get(commander_javascript))
        .route("/commander/app.css", get(commander_stylesheet))
        .route("/commander/favicon.svg", get(commander_favicon))
        .merge(commander_brand_routes())
        .route("/commander/{*asset}", get(commander_chunk).options(preflight::<R>))
        .route("/v1/health", get(health::<R>).options(preflight::<R>))
        .route("/v1/auth/pairing/protocol", post(installation_protocol::<R>).options(preflight::<R>))
        .route(
            "/v1/auth/pairing/exchange",
            post(pairing_exchange::<R>).options(preflight::<R>),
        )
        .route(
            "/v1/auth/pairing/commit",
            post(installation_commit::<R>).options(preflight::<R>),
        )
        .route(
            "/v1/auth/pairing/abort",
            post(installation_abort::<R>).options(preflight::<R>),
        )
        .route(
            "/v1/auth/devices",
            get(installation_inventory::<R>).options(preflight::<R>),
        )
        .route(
            "/v1/auth/devices/{device}/revoke",
            post(installation_revoke::<R>).options(preflight::<R>),
        )
        .route(
            "/v1/auth/websocket-ticket",
            post(websocket_ticket::<R>).options(preflight::<R>),
        )
        .route(
            "/v1/auth/refresh",
            post(refresh_credential::<R>).options(preflight::<R>),
        )
        .route(
            "/v1/auth/scopes",
            post(grant_own_scopes::<R>).options(preflight::<R>),
        )
        .route(
            "/v1/auth/account/challenge",
            post(account_challenge::<R>).options(preflight::<R>),
        )
        .route(
            "/v1/auth/account/enrollment",
            post(account_enrollment::<R>).options(preflight::<R>),
        )
        .route("/v1/accounts", get(account_routes::list::<R>).options(preflight::<R>))
        .route("/v1/accounts/usage", get(account_routes::check_usage::<R>).options(preflight::<R>))
        .route("/v1/accounts/gateway", get(account_routes::gateway::<R>).options(preflight::<R>))
        .route("/v1/accounts/operations", post(account_routes::operate::<R>).options(preflight::<R>))
        .route("/v1/machine", get(machine::<R>).options(preflight::<R>))
        .route("/v1/machine/restart", post(restart_machine_hub::<R>).options(preflight::<R>))
        .route("/v1/theme", get(theme_routes::read::<R>).put(theme_routes::write::<R>).options(preflight::<R>))
        .route("/v1/theme/library", get(theme_routes::library::<R>).post(theme_routes::library_choice::<R>).options(preflight::<R>))
        .route("/v1/theme/revert", post(theme_routes::revert::<R>).options(preflight::<R>))
        .route("/v1/theme/image/{id}", get(theme_routes::image::<R>).options(preflight::<R>))
        .route("/v1/theme/scene/{id}", post(theme_routes::scene_ticket::<R>).options(preflight::<R>))
        .route("/v1/scenes/{ticket}/{id}/wrapper", get(theme_routes::scene_wrapper::<R>))
        .route("/v1/scenes/{ticket}/{id}/scene", get(theme_routes::scene::<R>))
        .route(
            "/v1/launch/profiles",
            get(launch_profiles::<R>).options(preflight::<R>),
        )
        .route(
            "/v1/launch/timings",
            post(launch_timing::report::<R>).options(preflight::<R>),
        )
        .route(
            "/v1/diagnostics",
            get(diagnostics::<R>).options(preflight::<R>),
        )
        .route("/v1/usage", post(record_usage::<R>).options(preflight::<R>))
        .route(
            "/v1/sessions",
            get(sessions::<R>)
                .post(launch_session::<R>)
                .options(preflight::<R>),
        )
        .route(
            "/v1/sessions/{session}/dismiss",
            post(dismissed_sessions::dismiss::<R>).options(preflight::<R>),
        )
        .route(
            "/v1/sessions/{session}/restore",
            post(dismissed_sessions::restore::<R>).options(preflight::<R>),
        )
        .route("/v1/projects", get(projects::<R>).options(preflight::<R>))
        .route(
            "/v1/projects/browse",
            get(projects_browse::<R>).options(preflight::<R>),
        )
        .route("/v1/events", get(events::<R>).options(preflight::<R>))
        .route("/v1/attach", get(machine_attach::<R>))
        .route(
            "/v1/sessions/{session}",
            delete(end_session::<R>).options(preflight::<R>),
        )
        .route(
            "/v1/sessions/{session}/operations",
            post(session_operation::<R>).options(preflight::<R>),
        )
        .route(
            "/v1/sessions/{session}/write-grants",
            post(session_write_grant::<R>).options(preflight::<R>),
        )
        .route(
            "/v1/operator/pairings",
            post(operator_pairing::<R>).options(preflight::<R>),
        )
        .route(
            "/v1/sessions/{session}/status",
            get(status::<R>).options(preflight::<R>),
        )
        .route(
            "/v1/sessions/{session}/quality",
            get(quality::<R>).options(preflight::<R>),
        )
        .route(
            "/v1/sessions/{session}/commands/{client_ref}",
            get(command_receipts::read::<R>).options(preflight::<R>),
        )
        .route(
            "/v1/sessions/{session}/models",
            get(session_models::models::<R>).options(preflight::<R>),
        )
        .route(
            "/v1/sessions/{session}/lease",
            get(lease_status::<R>)
                .post(acquire_lease::<R>)
                .delete(release_lease::<R>)
                .options(preflight::<R>),
        )
        .route(
            "/v1/sessions/{session}/uploads/{upload_id}",
            post(composer_upload::upload::<R>).options(preflight::<R>),
        )
        .route(
            "/v1/sessions/{session}/secrets/{notification_id}",
            post(secret_request::answer::<R>).options(preflight::<R>),
        )
        .route("/v1/sessions/{session}/attach", get(attach::<R>))
        .route(
            "/v1/sessions/{session}/artifacts/{artifact}/url",
            get(artifact_view_url::<R>).options(preflight::<R>),
        )
        .route(
            "/v1/sessions/{session}/artifacts/{artifact}/ticket",
            post(crate::hub::artifact_proxy::ticket::<R>).options(preflight::<R>),
        )
        .route(
            "/v1/sessions/{session}/artifacts/{artifact}/content",
            get(crate::hub::artifact_proxy::content::<R>).options(crate::hub::artifact_proxy::preflight::<R>),
        )
        .route(
            "/v1/sessions/{session}/artifacts/{artifact}/page",
            post(visual_page_ticket::<R>).options(preflight::<R>),
        )
        .route("/v1/pages/{ticket}/{artifact}", get(visual_page::<R>))
        .route("/{*path}", options(preflight::<R>).get(|| async { generic_not_found() }))
        .with_state(state)
        .layer(middleware::from_fn_with_state(recovery, connection_evidence))
        .layer(middleware::from_fn_with_state(
            response_transport,
            security_headers,
        ))
}

async fn connection_evidence(
    State((telemetry, auth)): State<(super::connection_recovery::RecoveryTelemetry, Option<AuthStore>)>,
    request: Request<Body>, next: Next,
) -> Response {
    let category = super::connection_recovery::category(request.uri().path());
    let preflight = request.method() == axum::http::Method::OPTIONS;
    let request_id = uuid::Uuid::new_v4().to_string();
    let mut response = next.run(request).await;
    let status = response.status().as_u16();
    let reason = response.headers().get("x-cas-refusal").and_then(|value| value.to_str().ok());
    if let Some(count) = telemetry.record(category, preflight, status, &request_id, reason)
        && (preflight || status == 401 || status == 403) {
        if let Some(auth) = auth {
            let _ = auth.audit_connection(category, preflight, status, &request_id, reason.map(super::connection_recovery::refusal), count);
        }
    }
    response.headers_mut().insert("x-cas-request-id", HeaderValue::from_str(&request_id).expect("UUID header"));
    // Request IDs are observable to this origin only after the route grants
    // CORS. Unbound pairing attempts must receive no CORS disclosure headers.
    if response.headers().contains_key("access-control-allow-origin") {
        let prior_expose = response.headers().get("access-control-expose-headers")
            .and_then(|value| value.to_str().ok()).unwrap_or_default();
        let expose = if prior_expose.split(',').any(|name| name.trim().eq_ignore_ascii_case("X-Cas-Request-Id")) {
            prior_expose.to_owned()
        } else if prior_expose.is_empty() {
            "X-Cas-Request-Id".to_owned()
        } else {
            format!("{prior_expose}, X-Cas-Request-Id")
        };
        response.headers_mut().insert("access-control-expose-headers", HeaderValue::from_str(&expose).expect("fixed header extension"));
    }
    response
}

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
    if let Some(mime) = super::chunk_assets::content_type(name) {
        return COMMANDER_CHUNKS.iter().find(|(asset, _)| *asset == name).map(|(_, bytes)| (*bytes, mime));
    }
    COMMANDER_BRAND_ASSETS
        .iter()
        .find(|(path, _, _)| path.strip_prefix("/commander/") == Some(name))
        .map(|&(_, bytes, content_type)| (bytes, content_type))
}

async fn commander_chunk(OriginalUri(uri): OriginalUri) -> Response {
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
    let Some(mime) = super::chunk_assets::content_type(name) else {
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

async fn commander_index() -> Response {
    commander_asset(
        include_bytes!("../../../hub-web/dist/index.html"),
        "text/html; charset=utf-8",
    )
}

async fn commander_javascript() -> Response {
    commander_asset(
        include_bytes!("../../../hub-web/dist/app.js"),
        "text/javascript; charset=utf-8",
    )
}

async fn commander_stylesheet() -> Response {
    commander_asset(
        include_bytes!("../../../hub-web/dist/app.css"),
        "text/css; charset=utf-8",
    )
}

async fn commander_favicon() -> Response {
    commander_asset(
        include_bytes!("../../../hub-web/dist/favicon.svg"),
        "image/svg+xml",
    )
}

/// cas-8951: Cassy Cloud's PNG favicons, home-screen icons and web manifest;
/// cas-eaa3: the shared token stylesheet Explorer vendors (cassy-tokens.css).
/// `hub-web/scripts/render-brand-icons.mjs` renders the PNGs from favicon.svg.
const COMMANDER_BRAND_ASSETS: &[(&str, &[u8], &str)] = &[
    (
        "/commander/favicon-16.png",
        include_bytes!("../../../hub-web/dist/favicon-16.png"),
        "image/png",
    ),
    (
        "/commander/favicon-32.png",
        include_bytes!("../../../hub-web/dist/favicon-32.png"),
        "image/png",
    ),
    (
        "/commander/apple-touch-icon.png",
        include_bytes!("../../../hub-web/dist/apple-touch-icon.png"),
        "image/png",
    ),
    (
        "/commander/icon-192.png",
        include_bytes!("../../../hub-web/dist/icon-192.png"),
        "image/png",
    ),
    (
        "/commander/icon-512.png",
        include_bytes!("../../../hub-web/dist/icon-512.png"),
        "image/png",
    ),
    (
        "/commander/icon-maskable-192.png",
        include_bytes!("../../../hub-web/dist/icon-maskable-192.png"),
        "image/png",
    ),
    (
        "/commander/icon-maskable-512.png",
        include_bytes!("../../../hub-web/dist/icon-maskable-512.png"),
        "image/png",
    ),
    (
        "/commander/cassy-tokens.css",
        include_bytes!("../../../hub-web/dist/cassy-tokens.css"),
        "text/css; charset=utf-8",
    ),
    (
        "/commander/manifest.webmanifest",
        include_bytes!("../../../hub-web/dist/manifest.webmanifest"),
        "application/manifest+json",
    ),
    // cas-4427: Commander's own UI and mono faces (hub-web/src/fonts.css), so
    // every host renders Inter and JetBrains Mono rather than a fallback.
    (
        "/commander/inter.woff2",
        include_bytes!("../../../hub-web/dist/inter.woff2"),
        "font/woff2",
    ),
    (
        "/commander/jetbrains-mono.woff2",
        include_bytes!("../../../hub-web/dist/jetbrains-mono.woff2"),
        "font/woff2",
    ),
];

fn commander_brand_routes<S: Clone + Send + Sync + 'static>() -> Router<S> {
    COMMANDER_BRAND_ASSETS
        .iter()
        .fold(Router::new(), |router, &(path, bytes, content_type)| {
            router.route(
                path,
                get(move || async move { commander_asset(bytes, content_type) }),
            )
        })
}

/// cas-9b7d: the one reviewed cloud operator inbox API source in the hub's
/// CSP connect-src (production origin, operator path prefix only).
#[cfg(test)]
pub(crate) const OPERATOR_INBOX_CSP_SOURCE: &str = "https://petra-stella-cloud.vercel.app/api/operator/";

async fn security_headers(
    State(transport): State<TransportSecurity>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let mut response = next.run(request).await;
    let additional_csp = response.extensions_mut()
        .remove::<artifact_proxy::AdditionalContentSecurityPolicy>();
    // A visual reply page carries its own sandbox policy in place of
    // Commander's (cas-3aff); every other response gets Commander's.
    let page_policy = response.extensions_mut()
        .remove::<super::visual_pages::PageContentSecurityPolicy>();
    let headers = response.headers_mut();
    if matches!(
        transport,
        TransportSecurity::Tls13 | TransportSecurity::TrustedLoopbackTlsProxy
    ) {
        headers.insert(
            "strict-transport-security",
            HeaderValue::from_static("max-age=31536000"),
        );
    }
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    if let Some(page) = page_policy {
        headers.insert("content-security-policy", page.0);
        if let Some(policy) = additional_csp {
            headers.append("content-security-policy", policy.0);
        }
        return response;
    }
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    // connect-src: `https:`/`wss:` reach the paired machines the operator
    // chose (arbitrary hub hosts) and the loopback hub. Two cloud services are
    // reviewed and named exactly (cas-9b7d): the pairing relay and, under
    // OPERATOR_INBOX_CSP_SOURCE, the production cloud operator inbox API
    // (`/api/operator/` only, no wildcard, nothing for non-production). They
    // are the embedded page's only external origins (`h4_csp_03`).
    // frame-src: Commander frames visual reply pages from the same paired
    // machines (cas-3aff); each page carries its own sandbox policy.
    // img-src: pending raster attachments use local object URLs. Keep blob:
    // scoped to images; the composer never previews active SVG/HTML formats.
    headers.insert(
        "content-security-policy",
        HeaderValue::from_static(concat!(
            "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data: blob:; media-src 'self'; font-src 'self'; connect-src 'self' https: wss: http://127.0.0.1:* ws://127.0.0.1:* ",
            "https://petra-stella-cloud.vercel.app/api/operator/",
            "; frame-src 'self' https: http://127.0.0.1:*",
            "; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'; worker-src 'self'; manifest-src 'self'"
        )),
    );
    if let Some(policy) = additional_csp {
        headers.append("content-security-policy", policy.0);
    }
    response
}

async fn preflight<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    let Some(origin) = origin(&headers) else {
        return unauthorized();
    };
    if matches!(
        uri.path(),
        "/v1/auth/pairing/exchange" | "/v1/auth/pairing/commit" | "/v1/auth/pairing/abort" | "/v1/auth/pairing/protocol"
    ) {
        return pairing_preflight(&origin, &headers);
    }
    // A health probe contains only readiness data, so the reviewed hosted
    // Commander may read it before a credential exists. All other routes
    // still require an active paired origin.
    let allowed = (uri.path() == "/v1/health" && valid_unpaired_health_origin(&origin))
        || state.auth.as_ref().is_some_and(|auth| {
            auth.is_paired_origin(&origin, chrono::Utc::now())
                .unwrap_or(false)
        });
    if !allowed {
        return unauthorized();
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    let output = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(&origin) {
        output.insert("access-control-allow-origin", value);
    }
    output.insert("vary", HeaderValue::from_static("Origin"));
    output.insert(
        "access-control-allow-methods",
        HeaderValue::from_static("GET, HEAD, POST, PUT, DELETE, OPTIONS"),
    );
    output.insert(
        "access-control-allow-headers",
        HeaderValue::from_static("Authorization, DPoP, Content-Type"),
    );
    response
}

fn pairing_preflight(origin: &str, headers: &HeaderMap) -> Response {
    let requested_method = headers
        .get("access-control-request-method")
        .and_then(|value| value.to_str().ok());
    let requested_headers = headers
        .get("access-control-request-headers")
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .split(',')
                .map(|item| item.trim().to_ascii_lowercase())
                .filter(|item| !item.is_empty())
                .collect::<std::collections::BTreeSet<_>>()
        });
    if !valid_pairing_origin(origin)
        || requested_method != Some("POST")
        || requested_headers.as_ref().is_none_or(|headers| {
            headers != &std::collections::BTreeSet::from(["content-type".to_owned()])
        })
    {
        return unauthorized();
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    let output = response.headers_mut();
    output.insert(
        "access-control-allow-origin",
        HeaderValue::from_str(origin).expect("validated origin is a valid header value"),
    );
    output.insert("vary", HeaderValue::from_static("Origin"));
    output.insert(
        "access-control-allow-methods",
        HeaderValue::from_static("POST"),
    );
    output.insert(
        "access-control-allow-headers",
        HeaderValue::from_static("Content-Type"),
    );
    response
}

fn valid_pairing_origin(origin: &str) -> bool {
    let Ok(parsed) = url::Url::parse(origin) else {
        return false;
    };
    if parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return false;
    }
    match parsed.scheme() {
        "https" => true,
        "http" => parsed
            .host_str()
            .and_then(|host| host.parse::<std::net::IpAddr>().ok())
            .is_some_and(|address| address.is_loopback()),
        _ => false,
    }
}

/// The hosted Commander is the only unpaired browser origin allowed to learn
/// hub readiness. `valid_pairing_origin` deliberately accepts arbitrary HTTPS
/// origins for an explicit pairing ceremony, which is broader than a liveness
/// read may be.
fn valid_unpaired_health_origin(origin: &str) -> bool {
    valid_pairing_origin(origin) && origin == "https://hub.petrastella.io"
}

async fn health<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
) -> Response {
    let response = Json(HealthResponse::ready()).into_response();
    // Health remains available to curl and local readiness checks. A browser
    // may read it cross-origin when it is the reviewed hosted Commander,
    // even before that origin has an active pairing. Existing paired origins
    // retain their previous health-read behavior.
    let cors_allowed = origin(&headers).is_some_and(|origin| {
        valid_unpaired_health_origin(&origin)
            || state.auth.as_ref().is_some_and(|auth| {
                auth.is_paired_origin(&origin, chrono::Utc::now())
                    .unwrap_or(false)
            })
    });
    if cors_allowed {
        with_cors(response, &headers)
    } else {
        response
    }
}

#[derive(Serialize)]
struct MachineResponse {
    schema_version: u32,
    machine_id: String,
    version: &'static str,
    /// The installed binary a restart would load; omitted when unreadable.
    #[serde(skip_serializing_if = "Option::is_none")]
    installed_version: Option<String>,
    capabilities: &'static [&'static str],
    transport: super::MachineTransport,
    cloud_devices: Vec<super::CloudDeviceSuggestion>,
    default_supervisor_cli: String,
    /// cas-93d1: running `cas hub preview` windows, for "Preview this delivery".
    #[serde(skip_serializing_if = "Vec::is_empty")]
    previews: Vec<super::PreviewWindow>,
}

async fn machine<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
) -> Response {
    if let Err(error) = authorize(
        &state,
        HubAction::MachineRead,
        Scope::MachineRead,
        &headers,
        "GET",
        "/v1/machine",
    ) {
        return with_cors(unauthorized_for(&error), &headers);
    }
    let metadata = state.publication.lock().unwrap().metadata.clone();
    let installed_version = state.catalog.installed_version().await;
    with_cors(
        Json(MachineResponse {
            schema_version: super::HUB_SCHEMA_VERSION,
            machine_id: state.machine.id,
            version: env!("CARGO_PKG_VERSION"),
            installed_version,
            capabilities: &[
                "session_index",
                "daemon_attach",
                "machine_events",
                "machine_multiplex_v2",
                "tailscale_serve",
                "cloud_device_suggestions",
                "supervisor_commands",
                "retained_command_receipts",
                "session_models",
                "operator_pairing",
                "launch_supervisor_default",
            ],
            transport: metadata.transport,
            cloud_devices: metadata.cloud_devices,
            // What a `cas factory` launch resolves before a project is chosen.
            default_supervisor_cli: crate::cli::factory::project_supervisor_cli(None)
                .unwrap_or_else(|_| cas_factory::default_supervisor_cli())
                .backend()
                .name()
                .to_owned(),
            previews: state
                .auth
                .as_ref()
                .and_then(|auth| auth.live_previews(chrono::Utc::now()).ok())
                .unwrap_or_default(),
        })
        .into_response(),
        &headers,
    )
}

/// Restart this machine's hub on the installed binary, for a hub that an
/// install left running the old one. The restart runs detached and stops this
/// process, so the answer is an acceptance, not an outcome.
async fn restart_machine_hub<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
) -> Response {
    let context = match authorize(
        &state,
        HubAction::Mutation,
        Scope::FactoryManage,
        &headers,
        "POST",
        "/v1/machine/restart",
    ) {
        Ok(context) => context,
        Err(error) if error.to_string() == "scope denied" => {
            return with_cors((StatusCode::FORBIDDEN, Json(serde_json::json!({"error":"scope_denied", "required_scope":"factory:manage"}))).into_response(), &headers);
        }
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    let audited = state.auth.clone().zip(context);
    let audit = |outcome: &str, detail: Option<String>| {
        audited.as_ref().map_or(Ok(()), |(auth, context)| {
            auth.audit_operation(context, outcome, "hub_restart", Scope::FactoryManage, &state.machine.id, detail, chrono::Utc::now())
        })
    };
    if let Err(error) = audit("requested", None) {
        return with_cors(launch_error(StatusCode::INTERNAL_SERVER_ERROR, "audit_unavailable", &error.to_string()), &headers);
    }
    let response = match state.catalog.restart_hub().await {
        Ok(()) => {
            if let Err(error) = audit("accepted", None) {
                tracing::warn!(%error, "hub restart outcome audit row could not be written");
            }
            (StatusCode::ACCEPTED, Json(serde_json::json!({"restarting": true}))).into_response()
        }
        Err(error) => {
            if let Err(audit_error) = audit("failed", Some(error.to_string())) {
                tracing::warn!(error = %audit_error, "hub restart outcome audit row could not be written");
            }
            launch_error(StatusCode::INTERNAL_SERVER_ERROR, "restart_failed", &error.to_string())
        }
    };
    with_cors(response, &headers)
}

#[derive(Deserialize)]
struct LaunchProfilesQuery {
    /// The same opaque target as POST /v1/sessions, encoded as JSON.
    target: Option<String>,
}

async fn launch_profiles<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Query(query): Query<LaunchProfilesQuery>,
    headers: HeaderMap,
) -> Response {
    if let Err(error) = authorize(
        &state,
        HubAction::MachineRead,
        Scope::MachineRead,
        &headers,
        "GET",
        "/v1/launch/profiles",
    ) {
        return with_cors(unauthorized_for(&error), &headers);
    }
    let project_cas_root = if let Some(target) = query.target {
        let target = match serde_json::from_str::<super::projects::LaunchTarget>(&target) {
            Ok(target) => target,
            Err(error) => return with_cors(launch_error(StatusCode::BAD_REQUEST, "invalid_target", &error.to_string()), &headers),
        };
        // Resolve both known-project and browse targets through the launch
        // allowlist; a caller never supplies a config path directly.
        match tokio::task::spawn_blocking(move || super::projects::resolve_launch_target(&target)).await {
            Ok(Ok(root)) => Some(root.path.join(".cas")),
            Ok(Err(error)) => return with_cors(launch_error(StatusCode::BAD_REQUEST, "invalid_target", &error.to_string()), &headers),
            Err(_) => return with_cors(launch_error(StatusCode::INTERNAL_SERVER_ERROR, "launch_failed", "could not resolve the selected project"), &headers),
        }
    } else {
        None
    };
    let claude_root = project_cas_root.clone();
    let gateway_root = project_cas_root.clone();
    let default_root = project_cas_root.clone();
    let (claude, codex, grok, agy, gateway, default_supervisor_cli) = tokio::join!(
        tokio::task::spawn_blocking(move || super::launch_env::profiles_for_project(cas_mux::SupervisorCli::Claude, claude_root.as_deref())),
        tokio::task::spawn_blocking(move || super::launch_env::profiles_for_project(cas_mux::SupervisorCli::Codex, project_cas_root.as_deref())),
        tokio::task::spawn_blocking(|| {
            super::launch_env::resolve(cas_mux::SupervisorCli::Grok, None).map(|_| Vec::new())
        }),
        tokio::task::spawn_blocking(|| {
            super::launch_env::resolve(cas_mux::SupervisorCli::Agy, None).map(|_| Vec::new())
        }),
        // New Session's worker route for this project; absent without a target.
        tokio::task::spawn_blocking(move || gateway_root.map(|root| gateway_route_option(&root))),
        // The supervisor a launch of this project starts when the operator
        // picks none; absent without a target or when its settings do not resolve.
        tokio::task::spawn_blocking(move || {
            let cli = crate::cli::factory::project_supervisor_cli(Some(&default_root?)).ok()?;
            Some(cli.backend().name())
        }),
    );
    with_cors(
        Json(serde_json::json!({
            "claude": profile_envelope(claude),
            "codex": profile_envelope(codex),
            "grok": profile_envelope(grok),
            "agy": profile_envelope(agy),
            "gateway": gateway.ok().flatten(),
            "default_supervisor_cli": default_supervisor_cli.ok().flatten(),
        }))
        .into_response(),
        &headers,
    )
}

/// The gateway choice New Session offers, with any readiness reason made
/// home-relative so no absolute path crosses the wire.
fn gateway_route_option(project_cas_root: &std::path::Path) -> cas_mux::gateway::SessionRouteOption {
    let mut option = cas_mux::gateway::session_route_option(project_cas_root);
    if let (Some(reason), Some(home)) = (option.reason.as_mut(), dirs::home_dir()) {
        *reason = reason.replace(&home.display().to_string(), "~");
    }
    option
}

#[derive(Serialize)]
struct ProfileEnvelope {
    installed: bool,
    profiles: Vec<super::launch_env::LaunchProfile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
}

fn profile_envelope(
    result: Result<
        Result<Vec<super::launch_env::LaunchProfile>, super::launch_env::LaunchError>,
        tokio::task::JoinError,
    >,
) -> ProfileEnvelope {
    match result {
        Ok(Ok(profiles)) => ProfileEnvelope {
            installed: true,
            profiles,
            error: None,
        },
        Ok(Err(super::launch_env::LaunchError::MissingBinary { .. })) => ProfileEnvelope {
            installed: false,
            profiles: Vec::new(),
            error: None,
        },
        Ok(Err(error)) => ProfileEnvelope {
            installed: true,
            profiles: Vec::new(),
            error: Some(match error {
                super::launch_env::LaunchError::ProfileMissing { .. } => "profile_missing",
                super::launch_env::LaunchError::NotLoggedIn { .. } => "not_logged_in",
                super::launch_env::LaunchError::ProbeFailed { .. }
                | super::launch_env::LaunchError::IncompatibleBinary { .. }
                | super::launch_env::LaunchError::UnprobeableBinary { .. } => "cli_probe_failed",
                super::launch_env::LaunchError::MissingBinary { .. } => unreachable!(),
            }),
        },
        Err(_) => ProfileEnvelope {
            installed: true,
            profiles: Vec::new(),
            error: Some("cli_probe_failed"),
        },
    }
}

/// Commander's counted actions (cas-0b3d). Any paired browser may report its
/// own counts; the ledger keys them by the authenticated device so a repeated
/// post replaces rather than adds.
async fn record_usage<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
    Json(batch): Json<super::usage::UsageBatch>,
) -> Response {
    let context = match authorize(&state, HubAction::Mutation, Scope::MachineRead, &headers, "POST", "/v1/usage") {
        Ok(context) => context,
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    let Some(usage) = state.usage.clone() else {
        return with_cors(launch_error(StatusCode::SERVICE_UNAVAILABLE, "usage_unavailable", "this hub keeps no usage ledger"), &headers);
    };
    let today = chrono::Utc::now().date_naive();
    if let Err(detail) = super::usage::validate(&batch, today) {
        return with_cors(launch_error(StatusCode::BAD_REQUEST, "invalid_usage", &detail), &headers);
    }
    let device = context.map(|context| context.device_id).unwrap_or_else(|| "unauthenticated".into());
    let recorded = tokio::task::spawn_blocking(move || usage.record(&device, &batch, today)).await;
    match recorded {
        Ok(Ok(changed)) => with_cors(Json(serde_json::json!({"recorded": changed})).into_response(), &headers),
        Ok(Err(error)) => with_cors(internal_error(error), &headers),
        Err(error) => with_cors(internal_error(anyhow::anyhow!("usage writer failed: {error}")), &headers),
    }
}

async fn diagnostics<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
) -> Response {
    if let Err(error) = authorize(
        &state,
        HubAction::MachineRead,
        Scope::MachineRead,
        &headers,
        "GET",
        "/v1/diagnostics",
    ) {
        return with_cors(unauthorized_for(&error), &headers);
    }
    let tailscale = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::task::spawn_blocking(|| {
            super::tailscale::tailscale_command(&super::tailscale::tailscale_executable())
                .args(["status", "--json"])
                .output()
        }),
    )
    .await;
    let tailscale = match tailscale {
        Ok(Ok(Ok(output))) if output.status.success() => {
            serde_json::from_slice::<serde_json::Value>(&output.stdout)
                .unwrap_or_else(|_| serde_json::json!({"error":"tailscale returned invalid JSON"}))
        }
        Ok(Ok(Ok(output))) => {
            serde_json::json!({"error": format!("tailscale status exited {}", output.status)})
        }
        Ok(Ok(Err(_))) => serde_json::json!({"error":"tailscale CLI unavailable"}),
        Ok(Err(_)) => serde_json::json!({"error":"tailscale status worker failed"}),
        Err(_) => serde_json::json!({"error":"tailscale status timed out after 3s"}),
    };
    let session_count = state
        .catalog
        .list()
        .await
        .map(|items| items.len())
        .unwrap_or_default();
    with_cors(
        Json(serde_json::json!({
            "target_node": state.machine.id,
            "tailscale_status": tailscale,
            "daemon_health": {"status":"ready", "sessions":session_count},
            "checked_at": chrono::Utc::now(),
            "connection_recovery": state.recovery.snapshot(),
        }))
        .into_response(),
        &headers,
    )
}

#[derive(Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema), schemars(deny_unknown_fields))]
struct SessionsResponse {
    schema_version: u32,
    /// Browser catalog expiry shares worker_status's fresh-heartbeat band.
    freshness_threshold_secs: i64,
    sessions: Vec<HubSession>,
    /// Positive stop evidence is separate from navigation. An omitted name
    /// may be filtered or unknown, and must never retire a live attachment.
    stopped_sessions: Vec<HubSession>,
}

#[cfg(test)]
mod hub_double_schema;

#[derive(Serialize)]
struct ProjectsResponse {
    projects: Vec<super::projects::ProjectEntry>,
    browse_roots: Vec<super::projects::BrowseRoot>,
}

async fn projects<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
) -> Response {
    let context = match authorize(
        &state,
        HubAction::MachineRead,
        Scope::MachineRead,
        &headers,
        "GET",
        "/v1/projects",
    ) {
        Ok(context) => context,
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    // cas-2c559: a live session's project (cas-0273) is session data, so a
    // pairing that cannot read sessions sees only the registry's projects.
    let sessions = if context.as_ref().is_none_or(|context| context.has(Scope::SessionRead)) {
        match state.catalog.list().await {
            Ok(sessions) => sessions,
            Err(error) => return internal_error(error),
        }
    } else {
        Vec::new()
    };
    match tokio::task::spawn_blocking(move || {
        Ok::<_, anyhow::Error>(ProjectsResponse {
            projects: super::projects::list_projects(&sessions)?,
            browse_roots: super::projects::configured_launch_roots()?,
        })
    })
    .await
    {
        Ok(Ok(result)) => with_cors(Json(result).into_response(), &headers),
        Ok(Err(error)) => internal_error(error),
        Err(error) => internal_error(error.into()),
    }
}

#[derive(Deserialize)]
struct ProjectsBrowseQuery {
    root: String,
    #[serde(default)]
    path: String,
}

async fn projects_browse<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Query(query): Query<ProjectsBrowseQuery>,
    headers: HeaderMap,
) -> Response {
    if let Err(error) = authorize(
        &state,
        HubAction::MachineRead,
        Scope::MachineRead,
        &headers,
        "GET",
        "/v1/projects/browse",
    ) {
        return with_cors(unauthorized_for(&error), &headers);
    }
    match tokio::task::spawn_blocking(move || super::projects::browse(&query.root, &query.path))
        .await
    {
        Ok(Ok(result)) => with_cors(Json(result).into_response(), &headers),
        Ok(Err(_)) => with_cors(StatusCode::BAD_REQUEST.into_response(), &headers),
        Err(error) => internal_error(error.into()),
    }
}

async fn sessions<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Query(query): Query<SessionsQuery>,
    headers: HeaderMap,
) -> Response {
    if let Err(error) = authorize(
        &state,
        HubAction::SessionRead,
        Scope::SessionRead,
        &headers,
        "GET",
        "/v1/sessions",
    ) {
        return with_cors(unauthorized_for(&error), &headers);
    }
    match state.catalog.list().await {
        Ok(mut sessions) => {
            if let Some(auth) = &state.auth {
                for session in &mut sessions {
                    match dismissed_sessions::is_dismissed(auth.root(), session) {
                        Ok(dismissed) => session.dismissed = dismissed,
                        Err(error) => return internal_error(error),
                    }
                }
            }
            let stopped_sessions = sessions.iter().filter(|session| {
                session.ended.is_some() || session.liveness == super::DaemonLiveness::StaleMetadata
            }).cloned().collect();
            let sessions = supervisor_sessions(sessions, query.dormant);
            crate::timings::note_listed(sessions.iter().map(|session| session.name.as_str()));
            with_cors(
            Json(SessionsResponse {
                schema_version: super::HUB_SCHEMA_VERSION,
                freshness_threshold_secs:
                    crate::mcp::tools::service::agent_liveness::WORKER_STALE_SECS,
                stopped_sessions,
                sessions,
            })
            .into_response(),
            &headers,
        )
        },
        Err(error) => internal_error(error),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LaunchSessionRequest {
    target: super::projects::LaunchTarget,
    /// The supervisor the operator picked. Absent launches the project's own.
    supervisor_cli: Option<String>,
    workers: Option<u8>,
    name: Option<String>,
    profile: Option<String>,
    /// Worker route pinned for this session: `direct` or `gateway`. Absent
    /// keeps the project's own setting.
    routing: Option<String>,
}

async fn launch_session<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
    Json(request): Json<LaunchSessionRequest>,
) -> Response {
    let context = match authorize(
        &state,
        HubAction::Mutation,
        Scope::SessionLaunch,
        &headers,
        "POST",
        "/v1/sessions",
    ) {
        Ok(Some(context)) => context,
        Ok(None) => return with_cors(unauthorized(), &headers),
        Err(error) if error.to_string() == "scope denied" => {
            return with_cors((StatusCode::FORBIDDEN, Json(serde_json::json!({"error":"scope_denied", "required_scope":"session:launch"}))).into_response(), &headers);
        }
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    let Some(auth) = state.auth.clone() else {
        return with_cors(unauthorized(), &headers);
    };
    let launches = state.launches.clone();
    let response = match tokio::task::spawn_blocking(move || {
        launch_session_blocking(request, &auth, &context, &launches)
    })
    .await
    {
        Ok(response) => response,
        Err(error) => launch_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "launch_failed",
            &error.to_string(),
        ),
    };
    with_cors(response, &headers)
}

/// End one factory session from Commander (cas-55a4): the operator's way to
/// retire a stale session that still looks live. It needs `factory:manage`,
/// as spawning and shutting down workers does, and stops the session's daemon
/// the way `cas kill <name>` does.
#[derive(Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema), schemars(deny_unknown_fields))]
struct EndSessionReceipt {
    session: String,
    outcome: EndSessionReceiptOutcome,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(schemars::JsonSchema))]
enum EndSessionReceiptOutcome {
    Ended,
    CleanedStale,
}

async fn end_session<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path(session): Path<String>,
    headers: HeaderMap,
) -> Response {
    let uri = format!("/v1/sessions/{session}");
    let context = match authorize(
        &state,
        HubAction::Mutation,
        Scope::FactoryManage,
        &headers,
        "DELETE",
        &uri,
    ) {
        Ok(context) => context,
        Err(error) if error.to_string() == "scope denied" => {
            return with_cors((StatusCode::FORBIDDEN, Json(serde_json::json!({"error":"scope_denied", "required_scope":"factory:manage"}))).into_response(), &headers);
        }
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    if !valid_session_name(&session) {
        return with_cors(generic_not_found(), &headers);
    }
    let device = context
        .as_ref()
        .map(|context| context.device_id.clone())
        .unwrap_or_else(|| "local".to_string());
    // cas-566b (brief O8): End session was the one Commander mutation with no
    // audit row. Like launch, it is refused when the requested row cannot be
    // written, and its outcome is recorded after it runs.
    let audited = state.auth.clone().zip(context.clone());
    if let Some((auth, context)) = audited.as_ref()
        && let Err(error) = auth.audit_operation(
            context,
            "requested",
            "session_end",
            Scope::FactoryManage,
            &session,
            None,
            chrono::Utc::now(),
        )
    {
        return with_cors(
            launch_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "audit_unavailable",
                &error.to_string(),
            ),
            &headers,
        );
    }
    let name = session.clone();
    let outcome =
        tokio::task::spawn_blocking(move || crate::cli::factory::end_session_by_name(&name)).await;
    if let Some((auth, context)) = audited.as_ref() {
        let (audit_outcome, detail) = match &outcome {
            Ok(Ok(crate::cli::factory::EndSessionOutcome::NotFound)) => ("not_found", None),
            Ok(Ok(crate::cli::factory::EndSessionOutcome::Ended)) => ("ended", None),
            Ok(Ok(_)) => ("cleaned_stale", None),
            Ok(Err(error)) => ("failed", Some(error.to_string())),
            Err(error) => ("failed", Some(error.to_string())),
        };
        if let Err(error) = auth.audit_operation(
            context,
            audit_outcome,
            "session_end",
            Scope::FactoryManage,
            &session,
            detail,
            chrono::Utc::now(),
        ) {
            tracing::warn!(%error, %session, "cas-566b: End session outcome audit row could not be written");
        }
    }
    let response = match outcome {
        Ok(Ok(crate::cli::factory::EndSessionOutcome::NotFound)) => generic_not_found(),
        Ok(Ok(outcome)) => {
            let ended = outcome == crate::cli::factory::EndSessionOutcome::Ended;
            tracing::info!(session = %session, device = %device, ended, "Commander ended a factory session");
            Json(EndSessionReceipt {
                session,
                outcome: if ended { EndSessionReceiptOutcome::Ended } else { EndSessionReceiptOutcome::CleanedStale },
            })
            .into_response()
        }
        Ok(Err(error)) => launch_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "end_failed",
            &error.to_string(),
        ),
        Err(error) => launch_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "end_failed",
            &error.to_string(),
        ),
    };
    with_cors(response, &headers)
}

/// How long a structured operation's outcome is replayed for a retried
/// `op_id` (cas-566b): long enough to cover a dropped response and its retry.
const OPERATION_REPLAY_TTL: Duration = Duration::from_secs(10 * 60);

#[derive(Clone)]
struct OperationReplay {
    at: Instant,
    status: StatusCode,
    body: serde_json::Value,
}

/// `POST /v1/sessions/{s}/operations` (fleet-operations brief, cas-566b).
#[derive(Debug, Deserialize)]
struct OperationRequest {
    op_id: String,
    /// Parsed by [`parse_fleet_operation`] so an unknown or malformed kind
    /// gets a JSON error, not the extractor's plain-text 422.
    op: serde_json::Value,
    #[serde(default)]
    expected: serde_json::Value,
}

/// Parse `op` by hand so a malformed or unknown kind gets a JSON error, not
/// the extractor's plain-text 422. Every kind the wire contract names is
/// implemented (S1-S3).
fn parse_fleet_operation(op: serde_json::Value) -> Result<FleetOperation, String> {
    serde_json::from_value::<FleetOperation>(op).map_err(|error| error.to_string())
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum FleetOperation {
    /// O1: ask the session's supervisor to merge an awaiting-merge task.
    RequestMerge { task_id: String },
    /// O2: pin the session to an epic, or clear the pin.
    FocusEpic {
        #[serde(default)]
        epic_id: Option<String>,
        #[serde(default)]
        clear: bool,
    },
    /// O3: add 1-4 workers, optionally starting one on a ready task.
    SpawnWorkers {
        count: u8,
        #[serde(default)]
        task_id: Option<String>,
    },
    /// O4: pause (hold) or resume (release) a worker.
    SetWorkerHold { worker: String, hold: bool },
    /// O6: restart a worker in place; it loses its in-flight context.
    RecycleWorker { worker: String },
    /// O7: stop a worker. One worker per operation, so `expected` names it.
    ShutdownWorkers {
        workers: Vec<String>,
        #[serde(default)]
        force: bool,
    },
    /// O5: assign a task to a worker, or unassign it (null), through the
    /// supervisor's task_update (S3, cas-31f0).
    AssignTask {
        task_id: String,
        #[serde(default)]
        assignee: Option<String>,
    },
    /// O8: hand the project crown to this session's supervisor.
    BestowCrown,
}

impl FleetOperation {
    fn action(&self) -> &'static str {
        match self {
            Self::RequestMerge { .. } => "operation:request_merge",
            Self::FocusEpic { .. } => "operation:focus_epic",
            Self::SpawnWorkers { .. } => "operation:spawn_workers",
            Self::SetWorkerHold { .. } => "operation:set_worker_hold",
            Self::RecycleWorker { .. } => "operation:recycle_worker",
            Self::ShutdownWorkers { .. } => "operation:shutdown_workers",
            Self::AssignTask { .. } => "operation:assign_task",
            Self::BestowCrown => "operation:bestow_crown",
        }
    }

    /// O1 is an explicit supervisor message. Reversible and additive
    /// operations need `factory:operate`; destructive ones (restart, stop)
    /// need `factory:manage`. Release freeze decisions need only a verified
    /// pairing's baseline read scope; preview mutations are still refused.
    fn scope(&self) -> Scope {
        match self {
            Self::RequestMerge { .. } => Scope::MessageSend,
            Self::FocusEpic { .. }
            | Self::SpawnWorkers { .. }
            | Self::SetWorkerHold { .. }
            | Self::AssignTask { .. } => Scope::FactoryOperate,
            Self::RecycleWorker { .. } | Self::ShutdownWorkers { .. } | Self::BestowCrown => {
                Scope::FactoryManage
            }
        }
    }

    fn subject(&self) -> String {
        match self {
            Self::RequestMerge { task_id } => format!("task={task_id}"),
            Self::FocusEpic { epic_id, clear } => match (epic_id, clear) {
                (_, true) => "epic=<clear>".to_string(),
                (Some(epic_id), false) => format!("epic={epic_id}"),
                (None, false) => "epic=<none>".to_string(),
            },
            Self::SpawnWorkers { count, task_id } => match task_id {
                Some(task_id) => format!("count={count} task={task_id}"),
                None => format!("count={count}"),
            },
            Self::SetWorkerHold { worker, hold } => format!("worker={worker} hold={hold}"),
            Self::RecycleWorker { worker } => format!("worker={worker}"),
            Self::ShutdownWorkers { workers, force } => {
                format!("workers={} force={force}", workers.join(","))
            }
            Self::AssignTask { task_id, assignee } => format!(
                "task={task_id} assignee={}",
                assignee.as_deref().unwrap_or("<none>")
            ),
            Self::BestowCrown => "crown".to_string(),
        }
    }
}

/// One structured fleet operation from Commander (cas-566b): authorized by
/// the operation's own scope (never the terminal lease), replayed for a
/// retried `op_id`, refused as `stale` with no side effects when `expected`
/// no longer holds, audited as requested and outcome rows, and followed by a
/// `FleetChanged` event when it changed the fleet.
async fn session_operation<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path(session): Path<String>,
    headers: HeaderMap,
    Json(request): Json<OperationRequest>,
) -> Response {
    let uri = format!("/v1/sessions/{session}/operations");
    let operation = match parse_fleet_operation(request.op) {
        Ok(operation) => operation,
        Err(detail) => {
            return with_cors(
                launch_error(StatusCode::BAD_REQUEST, "invalid_operation", &detail),
                &headers,
            );
        }
    };
    let scope = operation.scope();
    let context = match authorize(&state, HubAction::Mutation, scope, &headers, "POST", &uri) {
        Ok(Some(context)) => context,
        Ok(None) => return with_cors(unauthorized(), &headers),
        Err(error) if error.to_string() == "scope denied" => {
            return with_cors(
                (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({"error":"scope_denied", "required_scope":scope.as_str()})),
                )
                    .into_response(),
                &headers,
            );
        }
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    let Some(auth) = state.auth.clone() else {
        return with_cors(unauthorized(), &headers);
    };
    let op_id = request.op_id.trim().to_string();
    if op_id.is_empty() || op_id.len() > 128 {
        return with_cors(
            launch_error(
                StatusCode::BAD_REQUEST,
                "invalid_op_id",
                "op_id must be 1-128 characters",
            ),
            &headers,
        );
    }

    let mut replays = state.operations.lock().await;
    replays.retain(|_, replay| replay.at.elapsed() < OPERATION_REPLAY_TTL);
    let key = (context.device_id.clone(), op_id.clone());
    if let Some(replay) = replays.get(&key) {
        return with_cors(
            (replay.status, Json(replay.body.clone())).into_response(),
            &headers,
        );
    }

    let sessions = match state.catalog.list().await {
        Ok(sessions) => sessions,
        Err(error) => return with_cors(internal_error(error), &headers),
    };
    let Some(cas_dir) = sessions
        .iter()
        .find(|candidate| candidate.name == session)
        .and_then(|candidate| candidate.project_dir.as_deref())
        .map(|project| std::path::Path::new(project).join(".cas"))
    else {
        return with_cors(generic_not_found(), &headers);
    };

    let now = chrono::Utc::now();
    if auth.ensure_active_context(&context, now).is_err() {
        return with_cors(
            launch_error(
                StatusCode::UNAUTHORIZED,
                "revoked",
                "device credential is no longer active",
            ),
            &headers,
        );
    }
    let action = operation.action();
    let subject = operation.subject();
    if let Err(error) = auth.audit_operation(
        &context,
        "requested",
        action,
        scope,
        &session,
        Some(subject.clone()),
        now,
    ) {
        return with_cors(
            launch_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "audit_unavailable",
                &error.to_string(),
            ),
            &headers,
        );
    }

    let attribution = verified_attribution(&context);
    let operation_session = session.clone();
    let expected = request.expected;
    let outcome =
        run_fleet_operation(cas_dir.clone(), operation_session, operation, expected, attribution).await;

    use crate::ops::fleet::OperationError;
    let (status, body, audit_outcome, detail) = match outcome {
        Ok(result) => (
            StatusCode::OK,
            serde_json::json!({"op_id": op_id, "outcome": result}),
            "allowed",
            subject,
        ),
        Err(OperationError::Stale(current)) => (
            StatusCode::CONFLICT,
            serde_json::json!({"error": "stale", "current": current}),
            "stale",
            format!("{subject}; current={current}"),
        ),
        Err(OperationError::NotFound(detail)) => (
            StatusCode::NOT_FOUND,
            serde_json::json!({"error": "not_found", "detail": detail}),
            "not_found",
            format!("{subject}; {detail}"),
        ),
        Err(OperationError::Invalid(detail)) => (
            StatusCode::BAD_REQUEST,
            serde_json::json!({"error": "invalid_operation", "detail": detail}),
            "invalid",
            format!("{subject}; {detail}"),
        ),
        Err(OperationError::Failed(detail)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({"error": "operation_failed", "detail": detail}),
            "failed",
            format!("{subject}; {detail}"),
        ),
    };
    if let Err(error) = auth.audit_operation(
        &context,
        audit_outcome,
        action,
        scope,
        &session,
        Some(detail),
        chrono::Utc::now(),
    ) {
        tracing::warn!(%error, %session, action, "cas-566b: operation outcome audit row could not be written");
    }
    if status == StatusCode::OK {
        crate::quality_ledger::intervention(&cas_dir, cas_store::InterventionKind::CommanderAction,
            format!("commander|{}|{op_id}", context.device_id),
            body["outcome"]["epic_id"].as_str().or_else(|| body["outcome"]["task_id"].as_str()),
            Some(&context.device_id), Some(action));
        state.events.fleet_changed(&session);
    }
    replays.insert(
        key,
        OperationReplay {
            at: Instant::now(),
            status,
            body: body.clone(),
        },
    );
    drop(replays);
    with_cors((status, Json(body)).into_response(), &headers)
}

/// Run one operation through the shared facade, checking `expected` first.
/// Store work runs on a blocking thread; worker operations then await the
/// same `CasService` body their MCP action runs.
/// cas-ab04 (GH #1169 part 2): body of `POST /v1/sessions/{session}/write-grants`.
#[derive(Debug, serde::Deserialize)]
struct WriteGrantRequest {
    action: String,
    task: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

async fn session_write_grant<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path(session): Path<String>,
    headers: HeaderMap,
    Json(request): Json<WriteGrantRequest>,
) -> Response {
    let uri = format!("/v1/sessions/{session}/write-grants");
    // Widening an agent's write access is a management action.
    let scope = Scope::FactoryManage;
    let context = match authorize(&state, HubAction::Mutation, scope, &headers, "POST", &uri) {
        Ok(Some(context)) => context,
        Ok(None) => return with_cors(unauthorized(), &headers),
        Err(error) if error.to_string() == "scope denied" => {
            return with_cors(
                (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({"error":"scope_denied", "required_scope":scope.as_str()})),
                )
                    .into_response(),
                &headers,
            );
        }
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    let Some(auth) = state.auth.clone() else {
        return with_cors(unauthorized(), &headers);
    };
    let grant = match request.action.as_str() {
        "grant" => true,
        "revoke" => false,
        other => {
            return with_cors(
                launch_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_action",
                    &format!("action must be grant or revoke, not {other}"),
                ),
                &headers,
            );
        }
    };
    let sessions = match state.catalog.list().await {
        Ok(sessions) => sessions,
        Err(error) => return with_cors(internal_error(error), &headers),
    };
    let Some(cas_dir) = sessions
        .iter()
        .find(|candidate| candidate.name == session)
        .and_then(|candidate| candidate.project_dir.as_deref())
        .map(|project| std::path::Path::new(project).join(".cas"))
    else {
        return with_cors(generic_not_found(), &headers);
    };
    let now = chrono::Utc::now();
    if auth.ensure_active_context(&context, now).is_err() {
        return with_cors(
            launch_error(StatusCode::UNAUTHORIZED, "revoked", "device credential is no longer active"),
            &headers,
        );
    }
    let action = if grant { "write_grant" } else { "write_revoke" };
    let subject = format!(
        "task={} path={}",
        request.task,
        request.path.as_deref().unwrap_or("*")
    );
    if let Err(error) =
        auth.audit_operation(&context, "requested", action, scope, &session, Some(subject.clone()), now)
    {
        return with_cors(
            launch_error(StatusCode::INTERNAL_SERVER_ERROR, "audit_unavailable", &error.to_string()),
            &headers,
        );
    }

    // The hub, not the caller, writes the grant, with the authenticated
    // device as its source. Agents hold no device credential.
    let attribution = verified_attribution(&context);
    let source = crate::config::operator_policy::GrantSource::CommanderDevice {
        device_id: context.device_id.clone(),
    };
    let blocking_session = session.clone();
    let outcome = tokio::task::spawn_blocking(move || -> anyhow::Result<serde_json::Value> {
        let task_store = crate::store::open_task_store(&cas_dir)?;
        let (body, receipt) = if grant {
            let recorded = crate::config::operator_policy::record_operator_grant(
                &cas_dir,
                task_store.as_ref(),
                &request.task,
                request.path.as_deref().unwrap_or_default(),
                request.mode.as_deref().unwrap_or_default(),
                request.reason.as_deref().unwrap_or_default(),
                &source,
            )?;
            let modes = recorded
                .modes
                .iter()
                .map(|mode| format!("{mode:?}").to_lowercase())
                .collect::<Vec<_>>()
                .join("+");
            let receipt = format!(
                "Operator from Commander granted write access for {}: {} ({modes}) until the task closes. Reason: {}",
                recorded.task,
                recorded.path.display(),
                recorded.reason
            );
            (serde_json::json!({"grant": recorded}), receipt)
        } else {
            let removed = crate::config::operator_policy::revoke_operator_grants(
                &cas_dir,
                task_store.as_ref(),
                &request.task,
                request.path.as_deref(),
                &source,
            )?;
            let receipt = format!(
                "Operator from Commander revoked write access for {}: {removed} grant(s) removed.",
                request.task
            );
            (serde_json::json!({"removed": removed}), receipt)
        };
        // The receipt row in the conversation: a verified operator turn.
        let summary = format!("Write access {} for {}", if grant { "granted" } else { "revoked" }, request.task);
        if let Ok(outcome) = crate::ops::fleet::enqueue_commander_message(
            &cas_dir,
            &blocking_session,
            "supervisor",
            &receipt,
            Some(&summary),
            false,
            None,
            &attribution,
        ) && matches!(outcome, cas_store::EnqueueOutcome::Created(_))
        {
            crate::ui::factory::daemon::runtime::delivery::wake_daemon_after_enqueue(&cas_dir);
        }
        Ok(body)
    })
    .await;
    let (status, body, audit_outcome) = match outcome {
        Ok(Ok(body)) => (StatusCode::OK, body, "allowed"),
        Ok(Err(error)) => (
            StatusCode::BAD_REQUEST,
            serde_json::json!({"error": "invalid_write_grant", "detail": error.to_string()}),
            "invalid",
        ),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({"error": "write_grant_failed", "detail": error.to_string()}),
            "failed",
        ),
    };
    if let Err(error) = auth.audit_operation(
        &context,
        audit_outcome,
        action,
        scope,
        &session,
        Some(subject),
        chrono::Utc::now(),
    ) {
        tracing::warn!(%error, %session, action, "cas-ab04: write-grant outcome audit row could not be written");
    }
    if status == StatusCode::OK {
        state.events.fleet_changed(&session);
    }
    with_cors((status, Json(body)).into_response(), &headers)
}

/// cas-b5c8: body of `POST /v1/operator/pairings`. The dialog names the scopes
/// the operator confirms; the hub mints exactly those or refuses.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct OperatorPairingRequest {
    origin: String,
    scopes: Vec<String>,
}

/// cas-b5c8: the one operator-only action Commander may run in place of a
/// terminal: mint a read-only pairing invitation, like `cas hub pair` with its
/// default scopes. The attestation is the device credential: a DPoP-verified,
/// non-preview device holding `pane:input`. A session or agent holds none, and
/// `cas hub pair`'s own agent-context refusal (cas-3c26) is untouched. The link
/// is returned to that device only: it is never queued to the supervisor or
/// written to the conversation, where an agent could read it.
async fn operator_pairing<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
    Json(request): Json<OperatorPairingRequest>,
) -> Response {
    const ACTION: &str = "operator_pair";
    let scope = Scope::PaneInput;
    let context = match authorize(&state, HubAction::Mutation, scope, &headers, "POST", "/v1/operator/pairings") {
        Ok(Some(context)) => context,
        Ok(None) => return with_cors(unauthorized(), &headers),
        Err(error) if error.to_string() == "scope denied" => {
            return with_cors(
                (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({"error":"scope_denied", "required_scope":scope.as_str()})),
                )
                    .into_response(),
                &headers,
            );
        }
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    let Some(auth) = state.auth.clone() else {
        return with_cors(unauthorized(), &headers);
    };
    let refused = |code: &str, detail: &str| with_cors(launch_error(StatusCode::BAD_REQUEST, code, detail), &headers);
    let confirmed = request
        .scopes
        .iter()
        .map(|scope| Scope::parse(scope))
        .collect::<anyhow::Result<std::collections::BTreeSet<_>>>();
    if confirmed.ok() != Some(Scope::default_read_only()) {
        return refused("scope_not_allowed", "Commander can only create a read-only pairing link");
    }
    // The browser pairs with `location.origin`, so mint under that spelling.
    let Ok(origin) = super::auth::canonical_origin(request.origin.trim().trim_end_matches('/')) else {
        return refused("invalid_origin", "Enter the address the other device opens Commander at, such as https://machine.tailnet.ts.net");
    };
    let now = chrono::Utc::now();
    if auth.ensure_active_context(&context, now).is_err() {
        return with_cors(
            launch_error(StatusCode::UNAUTHORIZED, "revoked", "device credential is no longer active"),
            &headers,
        );
    }
    let subject = format!("origin={origin} scopes=machine:read,session:read,pane:read");
    if let Err(error) = auth.audit_operator_action(&context, "requested", ACTION, scope, subject.clone(), now) {
        return with_cors(
            launch_error(StatusCode::INTERNAL_SERVER_ERROR, "audit_unavailable", &error.to_string()),
            &headers,
        );
    }
    let prefill = super::PairingPrefill {
        hub_url: state.publication.lock().unwrap().metadata.transport.public_url.clone(),
        machine_label: hostname::get()
            .ok()
            .and_then(|name| name.into_string().ok())
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty()),
    };
    let minted = auth
        .mint_pairing(&origin, Scope::default_read_only(), now)
        .map(|invitation| invitation.with_prefill(prefill));
    let (status, body, outcome) = match &minted {
        Ok(invitation) => {
            let mut body = serde_json::to_value(invitation).unwrap_or_default();
            body["origin"] = origin.clone().into();
            body["qr"] = qrcode::QrCode::new(invitation.url.as_bytes())
                .map(|code| {
                    let modules: String = code
                        .to_colors()
                        .into_iter()
                        .map(|color| if color == qrcode::Color::Dark { '1' } else { '0' })
                        .collect();
                    serde_json::json!({"size": code.width(), "modules": modules})
                })
                .unwrap_or_default();
            (StatusCode::OK, body, "allowed")
        }
        Err(error) => {
            tracing::warn!(%error, "cas-b5c8: Commander pairing could not be minted");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({"error": "pairing_failed"}),
                "failed",
            )
        }
    };
    if let Err(error) = auth.audit_operator_action(&context, outcome, ACTION, scope, subject, chrono::Utc::now()) {
        tracing::warn!(%error, "cas-b5c8: Commander pairing outcome audit row could not be written");
    }
    let mut response = with_cors((status, Json(body)).into_response(), &headers);
    // The body carries a one-time credential.
    response.headers_mut().insert("cache-control", HeaderValue::from_static("no-store"));
    response
}

async fn run_fleet_operation(
    cas_dir: std::path::PathBuf,
    session: String,
    operation: FleetOperation,
    expected: serde_json::Value,
    attribution: MessageAttribution,
) -> Result<serde_json::Value, crate::ops::fleet::OperationError> {
    use crate::ops::fleet::{self, OperationError, WorkerExpected, WorkerOperation};
    let (kind, worker, operation) = match operation {
        FleetOperation::SpawnWorkers { count, task_id } => {
            if !(1..=4).contains(&count) {
                return Err(OperationError::Invalid(
                    "count must be between 1 and 4".to_string(),
                ));
            }
            (
                "spawn_workers",
                None,
                WorkerOperation::Spawn { count, task_id },
            )
        }
        FleetOperation::SetWorkerHold { worker, hold } => (
            "set_worker_hold",
            Some(worker.clone()),
            WorkerOperation::Hold { worker, hold },
        ),
        FleetOperation::RecycleWorker { worker } => (
            "recycle_worker",
            Some(worker.clone()),
            WorkerOperation::Recycle { worker },
        ),
        FleetOperation::ShutdownWorkers { workers, force } => {
            let [worker] = <[String; 1]>::try_from(workers).map_err(|_| {
                OperationError::Invalid(
                    "shutdown_workers stops exactly one worker per operation".to_string(),
                )
            })?;
            (
                "shutdown_workers",
                Some(worker.clone()),
                WorkerOperation::Shutdown { worker, force },
            )
        }
        // O5 runs the supervisor's async task_update on the hub's runtime.
        FleetOperation::AssignTask { task_id, assignee } => {
            return run_assign_task(
                &cas_dir,
                &task_id,
                assignee.as_deref(),
                expected,
                &attribution,
            )
            .await;
        }
        other => {
            return tokio::task::spawn_blocking(move || {
                run_store_operation(&cas_dir, &session, other, expected, &attribution)
            })
            .await
            .unwrap_or_else(|error| Err(OperationError::Failed(error.to_string())));
        }
    };
    if let Some(worker) = worker {
        let expected: WorkerExpected = serde_json::from_value(expected).map_err(|error| {
            OperationError::Invalid(format!(
                "expected must name the worker and the generation you saw: {error}"
            ))
        })?;
        let (dir, name) = (cas_dir.clone(), session.clone());
        tokio::task::spawn_blocking(move || {
            fleet::check_worker_generation(&dir, &name, &worker, &expected)
        })
        .await
        .unwrap_or_else(|error| Err(OperationError::Failed(error.to_string())))?;
    }
    let detail = fleet::run_worker_operation(&cas_dir, &session, operation).await?;
    Ok(serde_json::json!({"kind": kind, "detail": detail}))
}

/// O1 and O2: operations that only touch the session's stores.
fn run_store_operation(
    cas_dir: &std::path::Path,
    session: &str,
    operation: FleetOperation,
    expected: serde_json::Value,
    attribution: &MessageAttribution,
) -> Result<serde_json::Value, crate::ops::fleet::OperationError> {
    use crate::ops::fleet::{self, FocusEpic, OperationError};
    match operation {
        FleetOperation::RequestMerge { task_id } => {
            let expected: fleet::RequestMergeExpected = serde_json::from_value(expected)
                .map_err(|error| {
                    OperationError::Invalid(format!(
                        "expected must name the task's status and tip: {error}"
                    ))
                })?;
            let notification_id =
                fleet::request_merge(cas_dir, session, &task_id, &expected, attribution)?;
            Ok(serde_json::json!({
                "kind": "request_merge",
                "task_id": task_id,
                "notification_id": notification_id,
            }))
        }
        FleetOperation::FocusEpic { epic_id, clear } => {
            #[derive(Deserialize)]
            struct Expected {
                epic_id: Option<String>,
            }
            let expected: Expected = serde_json::from_value(expected).map_err(|error| {
                OperationError::Invalid(format!(
                    "expected must name the epic the session is focused on (or null): {error}"
                ))
            })?;
            let current = fleet::pinned_epic(session);
            if current != expected.epic_id {
                return Err(OperationError::Stale(
                    serde_json::json!({"epic_id": current}),
                ));
            }
            let request = match (clear, epic_id.as_deref().map(str::trim)) {
                (true, _) => FocusEpic::Clear,
                (false, Some(epic_id)) if !epic_id.is_empty() => FocusEpic::Pin {
                    epic_id,
                    delivery_mode: None,
                },
                _ => {
                    return Err(OperationError::Invalid(
                        "focus_epic needs an epic_id or clear=true".to_string(),
                    ));
                }
            };
            let cas_root = cas_dir;
            let text = fleet::focus_epic(cas_root, session, request)?;
            let now = fleet::pinned_epic(session);
            Ok(serde_json::json!({
                "kind": "focus_epic",
                "epic_id": now,
                "prior_epic_id": current,
                "detail": text,
                // S3 (cas-31f0): Undo sends this as a new operation.
                "inverse": fleet::focus_epic_inverse(current.as_deref(), now.as_deref()),
            }))
        }
        FleetOperation::BestowCrown => fleet::bestow_crown(cas_dir, session),
        worker => Err(OperationError::Failed(format!(
            "{} is a worker operation, not a store operation",
            worker.action()
        ))),
    }
}

/// O5 (S3, cas-31f0): the precondition names the task's `updated_at` and
/// assignee as the operator saw them.
async fn run_assign_task(
    cas_dir: &std::path::Path,
    task_id: &str,
    assignee: Option<&str>,
    expected: serde_json::Value,
    attribution: &MessageAttribution,
) -> Result<serde_json::Value, crate::ops::fleet::OperationError> {
    use crate::ops::fleet::{self, OperationError};
    let expected: fleet::AssignTaskExpected = serde_json::from_value(expected).map_err(|error| {
        OperationError::Invalid(format!(
            "expected must name the task's updated_at and current assignee (or null): {error}"
        ))
    })?;
    fleet::assign_task(cas_dir, task_id, assignee, &expected, attribution).await
}

fn launch_error(status: StatusCode, code: &str, detail: &str) -> Response {
    (
        status,
        Json(serde_json::json!({"error":code, "detail":detail})),
    )
        .into_response()
}

fn selected_profile<'a>(
    name: &str,
    profiles: &'a [super::launch_env::LaunchProfile],
) -> Result<&'a str, (StatusCode, &'static str)> {
    match profiles.iter().find(|row| row.name == name) {
        Some(row) if row.logged_in => Ok(&row.name),
        Some(_) => Err((StatusCode::UNPROCESSABLE_ENTITY, "not_logged_in")),
        None => Err((StatusCode::BAD_REQUEST, "invalid_profile")),
    }
}

#[cfg(test)]
mod launch_profile_tests {
    use super::*;

    #[test]
    fn only_listed_logged_in_profiles_are_selectable() {
        let rows = vec![
            super::super::launch_env::LaunchProfile {
                name: "ready".into(),
                logged_in: true,
                is_default: false,
                recommendation: None,
                usage: None, windows: Vec::new(), usage_observed_at: None, usage_source: None, usage_last_read_at: None,
                exclusion: None,
            },
            super::super::launch_env::LaunchProfile {
                name: "signed-out".into(),
                logged_in: false,
                is_default: true,
                recommendation: None,
                usage: None, windows: Vec::new(), usage_observed_at: None, usage_source: None, usage_last_read_at: None,
                exclusion: None,
            },
        ];
        assert_eq!(selected_profile("ready", &rows), Ok("ready"));
        assert_eq!(
            selected_profile("signed-out", &rows),
            Err((StatusCode::UNPROCESSABLE_ENTITY, "not_logged_in"))
        );
        assert_eq!(
            selected_profile("unknown", &rows),
            Err((StatusCode::BAD_REQUEST, "invalid_profile"))
        );
    }

    #[test]
    fn launch_request_accepts_profile_and_rejects_extra_fields() {
        let body = r#"{"target":{"kind":"project","id":"known"},"supervisor_cli":"claude","profile":"support@petrastella.io"}"#;
        let request: LaunchSessionRequest = serde_json::from_str(body).unwrap();
        assert_eq!(request.profile.as_deref(), Some("support@petrastella.io"));
        assert_eq!(request.supervisor_cli.as_deref(), Some("claude"));
        let unpicked = r#"{"target":{"kind":"project","id":"known"}}"#;
        let request: LaunchSessionRequest = serde_json::from_str(unpicked).unwrap();
        assert_eq!(request.supervisor_cli, None);
        let extra = r#"{"target":{"kind":"project","id":"known"},"supervisor_cli":"claude","profile":"main","args":[]}"#;
        assert!(serde_json::from_str::<LaunchSessionRequest>(extra).is_err());
    }

    #[test]
    fn missing_cli_keeps_the_other_profiles_available() {
        let missing = profile_envelope(Ok(Err(
            super::super::launch_env::LaunchError::MissingBinary { cli: "codex" },
        )));
        let available = profile_envelope(Ok(Ok(vec![super::super::launch_env::LaunchProfile {
            name: "support@petrastella.io".into(),
            logged_in: true,
            is_default: true,
            recommendation: None,
            usage: None, windows: Vec::new(), usage_observed_at: None, usage_source: None, usage_last_read_at: None,
            exclusion: None,
        }])));
        let body = serde_json::json!({"claude": available, "codex": missing});
        assert_eq!(
            body["claude"]["profiles"][0]["name"],
            "support@petrastella.io"
        );
        assert_eq!(
            body["codex"],
            serde_json::json!({"installed":false,"profiles":[]})
        );
        let absent_claude = profile_envelope(Ok(Err(
            super::super::launch_env::LaunchError::MissingBinary { cli: "claude" },
        )));
        assert_eq!(serde_json::to_value(absent_claude).unwrap(), body["codex"]);
        for error in [
            super::super::launch_env::LaunchError::ProbeFailed {
                cli: "codex",
                detail: "status probe timed out".into(),
            },
            super::super::launch_env::LaunchError::IncompatibleBinary {
                minimum_version: "2.1.280", detail: "Claude Code is 2.1.279".into(),
            },
            super::super::launch_env::LaunchError::UnprobeableBinary {
                detail: "Claude Code --version timed out".into(),
            },
        ] {
            let failed = profile_envelope(Ok(Err(error)));
            assert_eq!(
                serde_json::to_value(failed).unwrap(),
                serde_json::json!({
                    "installed":true,"profiles":[],"error":"cli_probe_failed"
                })
            );
        }
    }
}

fn launch_session_blocking(
    request: LaunchSessionRequest,
    auth: &AuthStore,
    context: &AuthContext,
    launches: &Mutex<HashMap<std::path::PathBuf, (String, Instant, String)>>,
) -> Response {
    let mut trace = crate::timings::Trace::new(crate::timings::Kind::Launch);
    trace.mark("accepted");
    let picked_cli = match request
        .supervisor_cli
        .as_deref()
        .map(str::parse::<cas_mux::SupervisorCli>)
    {
        None => None,
        Some(Ok(cli)) if commander_launches(cli) => Some(cli),
        Some(_) => {
            return launch_error(
                StatusCode::BAD_REQUEST,
                "invalid_supervisor_cli",
                "use claude, codex, grok, or agy",
            );
        }
    };
    let workers = request.workers.unwrap_or(0);
    if workers > 16 {
        return launch_error(
            StatusCode::BAD_REQUEST,
            "invalid_workers",
            "workers must be between 0 and 16",
        );
    }
    if request
        .name
        .as_deref()
        .is_some_and(|name| !valid_session_name(name))
    {
        return launch_error(
            StatusCode::BAD_REQUEST,
            "invalid_name",
            "name must be non-empty, not . or .., and contain no path separators",
        );
    }

    let root = match super::projects::resolve_launch_target(&request.target) {
        Ok(root) => root.path,
        Err(error) => {
            return launch_error(
                StatusCode::BAD_REQUEST,
                "invalid_target",
                &error.to_string(),
            );
        }
    };
    trace.mark("resolve_target");
    let project_cas_root = root.join(".cas");
    let supervisor_cli = match picked_cli {
        Some(cli) => cli,
        None => match crate::cli::factory::project_supervisor_cli(Some(&project_cas_root)) {
            Ok(cli) if commander_launches(cli) => cli,
            Ok(cli) => {
                return launch_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_supervisor_cli",
                    &format!(
                        "this project's supervisor is {}; pick claude, codex, grok, or agy",
                        cli.backend().name()
                    ),
                );
            }
            Err(error) => {
                return launch_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_supervisor_cli",
                    &error.to_string(),
                );
            }
        },
    };
    let clis = LaunchClis::for_pick(picked_cli);
    match request.routing.as_deref() {
        None | Some("direct") => {}
        Some("gateway") => {
            let option = gateway_route_option(&project_cas_root);
            if !option.available {
                return launch_error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "gateway_unavailable",
                    option.reason.as_deref().unwrap_or("the home gateway is not ready"),
                );
            }
        }
        Some(_) => {
            return launch_error(StatusCode::BAD_REQUEST, "invalid_routing", "routing must be direct or gateway");
        }
    }
    let chosen_profile = if let Some(profile) = request.profile.as_deref() {
        let profiles = match super::launch_env::profiles_for_project(supervisor_cli, Some(&project_cas_root)) {
            Ok(profiles) => profiles,
            Err(error) => {
                return launch_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "cli_probe_failed",
                    &error.to_string(),
                );
            }
        };
        match selected_profile(profile, &profiles) {
            Ok(name) => name.to_owned(),
            Err((status, code)) => {
                return launch_error(status, code, "selected profile is unavailable for this CLI");
            }
        }
    } else {
        match super::launch_env::default_profile_name_for_project(supervisor_cli, Some(&project_cas_root)) {
            Ok(profile) => profile,
            Err(error) => {
                return launch_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "cli_probe_failed",
                    &error.to_string(),
                );
            }
        }
    };

    trace.mark("probe_profiles");
    let mut pending = match launches.lock() {
        Ok(lock) => lock,
        Err(_) => {
            return launch_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "launch_failed",
                "launch lock poisoned",
            );
        }
    };
    // The lock covers both the live-session check and process spawn. A pending
    // name bridges the period before the daemon writes its metadata.
    let sessions = match crate::ui::factory::SessionManager::new().list_sessions() {
        Ok(sessions) => sessions,
        Err(error) => {
            return launch_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "session_registry_unavailable",
                &error.to_string(),
            );
        }
    };
    if let Some(existing) = sessions.iter().find(|session| {
        session.is_running
            && session
                .metadata
                .project_dir
                .as_deref()
                .and_then(|path| std::fs::canonicalize(path).ok())
                .as_deref()
                == Some(root.as_path())
    }) {
        pending.remove(&root);
        return (
            StatusCode::OK,
            Json(serde_json::json!({"session":existing.name, "attached":true})),
        )
            .into_response();
    }
    if let Some((name, started, profile)) = pending.get(&root) {
        if started.elapsed() < Duration::from_secs(90) {
            return (
                StatusCode::ACCEPTED,
                Json(serde_json::json!({"session":name, "attached":false, "profile":profile})),
            )
                .into_response();
        }
    }
    pending.remove(&root);

    let mut environment = match super::launch_env::resolve_for_project(supervisor_cli, Some(&chosen_profile), Some(&project_cas_root)) {
        Ok(environment) => environment,
        Err(error) => {
            let code = match error {
                super::launch_env::LaunchError::MissingBinary { .. } => "cli_missing",
                super::launch_env::LaunchError::ProfileMissing { .. } => "profile_missing",
                super::launch_env::LaunchError::NotLoggedIn { .. } => "not_logged_in",
                super::launch_env::LaunchError::ProbeFailed { .. }
                | super::launch_env::LaunchError::IncompatibleBinary { .. }
                | super::launch_env::LaunchError::UnprobeableBinary { .. } => "cli_probe_failed",
            };
            return launch_error(StatusCode::UNPROCESSABLE_ENTITY, code, &error.to_string());
        }
    };
    trace.mark("probe_environment");
    // The daemon and every worker it spawns read this pin, never a later config edit.
    if let Some(routing) = request.routing.as_deref() {
        environment.set.push((cas_mux::gateway::ROUTE_ENV.into(), routing.into()));
    }
    let name = request
        .name
        .unwrap_or_else(|| crate::ui::factory::generate_session_name(None));
    if sessions.iter().any(|session| session.name == name)
        || crate::ui::factory::metadata_path(&name).exists()
    {
        return launch_error(
            StatusCode::CONFLICT,
            "name_in_use",
            "session name already exists",
        );
    }
    trace.bind(&name);
    let now = chrono::Utc::now();
    if auth.ensure_active_context(context, now).is_err() {
        return launch_error(
            StatusCode::UNAUTHORIZED,
            "revoked",
            "device credential is no longer active",
        );
    }
    let project = root.to_string_lossy();
    if let Err(error) = auth.audit_launch(
        context,
        "requested",
        &project,
        supervisor_cli.backend().name(),
        Some(&chosen_profile),
        Some(&name),
        now,
        None,
    ) {
        return launch_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "audit_unavailable",
            &error.to_string(),
        );
    }
    let executable = match std::env::current_exe() {
        Ok(executable) => executable,
        Err(error) => {
            return launch_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "launch_failed",
                &error.to_string(),
            );
        }
    };
    let log_path = crate::ui::factory::daemon_log_path(&name);
    if let Some(parent) = log_path.parent() {
        if let Err(error) = std::fs::create_dir_all(parent) {
            return launch_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "launch_failed",
                &error.to_string(),
            );
        }
    }
    // cas-05cee: the supervisor starts with its account's shared links.
    let account_links = super::launch_env::ensure_account_links(supervisor_cli, &environment);
    for notice in &account_links {
        tracing::info!(session = %name, %notice, "account links before launch");
    }
    let placement = match spawn_factory_daemon(
        &executable,
        &root,
        &name,
        workers,
        clis,
        &environment,
        &log_path,
    ) {
        Ok(placement) => placement,
        Err(error) => {
            return launch_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "containment_unavailable",
                &error.to_string(),
            );
        }
    };
    trace.mark("spawn");
    crate::timings::expect_listed(&name);
    if let Err(error) = auth.audit_launch(
        context,
        "allowed",
        &project,
        supervisor_cli.backend().name(),
        Some(&chosen_profile),
        Some(&name),
        now,
        Some(&placement),
    ) {
        tracing::warn!(session = %name, %error, "launched factory but could not write placement audit");
    }
    pending.insert(root, (name.clone(), Instant::now(), chosen_profile.clone()));
    (
        StatusCode::ACCEPTED,
        Json(serde_json::json!({"session":name, "attached":false, "placement":placement, "profile":chosen_profile, "account_links":account_links})),
    )
        .into_response()
}

fn commander_launches(cli: cas_mux::SupervisorCli) -> bool {
    matches!(
        cli,
        cas_mux::SupervisorCli::Claude
            | cas_mux::SupervisorCli::Codex
            | cas_mux::SupervisorCli::Grok
            | cas_mux::SupervisorCli::Agy
    )
}

/// The harness flags of one Commander launch. `--supervisor-cli` is passed
/// only for a supervisor the operator picked, so an untouched default leaves
/// the slot to the project's and the user's settings.
#[derive(Clone, Copy)]
struct LaunchClis {
    supervisor: Option<cas_mux::SupervisorCli>,
    worker: cas_mux::SupervisorCli,
}

impl LaunchClis {
    /// `--worker-cli` stays what Commander has always sent, so the
    /// supervisor's stock default never reaches worker routing: the picked
    /// supervisor, else the host's `[llm]` supervisor harness, else Claude.
    fn for_pick(picked: Option<cas_mux::SupervisorCli>) -> Self {
        let worker = picked.unwrap_or_else(|| {
            crate::config::Config::load(&crate::store::known_repos::host_cas_dir())
                .ok()
                .and_then(|config| config.llm)
                .and_then(|llm| llm.supervisor.and_then(|role| role.harness).or(llm.harness))
                .and_then(|harness| harness.parse::<cas_mux::SupervisorCli>().ok())
                .filter(|cli| commander_launches(*cli))
                .unwrap_or(cas_mux::SupervisorCli::Claude)
        });
        Self { supervisor: picked, worker }
    }
}

fn factory_daemon_args(
    root: &std::path::Path,
    name: &str,
    workers: u8,
    clis: LaunchClis,
) -> Vec<std::ffi::OsString> {
    use std::ffi::OsString;
    let mut args: Vec<OsString> = vec![
        "factory".into(), "daemon".into(), "--session".into(), name.into(),
        "--cwd".into(), root.as_os_str().to_owned(), "--workers".into(),
        workers.to_string().into(),
    ];
    if let Some(cli) = clis.supervisor {
        args.push("--supervisor-cli".into());
        args.push(cli.backend().name().into());
    }
    args.push("--worker-cli".into());
    args.push(clis.worker.backend().name().into());
    args.push("--foreground".into());
    args
}

fn apply_launch_environment(
    command: &mut crate::bounded_process::Command,
    environment: &super::launch_env::LaunchEnvironment,
) {
    for key in &environment.remove { command.env_remove(key); }
    for (key, value) in &environment.set { command.env(key, value); }
}

#[cfg(target_os = "linux")]
fn systemd_unit_command(
    executable: &std::path::Path,
    root: &std::path::Path,
    name: &str,
    workers: u8,
    clis: LaunchClis,
    environment: &super::launch_env::LaunchEnvironment,
    log_path: &std::path::Path,
) -> crate::bounded_process::Command {
    use std::ffi::OsString;
    let mut command = crate::bounded_process::Command::new("systemd-run");
    command.arg("--user")
        .arg(format!("--unit=cas-factory-{name}"))
        .arg("--slice=agent.slice")
        .arg("--collect")
        .arg("--property=Type=exec")
        .arg("--property=Nice=5")
        .arg(format!("--property=StandardError=append:{}", log_path.display()))
        .arg("--property=StandardOutput=null")
        .arg(format!("--working-directory={}", root.display()));
    for (key, _) in &environment.set {
        let mut option = OsString::from("--setenv=");
        option.push(key);
        command.arg(option);
    }
    for key in &environment.remove {
        let mut option = OsString::from("--property=UnsetEnvironment=");
        option.push(key);
        command.arg(option);
    }
    command.arg("--").arg(executable)
        .args(["hub", "reap-daemon", "--session", name, "--cwd"])
        .arg(root)
        .args([
            "--workers",
            &workers.to_string(),
            "--worker-cli",
            clis.worker.backend().name(),
        ]);
    if let Some(cli) = clis.supervisor {
        command.args(["--supervisor-cli", cli.backend().name()]);
    }
    apply_launch_environment(&mut command, environment);
    command
}

#[cfg(target_os = "linux")]
fn cassy_scope_command(
    executable: &std::path::Path,
    root: &std::path::Path,
    args: &[std::ffi::OsString],
) -> crate::bounded_process::Command {
    // Positional arguments keep project paths and names out of shell source.
    let mut command = crate::bounded_process::Command::new("/bin/sh");
    command.arg("-c").arg("kill -STOP $$; exec \"$@\"").arg("sh")
        .arg(executable).args(args).current_dir(root);
    command
}

fn spawn_factory_daemon(
    executable: &std::path::Path,
    root: &std::path::Path,
    name: &str,
    workers: u8,
    clis: LaunchClis,
    environment: &super::launch_env::LaunchEnvironment,
    log_path: &std::path::Path,
) -> anyhow::Result<String> {
    use crate::bounded_process::Command;
    use std::process::Stdio;
    let args = factory_daemon_args(root, name, workers, clis);
    #[cfg(target_os = "linux")]
    {
        let output = systemd_unit_command(executable, root, name, workers, clis, environment, log_path).output();
        match output {
            Ok(output) if output.status.success() => {
                return Ok(format!("systemd:cas-factory-{name}.service"));
            }
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let unavailable = stderr.contains("Failed to connect to bus")
                    || stderr.contains("No medium found")
                    || stderr.contains("No such file or directory");
                if !unavailable {
                    anyhow::bail!("systemd-run refused factory unit: {stderr}");
                }
                tracing::warn!(session = %name, %stderr, "systemd user manager unavailable; attempting separate Cassy scope");
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                tracing::warn!(session = %name, %error, "systemd-run unavailable; attempting separate Cassy scope");
            }
            Err(error) => return Err(error.into()),
        }
        let scope =
            crate::ui::factory::cgroup::create_server_scope(name, "daemon").ok_or_else(|| {
                anyhow::anyhow!("no separate Cassy cgroup available after systemd-run failed")
            })?;
        if !crate::ui::factory::cgroup::outside_current_scope(&scope) {
            crate::ui::factory::cgroup::remove_scope(&scope);
            anyhow::bail!("separate Cassy cgroup is inside the hub's own scope");
        }
        // The fixed shell command stops itself before exec.
        let mut command = cassy_scope_command(executable, root, &args);
        command.stdin(Stdio::null()).stdout(Stdio::null());
        let log = std::fs::OpenOptions::new().create(true).append(true).open(log_path)?;
        command.stderr(Stdio::from(log));
        apply_launch_environment(&mut command, environment);
        unsafe { command.pre_exec(|| {
            if libc::setsid() == -1 { return Err(std::io::Error::last_os_error()); }
            Ok(())
        }); }
        let mut child = command.spawn()?;
        let pid = child.id();
        let stopped = (0..100).any(|_| {
            let state = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
            if state.lines().any(|line| line.starts_with("State:") && line.contains('T')) { return true; }
            std::thread::sleep(Duration::from_millis(10));
            false
        });
        if !stopped {
            let _ = child.kill(); let _ = child.wait();
            crate::ui::factory::cgroup::remove_scope(&scope);
            anyhow::bail!("factory launch barrier did not stop before exec");
        }
        if let Err(error) = crate::ui::factory::cgroup::add_pid(&scope, pid) {
            let _ = child.kill(); let _ = child.wait();
            crate::ui::factory::cgroup::remove_scope(&scope);
            return Err(error.into());
        }
        if unsafe { libc::kill(pid as i32, libc::SIGCONT) } != 0 {
            let error = std::io::Error::last_os_error();
            let _ = child.kill(); let _ = child.wait();
            crate::ui::factory::cgroup::remove_scope(&scope);
            return Err(error.into());
        }
        if let Some(store) = super::DaemonExitEvidenceStore::default_for_user() {
            let _ = super::supervise_spawned_daemon(name, child, store);
        }
        return Ok(format!("cassy-scope:{}", scope.display()));
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut command = Command::new(executable);
        command.args(&args).current_dir(root).stdin(Stdio::null()).stdout(Stdio::null());
        let log = std::fs::OpenOptions::new().create(true).append(true).open(log_path)?;
        command.stderr(Stdio::from(log));
        apply_launch_environment(&mut command, environment);
        #[cfg(unix)] {
            unsafe { command.pre_exec(|| {
                if libc::setsid() == -1 { return Err(std::io::Error::last_os_error()); }
                Ok(())
            }); }
        }
        let child = command.spawn()?;
        #[cfg(unix)] if let Some(store) = super::DaemonExitEvidenceStore::default_for_user() {
            let _ = super::supervise_spawned_daemon(name, child, store);
        }
        Ok("process-session".to_string())
    }
}

#[cfg(test)]
mod launch_tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn machine_hub_launch_does_not_inherit_its_originating_project_store() {
        use std::os::unix::fs::PermissionsExt;
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        let bin = env.home().join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let grok = bin.join("grok");
        std::fs::write(&grok, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&grok, std::fs::Permissions::from_mode(0o755)).unwrap();
        env.set("CAS_ROOT", "/hub-origin/.cas");
        let environment = super::super::launch_env::resolve(cas_mux::SupervisorCli::Grok, None).unwrap();
        // Execute with the same environment application as the direct/cgroup
        // daemon path: --cwd must choose the store, not the hub's launch cwd.
        let mut child = crate::bounded_process::Command::new("/bin/sh");
        child.args(["-c", "printf '%s' \"${CAS_ROOT-unset}\""]);
        apply_launch_environment(&mut child, &environment);
        let output = child.output().unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8(output.stdout).unwrap(), "unset");
        #[cfg(target_os = "linux")]
        {
            let command = systemd_unit_command(
                std::path::Path::new("/usr/bin/cas"),
                std::path::Path::new("/projects/chosen"), "chosen", 0,
                LaunchClis { supervisor: None, worker: cas_mux::SupervisorCli::Grok }, &environment,
                std::path::Path::new("/tmp/chosen.log"),
            );
            assert!(command.get_args().any(|arg| arg == "--property=UnsetEnvironment=CAS_ROOT"),
                "the login manager's environment must also drop the originating store");
        }
    }

    #[test]
    fn daemon_arguments_keep_project_path_as_one_argument() {
        let args = factory_daemon_args(
            std::path::Path::new("/tmp/project; touch /tmp/escape"),
            "safe-session",
            2,
            LaunchClis {
                supervisor: Some(cas_mux::SupervisorCli::Codex),
                worker: cas_mux::SupervisorCli::Codex,
            },
        );
        assert_eq!(args[5], std::ffi::OsString::from("/tmp/project; touch /tmp/escape"));
        assert_eq!(args[9], std::ffi::OsString::from("codex"));
        assert_eq!(args.len(), 13);
    }

    /// The harness flags both daemon launch paths pass for a request.
    #[cfg(target_os = "linux")]
    fn launch_flags(picked: Option<cas_mux::SupervisorCli>) -> [Vec<String>; 2] {
        let clis = LaunchClis::for_pick(picked);
        let root = std::path::Path::new("/projects/demo");
        let environment = super::super::launch_env::LaunchEnvironment {
            executable: "/usr/bin/codex".into(),
            set: Vec::new(),
            remove: Vec::new(),
        };
        let unit = systemd_unit_command(
            std::path::Path::new("/usr/bin/cas"), root, "demo-1", 1, clis, &environment,
            std::path::Path::new("/tmp/demo.log"),
        );
        let flags = |args: Vec<String>| {
            args.windows(2)
                .filter(|pair| pair[0] == "--supervisor-cli" || pair[0] == "--worker-cli")
                .map(|pair| pair.join(" "))
                .collect::<Vec<_>>()
        };
        let text = |arg: &std::ffi::OsStr| arg.to_string_lossy().into_owned();
        let mut unit = flags(unit.get_args().map(text).collect());
        unit.sort();
        [
            flags(factory_daemon_args(root, "demo-1", 1, clis).iter().map(|arg| text(arg.as_os_str())).collect()),
            unit,
        ]
    }

    /// Commander passes `--supervisor-cli` only for a supervisor the operator
    /// picked, and `--worker-cli` exactly as it did before the supervisor's
    /// stock default became Codex: the pick, else the host's `[llm]`
    /// supervisor harness, else Claude.
    #[cfg(target_os = "linux")]
    #[test]
    fn launch_passes_a_supervisor_override_only_when_picked_and_keeps_worker_routing() {
        use cas_mux::SupervisorCli::{Claude, Codex};
        let env = crate::test_support::TestEnvGuard::temp_home();
        let flags = |list: &[&str]| list.iter().map(|flag| flag.to_string()).collect::<Vec<_>>();

        assert_eq!(launch_flags(None), [flags(&["--worker-cli claude"]), flags(&["--worker-cli claude"])]);
        let picked = flags(&["--supervisor-cli codex", "--worker-cli codex"]);
        assert_eq!(launch_flags(Some(Codex)), [picked.clone(), picked]);
        let picked = flags(&["--supervisor-cli claude", "--worker-cli claude"]);
        assert_eq!(launch_flags(Some(Claude)), [picked.clone(), picked]);

        std::fs::create_dir_all(env.home().join(".cas")).unwrap();
        std::fs::write(
            env.home().join(".cas/config.toml"),
            "[llm.supervisor]\nharness = \"codex\"\n",
        )
        .unwrap();
        assert_eq!(launch_flags(None), [flags(&["--worker-cli codex"]), flags(&["--worker-cli codex"])]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn systemd_unit_is_separate_and_keeps_provider_environment() {
        let environment = super::super::launch_env::LaunchEnvironment {
            executable: "/usr/bin/codex".into(),
            set: vec![("PATH".into(), "/usr/bin".into())],
            remove: vec!["INHERITED_PROFILE".into()],
        };
        let command = systemd_unit_command(
            std::path::Path::new("/usr/bin/cas"),
            std::path::Path::new("/projects/demo"), "demo-1", 0,
            LaunchClis { supervisor: None, worker: cas_mux::SupervisorCli::Codex }, &environment,
            std::path::Path::new("/tmp/demo.log"),
        );
        let args = command.get_args().map(|arg| arg.to_string_lossy().to_string()).collect::<Vec<_>>();
        assert!(args.contains(&"--unit=cas-factory-demo-1".to_string()));
        assert!(args.contains(&"--slice=agent.slice".to_string()), "{args:?}");
        assert!(args.contains(&"--property=Nice=5".to_string()), "{args:?}");
        assert!(args.contains(&"reap-daemon".to_string()));
        assert!(!args.iter().any(|arg| arg.starts_with("--property=KillMode=")));
        assert!(args.contains(&"--setenv=PATH".to_string()));
        assert!(args.contains(&"--property=UnsetEnvironment=INHERITED_PROFILE".to_string()));
        assert!(args.contains(&"/usr/bin/cas".to_string()));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn cassy_scope_fallback_uses_requested_project_as_working_directory() {
        let root = std::path::Path::new("/projects/launchproj");
        let args = factory_daemon_args(
            root,
            "demo-1",
            0,
            LaunchClis { supervisor: None, worker: cas_mux::SupervisorCli::Codex },
        );
        let command = cassy_scope_command(std::path::Path::new("/usr/bin/cas"), root, &args);
        assert_eq!(command.get_current_dir(), Some(root));
        assert!(command.get_args().any(|arg| arg == root.as_os_str()));
    }
}

async fn events<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
) -> Response {
    let context = match authorize(
        &state,
        HubAction::SessionRead,
        Scope::SessionRead,
        &headers,
        "GET",
        "/v1/events",
    ) {
        Ok(context) => context,
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    // Subscribe before snapshotting. A concurrent event can consequently be
    // replayed once and then observed live once; sequence+revision make that a
    // harmless idempotent upsert, while the ordering avoids a lost-event gap.
    let receiver = state.events.subscribe();
    let history = state.events.history();
    let metadata = Event::default().event("stream_metadata").json_data(serde_json::json!({
        "kind": "stream_metadata", "epoch": state.events.epoch.as_str(),
        "oldest_sequence": history.first().map_or(0, |event| event.sequence),
        "latest_sequence": history.last().map_or(0, |event| event.sequence),
        "retained": history.len(),
    })).expect("fixed stream metadata");
    let initial = stream::iter(vec![Ok::<Event, Infallible>(metadata)]);
    let replay = stream::iter(
        history
            .into_iter()
            .map(|event| Ok::<Event, Infallible>(machine_event_sse(event))),
    );
    let audit = state.auth.clone();
    let live_context = context.clone();
    let live = stream::unfold((receiver, false), move |(mut receiver, ended)| {
        let audit = audit.clone();
        let context = live_context.clone();
        async move {
        if ended { return None; }
            match receiver.recv().await {
                Ok(event) => {
                    Some((Ok::<Event, Infallible>(machine_event_sse(event)), (receiver, false)))
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    let request_id = context.as_ref().map(|value| value.request_id.clone()).unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                    if let Some(audit) = audit {
                        let _ = audit.audit_connection("events", false, 200, &request_id, Some("viewer_lagged"), skipped);
                    }
                    let event = Event::default().event("viewer_lagged").json_data(serde_json::json!({
                        "kind": "viewer_lagged", "skipped": skipped, "request_id": request_id,
                    })).expect("fixed lag schema");
                    // End after the explicit marker. Reconnecting snapshots
                    // retained revisions; silently skipping would lose them.
                    Some((Ok::<Event, Infallible>(event), (receiver, true)))
                },
                Err(tokio::sync::broadcast::error::RecvError::Closed) => None,
            }
        }
    });
    let auth = state.auth.clone();
    let mut ticks = tokio::time::interval(Duration::from_millis(250));
    let termination = async move {
        loop {
            // A newly-created timer may yield even on its first due tick.
            // Check the grant before that yield: buffered metadata/replay
            // must not escape before the live tail gets polled (cas-2b3a5).
            if let (Some(auth), Some(context)) = (&auth, &context) {
                if auth
                    .ensure_active_context(context, chrono::Utc::now())
                    .is_err()
                {
                    break;
                }
            }
            ticks.tick().await;
        }
    };
    let complete = stream::iter(vec![Ok::<Event, Infallible>(Event::default().event("replay_complete")
        .json_data(serde_json::json!({"kind":"replay_complete"})).expect("fixed replay marker"))]);
    let output = initial.chain(replay).chain(complete).chain(live).take_until(termination);
    with_cors(
        Sse::new(output)
            .keep_alive(KeepAlive::default())
            .into_response(),
        &headers,
    )
}

fn machine_event_sse(event: super::MachineEvent) -> Event {
    Event::default()
        .id(format!("{}.{}", event.sequence, event.revision))
        .event(format!("{:?}", event.kind).to_lowercase())
        .json_data(event)
        .expect("MachineEvent serialization is infallible")
}

async fn status<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path(session): Path<String>,
    headers: HeaderMap,
) -> Response {
    let uri = format!("/v1/sessions/{session}/status");
    if let Err(error) = authorize(
        &state,
        HubAction::SessionRead,
        Scope::SessionRead,
        &headers,
        "GET",
        &uri,
    ) {
        return with_cors(unauthorized_for(&error), &headers);
    }
    match tokio::task::spawn_blocking(move || {
        let session = crate::bridge::server::session::resolve_session_by_name(&session)?;
        let root =
            crate::bridge::server::session::cas_root_for_session_with_fallback(&session, None)?;
        crate::bridge::server::session::build_status_json(&session, &root, 20)
    })
    .await
    {
        Ok(Ok(status)) => with_cors(Json(status).into_response(), &headers),
        Ok(Err(_)) => generic_not_found(),
        Err(error) => internal_error(error.into()),
    }
}

/// Commander's Quality sheet (cas-3dd7): the session project's friction ledger,
/// per release, read-only.
async fn quality<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path(session): Path<String>,
    headers: HeaderMap,
) -> Response {
    let uri = format!("/v1/sessions/{session}/quality");
    if let Err(error) =
        authorize(&state, HubAction::SessionRead, Scope::SessionRead, &headers, "GET", &uri)
    {
        return with_cors(unauthorized_for(&error), &headers);
    }
    match tokio::task::spawn_blocking(move || {
        let session = crate::bridge::server::session::resolve_session_by_name(&session)?;
        let root =
            crate::bridge::server::session::cas_root_for_session_with_fallback(&session, None)?;
        crate::cli::ledger::quality_reports(&root, 5)
    })
    .await
    {
        Ok(Ok(quality)) => with_cors(Json(quality).into_response(), &headers),
        Ok(Err(_)) => with_cors(generic_not_found(), &headers),
        Err(error) => with_cors(internal_error(error.into()), &headers),
    }
}

/// A short-lived signed URL for viewing an artifact the session published
/// (cassy#910), so a Commander report card can open the hosted copy. The
/// machine asks Cloud with its own credentials: the browser never holds a
/// Cloud token, and the URL it gets points at the blob store's own origin.
/// Only a record Cloud committed has one; the reply says why otherwise.
async fn artifact_view_url<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path((session, artifact)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let uri = format!("/v1/sessions/{session}/artifacts/{artifact}/url");
    if let Err(error) = authorize(
        &state,
        HubAction::SessionRead,
        Scope::SessionRead,
        &headers,
        "GET",
        &uri,
    ) {
        // With CORS, so Commander reads a refused pairing as a refusal, not as
        // an unreachable machine (cas-e503).
        return with_cors(unauthorized_for(&error), &headers);
    }
    let outcome = tokio::task::spawn_blocking(move || {
        let session = crate::bridge::server::session::resolve_session_by_name(&session)?;
        let root =
            crate::bridge::server::session::cas_root_for_session_with_fallback(&session, None)?;
        let store = cas_store::SqliteArtifactStore::open(&root)?;
        let client = crate::artifacts::cloud_client(&root);
        Ok::<_, anyhow::Error>(crate::artifacts::signed_view(
            &store,
            client.as_ref(),
            &artifact,
        ))
    })
    .await;
    // Every answer carries CORS, so Commander reads a missing session or an
    // internal error as an answer rather than as an unreachable machine
    // (cas-e503).
    let response = match outcome {
        Err(error) => internal_error(error.into()),
        Ok(Err(_)) => generic_not_found(),
        Ok(Ok(Ok(signed))) => Json(serde_json::json!({
            "artifact_id": signed.artifact.id,
            "cloud_artifact_id": signed.view.artifact_id,
            "url": signed.view.url,
            "expires_at": signed.view.expires_at,
            "name": signed.view.name.unwrap_or(signed.artifact.name),
            "mime": signed.view.mime.unwrap_or(signed.artifact.mime),
            "size_bytes": signed.view.size_bytes.unwrap_or(signed.artifact.size_bytes),
        }))
        .into_response(),
        Ok(Ok(Err(error))) => artifact_view_error(error),
    };
    let mut response = with_cors(response, &headers);
    // The URL is a short-lived capability: never cache the answer.
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    response
}

/// Mint a ticket that opens one HTML page attached to the session's thread,
/// framed only by the minting device's Commander origin (cas-3aff). The page
/// is served by [`visual_page`]; an iframe or tab can't send DPoP, so the
/// ticket is the capability. The shared artifact path refuses, before any
/// fetch, a page that isn't committed HTML in this session's thread.
async fn visual_page_ticket<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path((session, artifact)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    use super::visual_pages::PAGE_MIME_ALLOWLIST;
    let uri = format!("/v1/sessions/{session}/artifacts/{artifact}/page");
    let context = match authorize(
        &state,
        HubAction::SessionRead,
        Scope::SessionRead,
        &headers,
        "POST",
        &uri,
    ) {
        Ok(Some(context)) => context,
        // A page needs a paired device's live context to recheck per fetch.
        Ok(None) => return with_cors(unauthorized(), &headers),
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    if let Err(refused) = super::artifact_proxy::issue_session_artifact_ticket(
        &state,
        &context,
        &session,
        &artifact,
        PAGE_MIME_ALLOWLIST,
    )
    .await
    {
        return with_cors(refused, &headers);
    }
    let (ticket, expires) = state
        .pages
        .issue(&session, &artifact, &context, Instant::now());
    let expires_at = chrono::Utc::now()
        + chrono::Duration::from_std(expires.saturating_duration_since(Instant::now()))
            .unwrap_or_default();
    let url = format!("/v1/pages/{ticket}/{}", urlencoding::encode(&artifact));
    let mut response = with_cors(
        Json(serde_json::json!({
            "artifact_id": artifact,
            "url": url,
            "expires_at": expires_at.to_rfc3339(),
            "mime": "text/html",
        }))
        .into_response(),
        &headers,
    );
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    response
}

#[derive(Debug, Default, Deserialize)]
struct PageQuery {
    theme: Option<String>,
}

/// Serve a visual reply page, or a passive asset it references by artifact
/// id, under the sandbox policy (cas-3aff). Bytes come through the shared
/// session artifact path with the minting device's context, rechecked live;
/// every refusal keeps Commander's own strict policy.
async fn visual_page<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path((ticket, artifact)): Path<(String, String)>,
    Query(query): Query<PageQuery>,
    headers: HeaderMap,
) -> Response {
    use super::visual_pages::{
        PAGE_MIME_ALLOWLIST, SUB_ASSET_MIME_ALLOWLIST, declare_scheme, page_csp, page_scheme,
    };
    let Some(held) = state.pages.resolve(&ticket, Instant::now()) else {
        return generic_not_found();
    };
    let is_page = artifact == held.page;
    let allowlist = if is_page {
        PAGE_MIME_ALLOWLIST
    } else {
        SUB_ASSET_MIME_ALLOWLIST
    };
    let Ok(policy) = HeaderValue::from_str(&page_csp(&held.context.controller_origin)) else {
        return generic_not_found();
    };
    let mut response = super::artifact_proxy::fetch_session_artifact(
        &state,
        held.context,
        &held.session,
        &artifact,
        &headers,
        allowlist,
    )
    .await;
    // A page is navigated to, never read by script: no origin may read it.
    response.headers_mut().remove("access-control-allow-origin");
    if let Some(scheme) = query.theme.as_deref().and_then(page_scheme)
        && response.status() == StatusCode::OK
        && is_page
        && !headers.contains_key("range")
    {
        response = declare_scheme(response, scheme).await;
    }
    if response.status().is_success() {
        let svg = response.headers().get("content-type").is_some_and(|mime| {
            mime.to_str()
                .is_ok_and(|mime| mime.eq_ignore_ascii_case("image/svg+xml"))
        });
        response
            .headers_mut()
            .insert("content-disposition", HeaderValue::from_static("inline"));
        let extensions = response.extensions_mut();
        extensions.insert(super::visual_pages::PageContentSecurityPolicy(policy));
        // cas-a473: SVG is a document when opened alone; it keeps the media
        // route's own sandbox on top of the page policy.
        if svg {
            extensions.insert(artifact_proxy::AdditionalContentSecurityPolicy(
                HeaderValue::from_static("default-src 'none'; sandbox"),
            ));
        }
    }
    response
}

/// The reply for an artifact that has no view URL, with a stable `error`
/// code Commander turns into plain words.
fn artifact_view_error(error: crate::artifacts::ViewError) -> Response {
    use crate::artifacts::ViewError;
    use crate::artifacts::cloud::ViewFailure;
    let (status, code, detail) = match &error {
        ViewError::Unknown(_) => return generic_not_found(),
        ViewError::Revoked(_) | ViewError::Cloud(ViewFailure::Revoked) => (
            StatusCode::GONE,
            "artifact_revoked",
            None,
        ),
        ViewError::NotInCloud { status } => (
            StatusCode::CONFLICT,
            "artifact_not_in_cloud",
            Some(status.clone()),
        ),
        ViewError::NotLoggedIn => (
            StatusCode::SERVICE_UNAVAILABLE,
            "cloud_not_configured",
            None,
        ),
        ViewError::Cloud(ViewFailure::NotCommitted { status, .. }) => (
            StatusCode::CONFLICT,
            "artifact_not_committed",
            status.clone(),
        ),
        ViewError::Cloud(ViewFailure::NotFound { .. }) => {
            (StatusCode::NOT_FOUND, "cloud_artifact_not_found", None)
        }
        ViewError::Cloud(ViewFailure::NotLive { .. }) => (
            StatusCode::SERVICE_UNAVAILABLE,
            "cloud_storage_not_live",
            None,
        ),
        ViewError::Cloud(ViewFailure::Failed { .. }) => {
            (StatusCode::BAD_GATEWAY, "cloud_failed", None)
        }
        ViewError::Store(_) => {
            return internal_error(anyhow::anyhow!("{error}"));
        }
    };
    // The failing interaction goes to the machine's log, not to the browser.
    tracing::warn!(%error, code, "artifact view URL unavailable");
    (
        status,
        Json(serde_json::json!({ "error": code, "status": detail })),
    )
        .into_response()
}

#[derive(Debug, Default, Deserialize)]
struct AttachQuery {
    #[serde(default)]
    panes: String,
    #[serde(default)]
    ticket: String,
}

/// Accepts `1`, `true`, `yes`, or `on` as an enabled query flag.
fn flag<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    let raw = String::deserialize(deserializer)?;
    Ok(matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    ))
}

#[derive(Debug, Deserialize, Default)]
struct SessionsQuery {
    /// Dormant sessions are hidden by default, but remain discoverable for
    /// recovery when the Commander explicitly asks to show them.
    #[serde(default, deserialize_with = "flag")]
    dormant: bool,
}

/// The catalog lists every running supervisor-led daemon, including dormant
/// supervisors and supervisors which have not spawned workers yet. Stopped
/// sessions are never navigation destinations. A row with no supervisor is never listed:
/// Commander has no one to talk to there (cas-f285 retired `workers=1`, which
/// only the removed Terminal view's "Show workers" sent).
pub(crate) fn supervisor_sessions(sessions: Vec<HubSession>, _reveal_dormant: bool) -> Vec<HubSession> {
    sessions
        .into_iter()
        .filter(|session| {
            session.ended.is_none() && session.liveness == super::DaemonLiveness::Live
        })
        .filter(|session| !session.supervisor.trim().is_empty())
        .collect()
}

async fn attach<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path(session): Path<String>,
    Query(query): Query<AttachQuery>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let origin = origin(&headers);
    let endpoint = format!("/v1/sessions/{session}/attach");
    let socket_auth = if let Some(auth) = &state.auth {
        let Some(origin) = origin.as_deref() else {
            return unauthorized();
        };
        match auth.consume_ws_ticket(
            &query.ticket,
            origin,
            &session,
            &endpoint,
            chrono::Utc::now(),
        ) {
            Ok(context) if context.has(Scope::PaneRead) => Some((auth.clone(), context)),
            _ => return unauthorized(),
        }
    } else {
        if !authorized(&state, HubAction::PaneRead, &headers) {
            return unauthorized();
        }
        None
    };
    let sessions = match state.catalog.list().await {
        Ok(sessions) => sessions,
        Err(error) => return internal_error(error),
    };
    let Some(candidate) = sessions
        .into_iter()
        .find(|candidate| candidate.name == session)
    else {
        return generic_not_found();
    };
    let Some(port) = candidate.ws_port else {
        return generic_not_found();
    };
    let daemon_identity = candidate.daemon_identity;
    let panes: Vec<String> = query
        .panes
        .split(',')
        .filter(|pane| !pane.is_empty())
        .map(str::to_owned)
        .collect();
    let connector = state.connector.clone();
    upgrade
        .on_upgrade(move |socket| {
            proxy_socket(
                socket,
                connector,
                session,
                port,
                panes,
                daemon_identity,
                socket_auth,
            )
        })
        .into_response()
}

async fn proxy_socket(
    socket: WebSocket,
    connector: DaemonConnector,
    session: String,
    port: u16,
    panes: Vec<String>,
    daemon_identity: Option<super::DaemonIdentity>,
    auth: Option<(AuthStore, AuthContext)>,
) {
    let Ok(mut viewer) = connector
        .attach(&session, port, panes, daemon_identity)
        .await
    else {
        return;
    };
    let mut worker_gate = super::WorkerGate::new();
    let (mut sink, mut source) = socket.split();
    // MessageQueued and ConversationHistory have no socket field: retain the
    // authenticated submitter's correlation id so only that socket receives
    // its private response.
    let mut pending_message_refs = PendingRefs::new();
    let mut read_audit = ReadAudit::default();
    let mut revocations = auth
        .as_ref()
        .map(|(store, _)| store.subscribe_revocations());
    let revalidation_period = std::time::Duration::from_millis(250);
    let mut revalidation = tokio::time::interval_at(
        tokio::time::Instant::now() + revalidation_period,
        revalidation_period,
    );
    revalidation.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            frame = viewer.recv() => match frame {
                Ok(frame) => {
                    let Some(frame) = worker_gate.admit(frame) else { continue };
                    if !operator_reply_allowed(&auth, &frame.bytes) {
                        continue;
                    }
                    if !operator_message_allowed(&auth, &frame.bytes) {
                        continue;
                    }
                    if !admit_correlated_daemon_frame(
                        &mut pending_message_refs,
                        &session,
                        &auth,
                        &frame.bytes,
                    ) {
                        continue;
                    }
                    trace_conversation_history_relay(&session, &frame.bytes);
                    if sink.send(Message::Binary(frame.bytes.into())).await.is_err() {
                        break;
                    }

                }
                Err(ViewerRecvError::Lagged { skipped }) => {
                    let error = serde_json::json!({"error":"viewer_lagged","skipped":skipped});
                    let _ = sink.send(Message::Text(error.to_string().into())).await;
                    break;
                }
                Err(ViewerRecvError::Closed) => break,
            },
            incoming = source.next() => match incoming {
                Some(Ok(Message::Ping(_))) | Some(Ok(Message::Pong(_))) => {}
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(Message::Text(text))) => {
                    let client_ref = client_correlation_ref(text.as_bytes());
                    if let Some((client_ref, kind)) = &client_ref {
                        pending_message_refs.insert((session.clone(), client_ref.clone()), *kind);
                    }
                    if let Err(failure) = handle_client_message(&connector, &session, &auth, text.as_bytes(), &mut read_audit).await {
                        if let Some((client_ref, _)) = &client_ref {
                            pending_message_refs.remove(&(session.clone(), client_ref.to_owned()));
                        }
                        let error = legacy_send_error(&failure, client_ref.as_ref().map(|(r, _)| r.as_str()));
                        let _ = sink.send(Message::Text(error.to_string().into())).await;
                        // cas-0653: this socket's daemon upstream is gone.
                        // Closing it (not with 1000) makes the browser attach
                        // again, which restarts the upstream, and the held
                        // send goes out on that live attach.
                        if is_upstream_unavailable(&failure) {
                            let _ = sink.send(Message::Close(None)).await;
                            break;
                        }
                    }
                }
                Some(Ok(Message::Binary(bytes))) => {
                    let client_ref = client_correlation_ref(&bytes);
                    if let Some((client_ref, kind)) = &client_ref {
                        pending_message_refs.insert((session.clone(), client_ref.clone()), *kind);
                    }
                    if let Err(failure) = handle_client_message(&connector, &session, &auth, &bytes, &mut read_audit).await {
                        if let Some((client_ref, _)) = &client_ref {
                            pending_message_refs.remove(&(session.clone(), client_ref.to_owned()));
                        }
                        let error = legacy_send_error(&failure, client_ref.as_ref().map(|(r, _)| r.as_str()));
                        let _ = sink.send(Message::Text(error.to_string().into())).await;
                        // cas-0653: this socket's daemon upstream is gone.
                        // Closing it (not with 1000) makes the browser attach
                        // again, which restarts the upstream, and the held
                        // send goes out on that live attach.
                        if is_upstream_unavailable(&failure) {
                            let _ = sink.send(Message::Close(None)).await;
                            break;
                        }
                    }
                }
            },
            revoked = async {
                match revocations.as_mut() {
                    Some(receiver) => receiver.recv().await.ok(),
                    None => futures_util::future::pending().await,
                }
            } => {
                if revoked.as_deref() == auth.as_ref().map(|(_, context)| context.device_id.as_str()) {
                    let _ = sink.send(Message::Close(None)).await;
                    break;
                }
            }
            revoked_on_disk = async {
                let Some((store, context)) = auth.as_ref() else {
                    return futures_util::future::pending::<bool>().await;
                };
                revalidation.tick().await;
                let store = store.clone();
                let context = context.clone();
                tokio::task::spawn_blocking(move || {
                    store
                        .ensure_active_context(&context, chrono::Utc::now())
                        .is_err()
                })
                .await
                .unwrap_or(true)
            } => {
                if revoked_on_disk {
                    let _ = sink.send(Message::Close(None)).await;
                    break;
                }
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum ClientPermissionRequired {
    #[error("This device's pairing is no longer accepted. Pair this device again, then retry.")]
    Pairing,
    #[error("This device was paired without supervisor messages. Pair this device again with message:send to send messages.")]
    MessageSend,
    #[error("This device was paired without terminal typing. Pair this device again with pane:input to type in the terminal.")]
    PaneInput,
}

/// Keep the first allowed read as authorization evidence, then summarize the
/// stream once this socket closes. Denials, sends and mutations remain individual.
#[derive(Default)]
struct ReadAudit {
    auth: Option<(AuthStore, AuthContext)>,
    sessions: std::collections::BTreeMap<String, (u64, u64)>,
}

impl ReadAudit {
    fn record(
        &mut self,
        store: &AuthStore,
        context: &AuthContext,
        session: &str,
        bytes: usize,
        now: chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<()> {
        let counts = self.sessions.entry(session.to_owned()).or_default();
        if counts.0 == 0 {
            store.audit(Some(context), "allowed", "websocket_read", Some(Scope::PaneRead), Some(session), now)?;
        }
        self.auth.get_or_insert_with(|| (store.clone(), context.clone()));
        counts.0 += 1;
        counts.1 += bytes as u64;
        Ok(())
    }
}

impl Drop for ReadAudit {
    fn drop(&mut self) {
        let Some((store, context)) = &self.auth else { return };
        for (session, (frames, bytes)) in &self.sessions {
            if *frames == 0 { continue; }
            let detail = serde_json::json!({"frames": frames, "bytes": bytes}).to_string();
            if let Err(error) = store.audit_operation(
                context, "allowed", "websocket_read_summary", Scope::PaneRead, session,
                Some(detail), chrono::Utc::now(),
            ) {
                tracing::warn!(session, %error, "read stream summary audit not written");
            }
        }
    }
}

async fn handle_client_message(
    connector: &DaemonConnector,
    session: &str,
    auth: &Option<(AuthStore, AuthContext)>,
    bytes: &[u8],
    read_audit: &mut ReadAudit,
) -> anyhow::Result<()> {
    let (store, context) = auth.as_ref().ok_or(ClientPermissionRequired::Pairing)?;
    let now = chrono::Utc::now();
    store.ensure_active_context(context, now).map_err(|failure| {
        // A failed store read has not judged the credential. Only a rejected
        // active context proves that pairing again is the next step.
        if failure.is::<super::AuthStoreUnavailable>() {
            failure
        } else {
            failure.context(ClientPermissionRequired::Pairing)
        }
    })?;
    let mut message: ClientMessage = match serde_json::from_slice(bytes) {
        Ok(message) => message,
        Err(error) => {
            if serde_json::from_slice::<serde_json::Value>(bytes).is_ok_and(|frame| frame.get("SupervisorCommand").is_some()) {
                store.audit(Some(context), "denied", "supervisor_command_invalid", Some(Scope::PaneInput), Some(session), now)?;
            }
            return Err(error.into());
        }
    };
    let scope = required_scope(&message).context("operation is not exposed by Commander")?;
    let read_message = is_pane_read_message(&message);
    let allowed = if read_message {
        context.has(Scope::PaneRead)
    } else if matches!(&message, ClientMessage::SendMessage { .. }) {
        // A queued supervisor message does not write to the shared terminal.
        context.has(Scope::MessageSend)
    } else {
        context.has(scope) && store.has_active_lease(context, session, now)?
    };
    if !allowed {
        store.audit(
            Some(context),
            "denied",
            if read_message {
                "websocket_read"
            } else {
                "websocket_mutation"
            },
            Some(scope),
            Some(session),
            now,
        )?;
        if scope == Scope::MessageSend && !context.has(scope) {
            return Err(ClientPermissionRequired::MessageSend.into());
        }
        if scope == Scope::PaneInput && !context.has(scope) {
            return Err(ClientPermissionRequired::PaneInput.into());
        }
        anyhow::bail!("authorization refused")
    }
    if let ClientMessage::SendMessage { attribution, .. }
        | ClientMessage::SupervisorCommand { attribution, .. }
        | ClientMessage::SupervisorCommandStatus { attribution, .. }
        | ClientMessage::SupervisorCommandCancel { attribution, .. }
        | ClientMessage::SupervisorCommandStep { attribution, .. } = &mut message {
        // cas-e8df: identity comes from the authenticated device session, never
        // from what the client put in the frame. Whatever labels arrived are
        // discarded here, and `operator_verified` is only ever set on this path.
        // Everything else on the frame — `client_ref`, `in_reply_to` (the ask
        // this message answers, cas-a8ea8) — is forwarded unchanged.
        *attribution = verified_attribution(context);
    }
    if let ClientMessage::ConversationHistoryRequest { device_id, .. }
        | ClientMessage::OperatorReplyPersisted { device_id, .. }
        | ClientMessage::OperatorNoticePersisted { device_id, .. } = &mut message {
        // History is private to the authenticated paired device. Do not trust
        // a browser-supplied selector, even though this is a read operation.
        *device_id = context.device_id.clone();
    }
    if let ClientMessage::ConversationHistoryRequest {
        request_id,
        before,
        limit,
        device_id,
    } = &message
    {
        tracing::info!(
            session,
            %request_id,
            ?before,
            limit,
            device = %device_id,
            "forwarding Commander conversation history request"
        );
    }
    if let ClientMessage::SupervisorCommand { command, confirmed, client_ref, .. } = &message {
        let action = format!("supervisor_command_{command:?}").to_ascii_lowercase();
        let detail = Some(serde_json::json!({"client_ref": client_ref, "confirmed": confirmed}).to_string());
        // A refused unconfirmed command must leave a denied row, not a
        // dangling "requested" with no outcome.
        if command.needs_confirmation() && !*confirmed {
            store.audit_operation(context, "denied", &action, scope, session, detail, now)?;
            anyhow::bail!("This command needs confirmation.");
        }
        store.audit_operation(context, "requested", &action, scope, session, detail, now)?;
    }
    if let Err(error) = connector.send(session, message).await {
        // cas-a0e2: the hub accepted the device and the message, but the
        // session's daemon upstream is not there to take it. Record that,
        // so a "Not sent" has an audit row, and hand the error back
        // unchanged for the caller to answer `upstream_unavailable`.
        if let Err(audit_error) = store.audit(
            Some(context),
            "unavailable",
            if read_message {
                "websocket_read"
            } else {
                "websocket_mutation"
            },
            Some(scope),
            Some(session),
            now,
        ) {
            tracing::warn!(session, error = %audit_error, "cas-a0e2: upstream-unavailable audit not written");
        }
        return Err(error);
    }
    if read_message {
        read_audit.record(store, context, session, bytes.len(), now)
    } else {
        store.audit(Some(context), "allowed", "websocket_mutation", Some(scope), Some(session), now)
    }
}

/// The attribution a hub-authenticated Commander send carries downstream
/// (cas-e8df): every field from the device session's credential record.
pub(crate) fn verified_attribution(context: &AuthContext) -> MessageAttribution {
    MessageAttribution {
        device_id: Some(context.device_id.clone()),
        credential_id: Some(context.credential_id.clone()),
        device_label: Some(context.device_label.clone()),
        operator_label: Some(context.operator_label.clone()),
        controller_origin: Some(context.controller_origin.clone()),
        request_id: Some(context.request_id.clone()),
        scopes: context
            .scopes
            .iter()
            .map(|scope| scope.as_str().to_owned())
            .collect(),
        operator_verified: true,
    }
}

pub(crate) fn is_pane_read_message(message: &ClientMessage) -> bool {
    matches!(
        message,
        ClientMessage::SupervisorCommandStatus { .. }
            | ClientMessage::RequestPaneKeyframe { .. }
            | ClientMessage::ScrollbackRequest { .. }
            | ClientMessage::ConversationHistoryRequest { .. }
            | ClientMessage::WorkEventsRequest { .. }
            | ClientMessage::WorkEventDetailRequest { .. }
            | ClientMessage::OperatorReplyPersisted { .. }
            | ClientMessage::OperatorNoticePersisted { .. }
    )
}

async fn pairing_exchange<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
    Json(mut exchange): Json<PairingExchange>,
) -> Response {
    let Some(auth) = &state.auth else {
        return unauthorized();
    };
    if origin(&headers).as_deref() != Some(exchange.controller_origin.as_str()) {
        return unauthorized();
    }
    let bound_origin = auth
        .pairing_exchange_matches(
            &exchange.token,
            &exchange.hub_id,
            &exchange.controller_origin,
        )
        .unwrap_or(false);
    exchange.source = exchange.controller_origin.clone();
    match auth.exchange_pairing(exchange, chrono::Utc::now()) {
        Ok(credential) => with_cors(Json(credential).into_response(), &headers),
        Err(PairingExchangeError::Conflict) if bound_origin => with_cors((StatusCode::CONFLICT, Json(serde_json::json!({"error":"installation_conflict"}))).into_response(), &headers),
        Err(PairingExchangeError::Throttled {
            retry_after_seconds,
        }) if bound_origin => with_cors(pairing_throttled(retry_after_seconds), &headers),
        Err(_) if bound_origin => with_cors(unauthorized(), &headers),
        Err(_) => unauthorized(),
    }
}

#[derive(Deserialize)]
struct InstallationProtocolRequest { controller_origin: String, pairing_token_hash: String }

async fn installation_protocol<R: SessionReadModel>(
    State(state): State<HubState<R>>, headers: HeaderMap, Json(request): Json<InstallationProtocolRequest>,
) -> Response {
    if origin(&headers).as_deref() != Some(request.controller_origin.as_str()) {
        return unauthorized();
    }
    if state.auth.as_ref().is_none_or(|auth| !auth.installation_protocol_matches(&request.pairing_token_hash, &request.controller_origin, chrono::Utc::now()).unwrap_or(false)) {
        return unauthorized();
    }
    with_cors(Json(serde_json::json!({"installation_protocol":1})).into_response(), &headers)
}

async fn installation_commit<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
    Json(action): Json<super::auth::InstallationAction>,
) -> Response {
    installation_transition(state, headers, action, true)
}
async fn installation_abort<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
    Json(action): Json<super::auth::InstallationAction>,
) -> Response {
    installation_transition(state, headers, action, false)
}
fn installation_transition<R: SessionReadModel>(
    state: HubState<R>,
    headers: HeaderMap,
    action: super::auth::InstallationAction,
    commit: bool,
) -> Response {
    if origin(&headers).as_deref() != Some(action.controller_origin.as_str()) {
        return unauthorized();
    }
    let Some(auth) = state.auth else {
        return unauthorized();
    };
    match auth.installation_action(action, commit, chrono::Utc::now()) {
        Ok(()) => with_cors(StatusCode::NO_CONTENT.into_response(), &headers),
        Err(_) => with_cors(
            (
                StatusCode::CONFLICT,
                Json(serde_json::json!({"error":"installation_conflict"})),
            )
                .into_response(),
            &headers,
        ),
    }
}
async fn installation_inventory<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
) -> Response {
    let context = match authorize(
        &state,
        HubAction::MachineRead,
        Scope::MachineRead,
        &headers,
        "GET",
        "/v1/auth/devices",
    ) {
        Ok(Some(context)) => context,
        _ => return with_cors(unauthorized(), &headers),
    };
    let Some(auth) = &state.auth else {
        return unauthorized();
    };
    match auth.list_devices() {
        Ok(devices) => with_cors(
            Json(
                devices
                    .into_iter()
                    .filter(|d| context.has(Scope::HubAdmin) || d.device_id == context.device_id)
                    .collect::<Vec<_>>(),
            )
            .into_response(),
            &headers,
        ),
        Err(error) => with_cors(internal_error(error), &headers),
    }
}
async fn installation_revoke<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path(device): Path<String>,
    headers: HeaderMap,
) -> Response {
    let uri = format!("/v1/auth/devices/{device}/revoke");
    let context = match authorize(
        &state,
        HubAction::Mutation,
        Scope::MachineRead,
        &headers,
        "POST",
        &uri,
    ) {
        Ok(Some(context)) => context,
        _ => return with_cors(unauthorized(), &headers),
    };
    if context.device_id != device && !context.has(Scope::HubAdmin) {
        return with_cors(unauthorized(), &headers);
    }
    let Some(auth) = &state.auth else {
        return unauthorized();
    };
    if auth
        .ensure_active_context(&context, chrono::Utc::now())
        .is_err()
    {
        return with_cors(unauthorized(), &headers);
    }
    match auth.revoke_installation(&context, &device, chrono::Utc::now()) {
        Ok(_) => with_cors(StatusCode::NO_CONTENT.into_response(), &headers),
        Err(error) => with_cors(internal_error(error), &headers),
    }
}

fn pairing_throttled(retry_after_seconds: u64) -> Response {
    let mut response = (
        StatusCode::TOO_MANY_REQUESTS,
        Json(serde_json::json!({"error":"slow_down"})),
    )
        .into_response();
    response.headers_mut().insert(
        "retry-after",
        HeaderValue::from_str(&retry_after_seconds.to_string())
            .expect("a decimal retry delay is a valid header value"),
    );
    response.headers_mut().insert(
        "access-control-expose-headers",
        HeaderValue::from_static("Retry-After"),
    );
    response
}

async fn refresh_credential<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
) -> Response {
    let Some(auth) = &state.auth else {
        return unauthorized();
    };
    let Some(request_origin) = origin(&headers) else {
        return unauthorized();
    };
    let Some(authorization) = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
    else {
        return unauthorized();
    };
    let Some(proof) = headers.get("dpop").and_then(|value| value.to_str().ok()) else {
        return unauthorized();
    };
    match auth.refresh_device_credential(
        authorization,
        proof,
        &request_origin,
        "POST",
        "/v1/auth/refresh",
        chrono::Utc::now(),
    ) {
        Ok(credential) => with_cors(Json(credential).into_response(), &headers),
        Err(error) => with_cors(unauthorized_for(&error), &headers),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SelfGrantRequest {
    add: Vec<String>,
}

async fn grant_own_scopes<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
    Json(request): Json<SelfGrantRequest>,
) -> Response {
    let Some(auth) = &state.auth else {
        return with_cors(unauthorized(), &headers);
    };
    let context = (|| -> anyhow::Result<AuthContext> {
        let origin = request_origin(&state, HubAction::Mutation, &headers, "POST")?;
        let authorization = headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .context("authorization required")?;
        let proof = headers
            .get("dpop")
            .and_then(|value| value.to_str().ok())
            .context("proof required")?;
        auth.authenticate_dpop(
            authorization,
            proof,
            &origin,
            "POST",
            "/v1/auth/scopes",
            chrono::Utc::now(),
        )
    })();
    let context = match context {
        Ok(context) => context,
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    // cas-9b08: session launch and factory:operate are the only scopes a
    // device may add itself; factory:manage and hub:admin need an invitation.
    let scope = match request.add.as_slice() {
        [one] if one == "session-launch" => Scope::SessionLaunch,
        [one] if one == "factory-operate" => Scope::FactoryOperate,
        _ => {
            return with_cors((StatusCode::BAD_REQUEST, Json(serde_json::json!({"error":"invalid_scope", "detail":"Only session-launch or factory-operate may be added"}))).into_response(), &headers);
        }
    };
    match auth.grant_own_scope(&context, scope, chrono::Utc::now()) {
        Ok(scopes) => with_cors(Json(serde_json::json!({"scopes":scopes})).into_response(), &headers),
        Err(error) if error.to_string() == "scope denied" => with_cors((StatusCode::FORBIDDEN, Json(serde_json::json!({"error":"scope_denied", "detail": if scope == Scope::FactoryOperate { "Pair with a control invitation to allow managing workers" } else { "Pair with a control invitation to allow starting sessions" }}))).into_response(), &headers),
        Err(error) => {
            tracing::error!(%error, scope = scope.as_str(), "self-grant failed");
            with_cors((StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error":"grant_failed"}))).into_response(), &headers)
        }
    }
}

/// DPoP-authenticate a mutation on `path` (the grant_own_scopes pattern).
fn authenticate_mutation<R: SessionReadModel>(
    state: &HubState<R>,
    auth: &AuthStore,
    headers: &HeaderMap,
    path: &str,
) -> anyhow::Result<AuthContext> {
    let origin = request_origin(state, HubAction::Mutation, headers, "POST")?;
    let authorization = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .context("authorization required")?;
    let proof = headers
        .get("dpop")
        .and_then(|value| value.to_str().ok())
        .context("proof required")?;
    let context = auth.authenticate_dpop(authorization, proof, &origin, "POST", path, chrono::Utc::now())?;
    // cas-93d1: a preview origin never mutates.
    if context.preview { return Err(ScopeDenied.into()); }
    Ok(context)
}

/// cas-4634: a one-use challenge for this device's account enrollment
/// assertion (contract §5.5). The device names it to the cloud, which signs
/// it into a `psc-op-enrollment+jwt` for this hub.
async fn account_challenge<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
) -> Response {
    let Some(auth) = &state.auth else {
        return with_cors(unauthorized(), &headers);
    };
    let context = match authenticate_mutation(&state, auth, &headers, "/v1/auth/account/challenge") {
        Ok(context) => context,
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    match auth.issue_account_challenge(&context, chrono::Utc::now()) {
        Ok((challenge, expires_at)) => with_cors(
            Json(serde_json::json!({"hub_id": state.machine.id, "hub_challenge": challenge, "expires_at": expires_at})).into_response(),
            &headers,
        ),
        Err(error) => {
            tracing::error!(%error, "account challenge failed");
            with_cors((StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error":"challenge_failed"}))).into_response(), &headers)
        }
    }
}

#[derive(Deserialize)]
struct AccountEnrollmentRequest {
    assertion: String,
}

/// cas-4634: verify the cloud's enrollment assertion and bind this exact
/// installation to the asserted account device. Every refusal is a closed
/// code; the assertion itself is never logged.
async fn account_enrollment<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
    Json(request): Json<AccountEnrollmentRequest>,
) -> Response {
    let Some(auth) = state.auth.clone() else {
        return with_cors(unauthorized(), &headers);
    };
    let context = match authenticate_mutation(&state, &auth, &headers, "/v1/auth/account/enrollment") {
        Ok(context) => context,
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    if request.assertion.len() > 16 * 1024 {
        return with_cors((StatusCode::BAD_REQUEST, Json(serde_json::json!({"error":"assertion_malformed"}))).into_response(), &headers);
    }
    let verifier = crate::hub::operator_inbox::assertion::HubVerifier::shared(auth.state_dir());
    let token = request.assertion;
    let outcome = tokio::task::spawn_blocking(move || {
        let now = chrono::Utc::now();
        let (assertion, account) = match verifier.verify(&token, now) {
            Ok(verified) => verified,
            Err(error) => return Ok(Err(error.code())),
        };
        auth.bind_account(&context, &assertion, Some(&account), now)
            .map(|bound| bound.map_err(|refusal| match refusal {
                crate::hub::auth::EnrollmentRefusal::ChallengeUnknown => "challenge_unknown",
                crate::hub::auth::EnrollmentRefusal::ChallengeExpired => "challenge_expired",
                crate::hub::auth::EnrollmentRefusal::WrongHub => "wrong_hub",
                crate::hub::auth::EnrollmentRefusal::AssertionExpired => "assertion_expired",
                crate::hub::auth::EnrollmentRefusal::InstallationMismatch => "installation_mismatch",
                crate::hub::auth::EnrollmentRefusal::OriginMismatch => "origin_mismatch",
                crate::hub::auth::EnrollmentRefusal::AccountMismatch => "account_mismatch",
                crate::hub::auth::EnrollmentRefusal::HubNotEnrolled => "hub_not_enrolled",
            }))
    })
    .await;
    match outcome {
        Ok(Ok(Ok(enrollment))) => with_cors(Json(serde_json::json!({"account_enrollment": enrollment})).into_response(), &headers),
        Ok(Ok(Err(code))) => {
            let status = match code {
                "issuer_unavailable" => StatusCode::SERVICE_UNAVAILABLE,
                "hub_not_enrolled" => StatusCode::CONFLICT,
                _ => StatusCode::FORBIDDEN,
            };
            with_cors((status, Json(serde_json::json!({"error": code}))).into_response(), &headers)
        }
        Ok(Err(error)) => with_cors(unauthorized_for(&error), &headers),
        Err(_) => with_cors((StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error":"enrollment_failed"}))).into_response(), &headers),
    }
}

#[derive(Deserialize)]
struct TicketRequest {
    #[serde(default)]
    session: Option<String>,
}

async fn websocket_ticket<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
    Json(request): Json<TicketRequest>,
) -> Response {
    let uri = "/v1/auth/websocket-ticket";
    let context = match authorize(
        &state,
        HubAction::PaneRead,
        Scope::PaneRead,
        &headers,
        "POST",
        uri,
    ) {
        Ok(Some(context)) => context,
        Ok(None) => return unauthorized(),
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    let (session, endpoint) = match request.session {
        Some(session) => {
            let endpoint = format!("/v1/sessions/{session}/attach");
            (session, endpoint)
        }
        None => ("*".to_owned(), "/v1/attach".to_owned()),
    };
    match state.auth.as_ref().unwrap().issue_ws_ticket(
        &context,
        &session,
        &endpoint,
        chrono::Utc::now(),
    ) {
        Ok(ticket) => with_cors(
            Json(serde_json::json!({"ticket":ticket.ticket,"expires_at":ticket.expires_at}))
                .into_response(),
            &headers,
        ),
        Err(_) => unauthorized(),
    }
}

async fn machine_attach<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Query(query): Query<AttachQuery>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let origin = origin(&headers);
    let endpoint = "/v1/attach";
    let socket_auth = if let Some(auth) = &state.auth {
        let Some(origin) = origin.as_deref() else {
            return unauthorized();
        };
        match auth.consume_ws_ticket(&query.ticket, origin, "*", endpoint, chrono::Utc::now()) {
            Ok(context) if context.has(Scope::PaneRead) => Some((auth.clone(), context)),
            _ => return unauthorized(),
        }
    } else {
        if !authorized(&state, HubAction::PaneRead, &headers) {
            return unauthorized();
        }
        None
    };
    upgrade
        .on_upgrade(move |socket| proxy_machine_socket(socket, state, socket_auth))
        .into_response()
}

#[derive(Debug)]
enum MachineOutbound {
    Frame { session: String, frame: ProxyFrame },
    Lagged { session: String, skipped: u64 },
    Closed { session: String },
}

#[derive(Debug, Deserialize)]
struct MachineClientEnvelope {
    channel: String,
    #[serde(default)]
    subscribe: bool,
    #[serde(default)]
    panes: Vec<String>,
    #[serde(default)]
    session: Option<String>,
    #[serde(default)]
    message: Option<serde_json::Value>,
    #[serde(default)]
    ping: Option<u64>,
}

/// Every authenticated viewer of the session sees the operator conversation.
/// The reply's device id still routes delivery receipts to its addressee.
pub(super) fn operator_reply_allowed(
    auth: &Option<(AuthStore, AuthContext)>,
    bytes: &[u8],
) -> bool {
    operator_reply_receipt(bytes).is_none_or(|_| auth.is_some())
}

/// A live send belongs in every other authenticated viewer's thread. The
/// sender already has its optimistic bubble and receives MessageQueued.
fn operator_message_allowed(auth: &Option<(AuthStore, AuthContext)>, bytes: &[u8]) -> bool {
    let Ok(DaemonMessage::OperatorMessage(message)) =
        serde_json::from_slice::<DaemonMessage>(bytes)
    else {
        return true;
    };
    auth.as_ref().is_some_and(|(_, context)| {
        context.has(Scope::PaneRead)
            && (context.device_id != message.device_id
                || message.state == "delivered"
                || message.pane_hold.is_some())
    })
}

fn client_message_ref(bytes: &[u8]) -> Option<String> {
    let ClientMessage::SendMessage { client_ref, .. } =
        serde_json::from_slice::<ClientMessage>(bytes).ok()?
    else {
        return None;
    };
    client_ref
}

/// The request id of a private read whose answer only its requester may
/// receive: a history page, or a work-events page or detail (cas-8f88).
fn client_history_request_ref(bytes: &[u8]) -> Option<String> {
    let (ClientMessage::ConversationHistoryRequest { request_id, .. }
    | ClientMessage::WorkEventsRequest { request_id, .. }
    | ClientMessage::WorkEventDetailRequest { request_id, .. }) =
        serde_json::from_slice::<ClientMessage>(bytes).ok()?
    else {
        return None;
    };
    (!request_id.is_empty()).then_some(request_id)
}

/// What a pending client reference asked the daemon for (cas-3877). The
/// daemon answers both with a correlated Error, but only a send's answer is a
/// `commander_send` outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PendingRefKind {
    Send,
    SupervisorCommand,
    History,
    /// Not a pending answer: this socket has read a work-events page, so the
    /// daemon's `WorkEventsAppended` notices reach it (cas-ff22). Keyed by
    /// [`WORK_EVENTS_FOLLOWER`] and never consumed.
    WorkEventsFollower,
}

/// The `PendingRefs` key that marks a socket following a session's work
/// events. A NUL never appears in a browser-supplied request id.
const WORK_EVENTS_FOLLOWER: &str = "\u{0}work-events";

/// One authenticated socket's outstanding references, keyed by session and
/// client reference.
pub(crate) type PendingRefs = HashMap<(String, String), PendingRefKind>;

pub(crate) fn client_correlation_ref(bytes: &[u8]) -> Option<(String, PendingRefKind)> {
    client_message_ref(bytes)
        .map(|client_ref| (client_ref, PendingRefKind::Send))
        .or_else(|| client_history_request_ref(bytes).map(|request_id| (request_id, PendingRefKind::History)))
        .or_else(|| match serde_json::from_slice::<ClientMessage>(bytes).ok()? {
            ClientMessage::SupervisorCommand { client_ref, .. }
            | ClientMessage::SupervisorCommandStatus { client_ref, .. }
            | ClientMessage::SupervisorCommandCancel { client_ref, .. }
            | ClientMessage::SupervisorCommandStep { client_ref, .. } => Some((client_ref, PendingRefKind::SupervisorCommand)),
            _ => None,
        })
}

/// What the browser is told when the session's daemon upstream could not take
/// a message. The wording avoids every word hub-web's refusal rules read as a
/// control or pairing problem, and says what happens next.
const UPSTREAM_UNAVAILABLE_MESSAGE: &str = "The session's daemon connection is reconnecting, so the message was not sent. Retry once the session is live again.";

/// Whether a `handle_client_message` failure is the retryable
/// upstream-unavailable case (cas-a0e2). Everything else stays a refusal.
fn is_upstream_unavailable(failure: &anyhow::Error) -> bool {
    failure
        .downcast_ref::<crate::hub::connector::UpstreamUnavailable>()
        .is_some()
}

/// The legacy per-session socket's answer to a failed client message:
/// `upstream_unavailable` (retryable, cas-a0e2) when the daemon upstream was
/// missing. Pairing and message-scope refusals carry their actionable cause;
/// a terminal lease refusal retains the legacy `forbidden` answer.
fn legacy_send_error(failure: &anyhow::Error, client_ref: Option<&str>) -> serde_json::Value {
    if !is_upstream_unavailable(failure) {
        let mut error = legacy_forbidden_error(client_ref);
        describe_client_permission(failure, &mut error, "error");
        return error;
    }
    let mut error = serde_json::json!({
        "error": crate::hub::connector::UPSTREAM_UNAVAILABLE,
        "retryable": true,
        "message": UPSTREAM_UNAVAILABLE_MESSAGE,
    });
    if let Some(client_ref) = client_ref {
        error["client_ref"] = serde_json::Value::String(client_ref.to_owned());
    }
    error
}

/// The machine multiplex channel's answer to a failed client message; see
/// [`legacy_send_error`].
fn multiplex_send_error(
    failure: &anyhow::Error,
    session: &str,
    client_ref: Option<&str>,
) -> serde_json::Value {
    if !is_upstream_unavailable(failure) {
        let mut error = multiplex_forbidden_error(session, client_ref);
        describe_client_permission(failure, &mut error["error"], "code");
        return error;
    }
    let mut error = serde_json::json!({
        "channel": format!("pty:{session}"),
        "error": {
            "code": crate::hub::connector::UPSTREAM_UNAVAILABLE,
            "retryable": true,
            "message": UPSTREAM_UNAVAILABLE_MESSAGE,
        },
    });
    if let Some(client_ref) = client_ref {
        error["error"]["client_ref"] = serde_json::Value::String(client_ref.to_owned());
    }
    error
}

/// Keep authorization's cause through either correlated socket envelope.
fn describe_client_permission(failure: &anyhow::Error, error: &mut serde_json::Value, code_key: &str) {
    let Some(permission) = failure.downcast_ref::<ClientPermissionRequired>() else { return; };
    let (code, scope) = match permission {
        ClientPermissionRequired::Pairing => ("pairing_required", None),
        ClientPermissionRequired::MessageSend => ("message_send_required", Some(Scope::MessageSend)),
        ClientPermissionRequired::PaneInput => ("forbidden", Some(Scope::PaneInput)),
    };
    error[code_key] = serde_json::json!(code);
    error["message"] = serde_json::json!(permission.to_string());
    if let Some(scope) = scope {
        error["required_scope"] = serde_json::json!(scope.as_str());
    }
}

/// Preserve the submitted reference on a legacy attach refusal without
/// changing the wire shape for clients that predate correlated sends.
fn legacy_forbidden_error(client_ref: Option<&str>) -> serde_json::Value {
    let mut error = serde_json::json!({"error": "forbidden"});
    if let Some(client_ref) = client_ref {
        error["client_ref"] = serde_json::Value::String(client_ref.to_owned());
    }
    error
}

/// Preserve the submitted reference inside the multiplex channel's structured
/// error envelope. The browser uses it to reject only the matching send.
fn multiplex_forbidden_error(session: &str, client_ref: Option<&str>) -> serde_json::Value {
    let mut error = serde_json::json!({
        "channel": format!("pty:{session}"),
        "error": {"code": "forbidden"},
    });
    if let Some(client_ref) = client_ref {
        error["error"]["client_ref"] = serde_json::Value::String(client_ref.to_owned());
    }
    error
}

/// Admit one daemon frame to an authenticated socket (cas-2109). MessageQueued,
/// correlated Error and history frames share one daemon upstream, so they reach
/// only the socket that submitted their ref; each answered send also writes one
/// `commander_send` audit row. The `allowed` row is written
/// when the hub forwards a send, before the daemon answers; this row records
/// the answer (queued id or refusal), keyed by client_ref, so a "Not sent" can
/// be traced after the fact.
pub(crate) fn admit_correlated_daemon_frame(
    pending: &mut PendingRefs,
    session: &str,
    auth: &Option<(AuthStore, AuthContext)>,
    bytes: &[u8],
) -> bool {
    if let Ok(DaemonMessage::SupervisorCommandReceipt { receipt }) = serde_json::from_slice::<DaemonMessage>(bytes) {
        let Some((store, context)) = auth else { return false };
        if context.device_id != receipt.device_id { return false; }
        if pending.get(&(session.to_owned(), receipt.client_ref.clone())) != Some(&PendingRefKind::SupervisorCommand) { return false; }
        let detail = serde_json::json!({"client_ref": receipt.client_ref, "command": receipt.command, "phase": receipt.phase}).to_string();
        if store.audit_operation(context, receipt.phase.audit_outcome(), "supervisor_command_receipt", Scope::PaneRead, session, Some(detail), chrono::Utc::now()).is_err() { return false; }
    }
    match correlate_daemon_frame(pending, session, bytes) {
        Correlation::Refused => false,
        Correlation::Uncorrelated | Correlation::Consumed(None) => true,
        Correlation::Consumed(Some(answer)) => {
            record_send_answer(auth, session, &answer);
            true
        }
    }
}

/// The daemon's answer to one Commander send.
struct SendAnswer {
    client_ref: String,
    /// The queued notification id, or the daemon's refusal.
    result: Result<i64, String>,
}

enum Correlation {
    /// Not a correlated frame: relay it.
    Uncorrelated,
    /// This socket's pending ref, now consumed; a send carries its answer.
    Consumed(Option<SendAnswer>),
    /// Another socket's (or an already consumed) ref: do not relay it.
    Refused,
}

fn correlate_daemon_frame(pending: &mut PendingRefs, session: &str, bytes: &[u8]) -> Correlation {
    let mut consume = |client_ref: String, answer: Option<Result<i64, String>>| {
        match pending.remove(&(session.to_owned(), client_ref.clone())) {
            // A history request's Error is not a send outcome (cas-3877).
            Some(PendingRefKind::Send) => {
                Correlation::Consumed(answer.map(|result| SendAnswer { client_ref, result }))
            }
            Some(PendingRefKind::History | PendingRefKind::SupervisorCommand) => Correlation::Consumed(None),
            Some(PendingRefKind::WorkEventsFollower) | None => Correlation::Refused,
        }
    };
    match serde_json::from_slice::<DaemonMessage>(bytes) {
        Ok(DaemonMessage::SupervisorCommandReceipt { receipt }) => consume(receipt.client_ref, None),
        Ok(DaemonMessage::MessageQueued {
            client_ref,
            notification_id,
            ..
        }) => match client_ref {
            Some(client_ref) => consume(client_ref, Some(Ok(notification_id))),
            None => Correlation::Refused,
        },
        Ok(DaemonMessage::Error {
            client_ref: Some(client_ref),
            message,
        }) => consume(client_ref, Some(Err(message))),
        Ok(DaemonMessage::WorkEvents { request_id, .. }) => {
            let answered = consume(request_id, None);
            if matches!(answered, Correlation::Consumed(_)) {
                pending.insert(
                    (session.to_owned(), WORK_EVENTS_FOLLOWER.to_owned()),
                    PendingRefKind::WorkEventsFollower,
                );
            }
            answered
        }
        // Only a socket that reads work events hears that more arrived.
        Ok(DaemonMessage::WorkEventsAppended { .. }) => {
            if pending.contains_key(&(session.to_owned(), WORK_EVENTS_FOLLOWER.to_owned())) {
                Correlation::Uncorrelated
            } else {
                Correlation::Refused
            }
        }
        Ok(DaemonMessage::ConversationHistory { request_id, .. })
        | Ok(DaemonMessage::WorkEventDetail { request_id, .. }) => consume(request_id, None),
        _ => Correlation::Uncorrelated,
    }
}

/// Most characters of a daemon refusal kept in the audit row.
const SEND_ERROR_AUDIT_CHARS: usize = 500;
/// Most characters of the browser-supplied client_ref kept in the audit row
/// and its log line (cas-3877); Commander's own refs are far shorter.
const SEND_CLIENT_REF_AUDIT_CHARS: usize = 128;

fn record_send_answer(
    auth: &Option<(AuthStore, AuthContext)>,
    session: &str,
    answer: &SendAnswer,
) {
    let client_ref: String = answer.client_ref.chars().take(SEND_CLIENT_REF_AUDIT_CHARS).collect();
    let client_ref = client_ref.as_str();
    let (outcome, detail) = match &answer.result {
        Ok(notification_id) => {
            tracing::info!(session, client_ref, notification_id, "Commander send queued by the daemon");
            ("queued", format!("client_ref={client_ref} notification_id={notification_id}"))
        }
        Err(error) => {
            tracing::warn!(session, client_ref, %error, "Commander send refused by the daemon");
            let error: String = error.chars().take(SEND_ERROR_AUDIT_CHARS).collect();
            ("failed", format!("client_ref={client_ref} error={error}"))
        }
    };
    let Some((store, context)) = auth else {
        return;
    };
    if let Err(error) = store.audit_operation(
        context,
        outcome,
        "commander_send",
        Scope::MessageSend,
        session,
        Some(detail),
        chrono::Utc::now(),
    ) {
        tracing::warn!(session, client_ref, %error, "cas-2109: Commander send outcome audit not written");
    }
}

/// Emit only bounded metadata for the private history response. The request
/// id and row counts make a missing relay observable without logging prompts,
/// replies, or credential material.
pub(crate) fn conversation_history_summary(bytes: &[u8]) -> Option<(String, usize, usize, bool)> {
    let DaemonMessage::ConversationHistory {
        request_id,
        messages,
        replies,
        has_earlier,
        ..
    } = serde_json::from_slice::<DaemonMessage>(bytes).ok()?
    else {
        return None;
    };
    Some((request_id, messages.len(), replies.len(), has_earlier))
}

fn trace_conversation_history_relay(session: &str, bytes: &[u8]) {
    let Some((request_id, messages, replies, has_earlier)) = conversation_history_summary(bytes)
    else {
        return;
    };
    tracing::info!(
        session,
        %request_id,
        messages,
        replies,
        has_earlier,
        "relayed Commander conversation history response"
    );
}

fn operator_reply_receipt(bytes: &[u8]) -> Option<(i64, String)> {
    let DaemonMessage::OperatorReply {
        notification_id,
        device_id,
        ..
    } = serde_json::from_slice::<DaemonMessage>(bytes).ok()?
    else {
        return None;
    };
    Some((notification_id, device_id))
}

fn machine_binary_frame(session: &str, frame: &ProxyFrame) -> anyhow::Result<Option<Vec<u8>>> {
    let (kind, pane_id, payload) = match frame.kind {
        ProxyFrameKind::Output => {
            let DaemonMessage::Output { pane_id, data } =
                serde_json::from_slice::<DaemonMessage>(&frame.bytes)?
            else {
                anyhow::bail!("output frame kind did not contain Output")
            };
            (1_u8, pane_id, data)
        }
        ProxyFrameKind::PaneKeyframe => {
            let DaemonMessage::PaneKeyframe { pane_id, ansi, .. } =
                serde_json::from_slice::<DaemonMessage>(&frame.bytes)?
            else {
                anyhow::bail!("keyframe frame kind did not contain PaneKeyframe")
            };
            (2_u8, pane_id, ansi)
        }
        ProxyFrameKind::Other => return Ok(None),
    };
    let session_len =
        u16::try_from(session.len()).context("session name exceeds protocol limit")?;
    let pane_len = u16::try_from(pane_id.len()).context("pane id exceeds protocol limit")?;
    let mut encoded = Vec::with_capacity(9 + session.len() + pane_id.len() + payload.len());
    encoded.extend_from_slice(MACHINE_PROTOCOL_MAGIC);
    encoded.push(kind);
    encoded.extend_from_slice(&session_len.to_be_bytes());
    encoded.extend_from_slice(&pane_len.to_be_bytes());
    encoded.extend_from_slice(session.as_bytes());
    encoded.extend_from_slice(pane_id.as_bytes());
    encoded.extend_from_slice(&payload);
    Ok(Some(encoded))
}

async fn proxy_machine_socket<R: SessionReadModel>(
    mut socket: WebSocket,
    state: HubState<R>,
    auth: Option<(AuthStore, AuthContext)>,
) {
    let handshake = tokio::time::timeout(Duration::from_secs(3), socket.recv()).await;
    let received_proto = match handshake {
        Ok(Some(Ok(Message::Text(text)))) => serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|value| value.get("proto").and_then(serde_json::Value::as_u64)),
        _ => None,
    };
    if received_proto != Some(u64::from(MACHINE_PROTOCOL_VERSION)) {
        let error = serde_json::json!({
            "error": {
                "code": "protocol_mismatch",
                "supported": MACHINE_PROTOCOL_VERSION,
                "received": received_proto,
            }
        });
        let _ = socket.send(Message::Text(error.to_string().into())).await;
        let _ = socket.send(Message::Close(None)).await;
        return;
    }
    let hello = serde_json::json!({
        "proto": MACHINE_PROTOCOL_VERSION,
        "capabilities": ["pty_binary", "machine_multiplex", "keyframe_flow_control"]
    });
    if socket
        .send(Message::Text(hello.to_string().into()))
        .await
        .is_err()
    {
        return;
    }

    let (mut wire_sink, mut wire_source) = socket.split();
    let (sink, mut writes) = tokio::sync::mpsc::channel::<Message>(64);
    let (reads, mut source) = tokio::sync::mpsc::channel(64);
    // cas-327d: why the transport ended, so a dropped Commander socket is
    // never silent in the hub log.
    let transport_exit = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
    let transport_exit_writer = transport_exit.clone();
    // The transport has no catalog, daemon attach, store or command work.
    // A subscription can wait seconds on those without preventing this
    // already-authenticated socket from answering its liveness probe.
    let transport = tokio::spawn(async move {
        let exit = |reason: String| {
            if let Ok(mut slot) = transport_exit_writer.lock() {
                slot.get_or_insert(reason);
            }
        };
        loop {
            tokio::select! {
                incoming = wire_source.next() => {
                    let Some(incoming) = incoming else { exit("client_gone".into()); break; };
                    match &incoming {
                        Ok(Message::Ping(payload)) => {
                            if wire_sink.send(Message::Pong(payload.clone())).await.is_err() { exit("write_failed".into()); break; }
                            continue;
                        }
                        Ok(Message::Text(text)) => {
                            if let Ok(envelope) = serde_json::from_str::<MachineClientEnvelope>(text)
                                && envelope.channel == "health"
                            {
                                if let Some(ping) = envelope.ping {
                                    let pong = serde_json::json!({"channel":"health","pong":ping});
                                    if wire_sink.send(Message::Text(pong.to_string().into())).await.is_err() { exit("write_failed".into()); break; }
                                }
                                continue;
                            }
                        }
                        _ => {}
                    }
                    let ended = match &incoming {
                        Ok(Message::Close(frame)) => Some(format!(
                            "client_close code={}",
                            frame.as_ref().map(|frame| u16::from(frame.code).to_string()).unwrap_or_else(|| "none".into())
                        )),
                        Err(error) => Some(format!("read_error: {error}")),
                        _ => None,
                    };
                    // Bound command backlog independently of health. Closing
                    // on overflow preserves command order without silent loss.
                    if reads.try_send(incoming).is_err() {
                        exit(ended.unwrap_or_else(|| "command_backlog_full".into()));
                        break;
                    }
                    if let Some(reason) = ended { exit(reason); break; }
                }
                outgoing = writes.recv() => {
                    let Some(outgoing) = outgoing else { exit("hub_closed".into()); break; };
                    if wire_sink.send(outgoing).await.is_err() { exit("write_failed".into()); break; }
                }
            }
        }
    });
    let (outbound_tx, mut outbound_rx) = tokio::sync::mpsc::channel::<MachineOutbound>(64);
    let mut subscriptions = std::collections::HashMap::<String, tokio::task::JoinHandle<()>>::new();
    let mut machine_events = state.events.subscribe();
    let mut events_subscribed = false;
    // Scoped to this authenticated machine socket; paired devices cannot see
    // one another's MessageQueued acknowledgments.
    let mut pending_message_refs = PendingRefs::new();
    let mut read_audit = ReadAudit::default();
    let mut revocations = auth
        .as_ref()
        .map(|(store, _)| store.subscribe_revocations());
    let revalidation_period = Duration::from_millis(250);
    let mut revalidation = tokio::time::interval_at(
        tokio::time::Instant::now() + revalidation_period,
        revalidation_period,
    );
    revalidation.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut hub_exit = "send_failed";

    loop {
        tokio::select! {
            outgoing = outbound_rx.recv() => match outgoing {
                Some(MachineOutbound::Frame { session, frame }) => {
                    if !operator_reply_allowed(&auth, &frame.bytes) {
                        continue;
                    }
                    if !operator_message_allowed(&auth, &frame.bytes) {
                        continue;
                    }
                    if !admit_correlated_daemon_frame(
                        &mut pending_message_refs,
                        &session,
                        &auth,
                        &frame.bytes,
                    ) {
                        continue;
                    }
                    trace_conversation_history_relay(&session, &frame.bytes);
                    let result = match machine_binary_frame(&session, &frame) {
                        Ok(Some(bytes)) => sink.send(Message::Binary(bytes.into())).await,
                        Ok(None) => {
                            let Ok(message) = serde_json::from_slice::<serde_json::Value>(&frame.bytes) else { hub_exit = "frame_not_json"; break };
                            let envelope = serde_json::json!({"channel":format!("pty:{session}"),"message":message});
                            sink.send(Message::Text(envelope.to_string().into())).await
                        }
                        Err(_) => { hub_exit = "frame_encode_failed"; break }
                    };
                    if result.is_err() { break; }

                }
                Some(MachineOutbound::Lagged { session, skipped }) => {
                    let envelope = serde_json::json!({
                        "channel": format!("pty:{session}"),
                        "keyframe_required": {"skipped": skipped},
                    });
                    if sink.send(Message::Text(envelope.to_string().into())).await.is_err() { break; }
                }
                Some(MachineOutbound::Closed { session }) => {
                    subscriptions.remove(&session);
                    let envelope = serde_json::json!({"channel":format!("pty:{session}"),"closed":true});
                    if sink.send(Message::Text(envelope.to_string().into())).await.is_err() { break; }
                }
                None => { hub_exit = "outbound_closed"; break }
            },
            incoming = source.recv() => match incoming {
                Some(Ok(Message::Ping(payload))) => {
                    if sink.send(Message::Pong(payload)).await.is_err() { break; }
                }
                Some(Ok(Message::Pong(_))) => {}
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => { hub_exit = "transport_ended"; break }
                Some(Ok(Message::Binary(_))) => {
                    let error = serde_json::json!({"error":{"code":"binary_client_frame","message":"Commander controls must be JSON"}});
                    if sink.send(Message::Text(error.to_string().into())).await.is_err() { break; }
                }
                Some(Ok(Message::Text(text))) => {
                    let Ok(envelope) = serde_json::from_str::<MachineClientEnvelope>(&text) else {
                        let error = serde_json::json!({"error":{"code":"invalid_frame","message":"invalid machine protocol frame"}});
                        if sink.send(Message::Text(error.to_string().into())).await.is_err() { break; }
                        continue;
                    };
                    if envelope.channel == "events" && envelope.subscribe {
                        events_subscribed = true;
                        continue;
                    }
                    let channel_session = envelope.channel.strip_prefix("pty:").map(str::to_owned)
                        .or_else(|| (envelope.channel == "resize").then(|| envelope.session.clone()).flatten());
                    let Some(session) = channel_session else {
                        let error = serde_json::json!({"error":{"code":"unknown_channel","channel":envelope.channel}});
                        if sink.send(Message::Text(error.to_string().into())).await.is_err() { break; }
                        continue;
                    };
                    if envelope.subscribe {
                        if subscriptions.contains_key(&session) { continue; }
                        let candidate = state.catalog.list().await.ok().and_then(|sessions| {
                            sessions.into_iter().find(|candidate| candidate.name == session)
                        });
                        let Some(candidate) = candidate else {
                            let error = serde_json::json!({"channel":format!("pty:{session}"),"error":{"code":"session_not_found"}});
                            if sink.send(Message::Text(error.to_string().into())).await.is_err() { break; }
                            continue;
                        };
                        let Some(port) = candidate.ws_port else {
                            let error = serde_json::json!({"channel":format!("pty:{session}"),"error":{"code":"daemon_offline"}});
                            if sink.send(Message::Text(error.to_string().into())).await.is_err() { break; }
                            continue;
                        };
                        let Ok(mut viewer) = state.connector.attach(
                            &session,
                            port,
                            envelope.panes,
                            candidate.daemon_identity,
                        ).await else {
                            continue;
                        };
                        let tx = outbound_tx.clone();
                        let task_session = session.clone();
                        let mut worker_gate = super::WorkerGate::new();
                        let handle = tokio::spawn(async move {
                            loop {
                                match viewer.recv().await {
                                    Ok(frame) => {
                                        let Some(frame) = worker_gate.admit(frame) else { continue };
                                        if tx.send(MachineOutbound::Frame { session: task_session.clone(), frame }).await.is_err() { break; }
                                    }
                                    Err(ViewerRecvError::Lagged { skipped }) => {
                                        if tx.send(MachineOutbound::Lagged { session: task_session.clone(), skipped }).await.is_err() { break; }
                                    }
                                    Err(ViewerRecvError::Closed) => {
                                        let _ = tx.send(MachineOutbound::Closed { session: task_session.clone() }).await;
                                        break;
                                    }
                                }
                            }
                        });
                        subscriptions.insert(session, handle);
                        continue;
                    }
                    let Some(message) = envelope.message else { continue; };
                    let bytes = match serde_json::to_vec(&message) {
                        Ok(bytes) => bytes,
                        Err(_) => continue,
                    };
                    let client_ref = client_correlation_ref(&bytes);
                    if let Some((client_ref, kind)) = &client_ref {
                        pending_message_refs.insert((session.clone(), client_ref.clone()), *kind);
                    }
                    if let Err(failure) = handle_client_message(&state.connector, &session, &auth, &bytes, &mut read_audit).await {
                        if let Some((client_ref, _)) = &client_ref {
                            pending_message_refs.remove(&(session.clone(), client_ref.to_owned()));
                        }
                        let error = multiplex_send_error(&failure, &session, client_ref.as_ref().map(|(r, _)| r.as_str()));
                        if sink.send(Message::Text(error.to_string().into())).await.is_err() { break; }
                        // cas-0653: a re-subscribe is ignored while this
                        // session's subscription exists, so drop it and say
                        // the stream closed. The browser then subscribes
                        // again, `attach` restarts the daemon upstream, and
                        // the held send goes out on that live attach.
                        if is_upstream_unavailable(&failure) {
                            if let Some(handle) = subscriptions.remove(&session) {
                                handle.abort();
                            }
                            let closed = serde_json::json!({"channel":format!("pty:{session}"),"closed":true});
                            if sink.send(Message::Text(closed.to_string().into())).await.is_err() { break; }
                        }
                    }
                }
            },
            event = async {
                if events_subscribed {
                    machine_events.recv().await
                } else {
                    futures_util::future::pending().await
                }
            } => {
                match event {
                    Ok(event) => {
                        let envelope = serde_json::json!({"channel":"events","event":event});
                        if sink.send(Message::Text(envelope.to_string().into())).await.is_err() { break; }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        let request_id = auth.as_ref().map(|(_, context)| context.request_id.clone())
                            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                        if let Some((store, _)) = auth.as_ref() {
                            let _ = store.audit_connection("events", false, 200, &request_id, Some("viewer_lagged"), skipped);
                        }
                        let envelope = serde_json::json!({"channel":"events","event":{
                            "kind":"viewer_lagged", "skipped":skipped, "request_id":request_id,
                        }});
                        if sink.send(Message::Text(envelope.to_string().into())).await.is_err() { break; }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => { events_subscribed = false; }
                }
            },
            revoked = async {
                match revocations.as_mut() {
                    Some(receiver) => receiver.recv().await.ok(),
                    None => futures_util::future::pending().await,
                }
            } => {
                if revoked.as_deref() == auth.as_ref().map(|(_, context)| context.device_id.as_str()) {
                    hub_exit = "device_revoked";
                    let _ = sink.send(Message::Close(None)).await;
                    break;
                }
            },
            revoked_on_disk = async {
                let Some((store, context)) = auth.as_ref() else {
                    return futures_util::future::pending::<bool>().await;
                };
                revalidation.tick().await;
                let store = store.clone();
                let context = context.clone();
                tokio::task::spawn_blocking(move || {
                    store.ensure_active_context(&context, chrono::Utc::now()).is_err()
                }).await.unwrap_or(true)
            } => {
                if revoked_on_disk {
                    hub_exit = "authorization_recheck_failed";
                    let _ = sink.send(Message::Close(None)).await;
                    break;
                }
            }
        }
    }
    for (_, handle) in subscriptions {
        handle.abort();
    }
    transport.abort();
    let transport_reason = transport_exit.lock().ok().and_then(|slot| slot.clone());
    let reason = match (hub_exit, transport_reason) {
        ("transport_ended", Some(transport)) => transport,
        (hub, _) => hub.to_string(),
    };
    let device = auth.as_ref().map(|(_, context)| context.device_id.as_str()).unwrap_or("-");
    if reason.starts_with("client_close") || reason == "client_gone" {
        tracing::info!(%reason, device, "Commander machine socket closed");
    } else {
        tracing::warn!(%reason, device, "Commander machine socket closed");
    }
}

#[derive(Serialize)]
#[serde(tag = "error", rename_all = "snake_case")]
#[cfg_attr(test, derive(schemars::JsonSchema), schemars(deny_unknown_fields))]
enum LeaseRefusal {
    Unauthorized,
    #[serde(rename = "unauthorized")]
    UnauthorizedWithReason {
        reason: &'static str,
        retryable: bool,
        server_time: i64,
    },
    ScopeDenied { required_scope: &'static str, message: String },
    LeaseUnavailable,
    AuthStoreUnavailable {
        #[cfg_attr(test, schemars(extend("const" = super::AuthStoreUnavailable::CODE)))]
        reason: &'static str,
        #[cfg_attr(test, schemars(extend("const" = true)))]
        retryable: bool,
        server_time: i64,
    },
}

// gate-audit[force]: selector Chooses the HubAdmin takeover operation with its own required scope; does not bypass authentication or that scope.
async fn acquire_lease<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path(session): Path<String>,
    headers: HeaderMap,
    Json(request): Json<LeaseRequest>,
) -> Response {
    let uri = format!("/v1/sessions/{session}/lease");
    let required_scope = if request.force {
        Scope::HubAdmin
    } else {
        Scope::PaneInput
    };
    let context = match authorize(
        &state,
        HubAction::Mutation,
        required_scope,
        &headers,
        "POST",
        &uri,
    ) {
        Ok(Some(context)) => context,
        Ok(None) => return unauthorized(),
        Err(error) if error.to_string() == "scope denied" && required_scope == Scope::PaneInput => {
            return with_cors((StatusCode::FORBIDDEN, Json(LeaseRefusal::ScopeDenied {
                required_scope: Scope::PaneInput.as_str(),
                message: ClientPermissionRequired::PaneInput.to_string(),
            })).into_response(), &headers);
        }
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    match state.auth.as_ref().unwrap().acquire_or_force_lease(
        &context,
        &session,
        chrono::Utc::now(),
        request.force,
    ) {
        Ok(_) => {
            state.events.controller_changed(&session);
            match state
                .auth
                .as_ref()
                .unwrap()
                .lease_status(&context, &session, chrono::Utc::now())
            {
                Ok(summary) => with_cors(Json(summary).into_response(), &headers),
                Err(_) => unauthorized(),
            }
        }
        Err(_) => with_cors(
            (
                StatusCode::CONFLICT,
                Json(LeaseRefusal::LeaseUnavailable),
            )
                .into_response(),
            &headers,
        ),
    }
}

#[derive(Debug, Default, Deserialize)]
struct LeaseRequest {
    #[serde(default)]
    force: bool,
}

async fn lease_status<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path(session): Path<String>,
    headers: HeaderMap,
) -> Response {
    let uri = format!("/v1/sessions/{session}/lease");
    let context = match authorize(
        &state,
        HubAction::SessionRead,
        Scope::SessionRead,
        &headers,
        "GET",
        &uri,
    ) {
        Ok(Some(context)) => context,
        Ok(None) => return unauthorized(),
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    match state
        .auth
        .as_ref()
        .unwrap()
        .lease_status(&context, &session, chrono::Utc::now())
    {
        Ok(summary) => with_cors(Json(summary).into_response(), &headers),
        Err(_) => unauthorized(),
    }
}

async fn release_lease<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path(session): Path<String>,
    headers: HeaderMap,
) -> Response {
    let uri = format!("/v1/sessions/{session}/lease");
    let context = match authorize(
        &state,
        HubAction::Mutation,
        Scope::PaneInput,
        &headers,
        "DELETE",
        &uri,
    ) {
        Ok(Some(context)) => context,
        Ok(None) => return unauthorized(),
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    match state
        .auth
        .as_ref()
        .unwrap()
        .release_lease(&context, &session, chrono::Utc::now())
    {
        Ok(()) => {
            state.events.controller_changed(&session);
            with_cors(StatusCode::NO_CONTENT.into_response(), &headers)
        }
        Err(_) => unauthorized(),
    }
}

#[derive(Debug, thiserror::Error)]
#[error("scope denied")]
struct ScopeDenied;

pub(super) fn authorize<R: SessionReadModel>(
    state: &HubState<R>,
    action: HubAction,
    scope: Scope,
    headers: &HeaderMap,
    method: &str,
    target_uri: &str,
) -> anyhow::Result<Option<AuthContext>> {
    let origin = request_origin(state, action, headers, method)?;
    if let Some(auth) = &state.auth {
        let authorization = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .context("authorization required")?;
        let proof = headers
            .get("dpop")
            .and_then(|v| v.to_str().ok())
            .context("proof required")?;
        let context = auth.authenticate_dpop(
            authorization,
            proof,
            &origin,
            method,
            target_uri,
            chrono::Utc::now(),
        )?;
        if !context.has(scope) { return Err(ScopeDenied.into()); }
        // cas-93d1: a preview origin shows a candidate Commander against live
        // data. Its scopes are already read-only; no mutation route is open
        // to it either, whatever scope that route asks for.
        if context.preview && action == HubAction::Mutation { return Err(ScopeDenied.into()); }
        Ok(Some(context))
    } else if state
        .authorizer
        .authorize(&HubRequest {
            action,
            origin: Some(origin),
        })
        .is_allowed()
    {
        Ok(None)
    } else {
        anyhow::bail!("unauthorized")
    }
}

fn request_origin<R: SessionReadModel>(
    state: &HubState<R>,
    action: HubAction,
    headers: &HeaderMap,
    method: &str,
) -> anyhow::Result<String> {
    if let Some(origin) = origin(headers) {
        return Ok(origin);
    }
    anyhow::ensure!(
        action != HubAction::Mutation && matches!(method, "GET" | "HEAD"),
        "origin required"
    );
    anyhow::ensure!(
        headers
            .get("sec-fetch-site")
            .and_then(|value| value.to_str().ok())
            == Some("same-origin"),
        "origin required"
    );
    let host = headers
        .get("host")
        .and_then(|value| value.to_str().ok())
        .context("host required")?;
    state
        .publication.lock().unwrap()
        .effective_origins
        .iter()
        .find(|effective| {
            url::Url::parse(effective)
                .ok()
                .is_some_and(|parsed| format!("{}://{host}", parsed.scheme()) == **effective)
        })
        .cloned()
        .context("effective origin mismatch")
}

fn origin(headers: &HeaderMap) -> Option<String> {
    headers
        .get("origin")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

fn with_cors(mut response: Response, request_headers: &HeaderMap) -> Response {
    if let Some(value) =
        origin(request_headers).and_then(|origin| HeaderValue::from_str(&origin).ok())
    {
        response
            .headers_mut()
            .insert("access-control-allow-origin", value);
        response
            .headers_mut()
            .insert("vary", HeaderValue::from_static("Origin"));
    }
    response
}

fn authorized<R: SessionReadModel>(
    state: &HubState<R>,
    action: HubAction,
    headers: &HeaderMap,
) -> bool {
    let origin = request_origin(state, action, headers, "GET").ok();
    state
        .authorizer
        .authorize(&HubRequest { action, origin })
        .is_allowed()
}

/// A 401 that says why (cas-d636). An authentication refusal carries its
/// machine-readable reason, whether a fresh proof can succeed, and the hub's
/// clock (so a device whose clock drifted can correct its proofs), in the
/// body and as RFC 9449 `WWW-Authenticate: DPoP error=...`. A failure of the
/// hub's own auth store is a retryable 503 (cas-cb94). Any other failure stays
/// the bare 401.
fn unauthorized_for(error: &anyhow::Error) -> Response {
    if error.is::<super::AuthStoreUnavailable>() {
        return auth_store_unavailable(error);
    }
    let Some(refusal) = error.downcast_ref::<super::AuthRefusal>().copied() else {
        return unauthorized();
    };
    let mut response = (
        StatusCode::UNAUTHORIZED,
        Json(LeaseRefusal::UnauthorizedWithReason {
            reason: refusal.code(),
            retryable: refusal.retryable(),
            server_time: chrono::Utc::now().timestamp(),
        }),
    )
        .into_response();
    if let Ok(value) = HeaderValue::from_str(&format!(
        "DPoP error=\"{}\", error_description=\"{}\"",
        refusal.dpop_error(),
        refusal.code()
    )) {
        response.headers_mut().insert("www-authenticate", value);
    }
    response.headers_mut().insert(
        "access-control-expose-headers",
        HeaderValue::from_static("WWW-Authenticate, X-Cas-Request-Id"),
    );
    response.headers_mut().insert("x-cas-refusal", HeaderValue::from_static(super::connection_recovery::refusal(refusal.code())));
    response
}

/// cas-cb94: the hub could not consult its auth state (EMFILE on prowl), so
/// the credential was never judged. Retry soon; the pairing is intact.
fn auth_store_unavailable(error: &anyhow::Error) -> Response {
    tracing::error!(error = %format!("{error:#}"), "hub auth store unavailable");
    let code = super::AuthStoreUnavailable::CODE;
    let mut response = (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(LeaseRefusal::AuthStoreUnavailable {
            reason: code,
            retryable: true,
            server_time: chrono::Utc::now().timestamp(),
        }),
    )
        .into_response();
    let headers = response.headers_mut();
    headers.insert("retry-after", HeaderValue::from_static("2"));
    headers.insert("x-cas-refusal", HeaderValue::from_static(code));
    headers.insert(
        "access-control-expose-headers",
        HeaderValue::from_static("Retry-After, X-Cas-Request-Id"),
    );
    response
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(LeaseRefusal::Unauthorized),
    )
        .into_response()
}

fn generic_not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({"error":"not_found"})),
    )
        .into_response()
}

fn internal_error(error: anyhow::Error) -> Response {
    tracing::warn!(%error, "Commander hub read failed");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({"error":"internal_error"})),
    )
        .into_response()
}

/// cassy#910: an artifact without a view URL answers with a status and a
/// stable code Commander can put into words; nothing internal leaks.
#[cfg(test)]
mod artifact_view_tests {
    use super::*;
    use crate::artifacts::ViewError;
    use crate::artifacts::cloud::ViewFailure;

    #[test]
    fn each_reason_an_artifact_cannot_be_viewed_has_its_own_status() {
        let cases = [
            (ViewError::Revoked(crate::artifacts::ArtifactRevoked { artifact_id: "art-fixture".into() }), StatusCode::GONE),
            (
                ViewError::NotInCloud {
                    status: "local".to_string(),
                },
                StatusCode::CONFLICT,
            ),
            (ViewError::NotLoggedIn, StatusCode::SERVICE_UNAVAILABLE),
            (
                ViewError::Cloud(ViewFailure::NotCommitted {
                    status: Some("pending".to_string()),
                    interaction: "GET …".to_string(),
                }),
                StatusCode::CONFLICT,
            ),
            (
                ViewError::Cloud(ViewFailure::NotFound {
                    interaction: "GET …".to_string(),
                }),
                StatusCode::NOT_FOUND,
            ),
            (
                ViewError::Cloud(ViewFailure::NotLive {
                    reason: "501".to_string(),
                }),
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            (
                ViewError::Cloud(ViewFailure::Failed {
                    reason: "boom".to_string(),
                    interaction: "GET …".to_string(),
                }),
                StatusCode::BAD_GATEWAY,
            ),
            (
                ViewError::Unknown("art-x".to_string()),
                StatusCode::NOT_FOUND,
            ),
            (
                ViewError::Store("disk".to_string()),
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
        ];
        for (error, expected) in cases {
            let label = format!("{error:?}");
            assert_eq!(artifact_view_error(error).status(), expected, "{label}");
        }
    }
}

#[cfg(test)]
mod machine_protocol_tests {
    use super::*;
    use crate::hub::proxy_frame;

    #[test]
    fn proto_2_binary_output_keeps_terminal_bytes_raw_after_the_route_header() {
        let payload = vec![0, 255, 0x1b, b'[', b'H', b'o', b'k'];
        let encoded = machine_binary_frame(
            "factory-a",
            &proxy_frame(DaemonMessage::Output {
                pane_id: "supervisor".into(),
                data: payload.clone(),
            }),
        )
        .unwrap()
        .unwrap();

        assert_eq!(&encoded[..4], MACHINE_PROTOCOL_MAGIC);
        assert_eq!(encoded[4], 1);
        assert_eq!(u16::from_be_bytes([encoded[5], encoded[6]]), 9);
        assert_eq!(u16::from_be_bytes([encoded[7], encoded[8]]), 10);
        assert_eq!(&encoded[9..18], b"factory-a");
        assert_eq!(&encoded[18..28], b"supervisor");
        assert_eq!(&encoded[28..], payload);
        assert!(!encoded.windows(6).any(|window| window == b"Output"));
    }

    #[test]
    fn non_pty_machine_messages_remain_on_the_json_channel() {
        let frame = proxy_frame(DaemonMessage::Pong);
        assert!(machine_binary_frame("factory-a", &frame).unwrap().is_none());
    }

    #[test]
    fn legacy_forbidden_refusal_round_trips_client_ref_and_preserves_legacy_shape() {
        assert_eq!(
            legacy_forbidden_error(Some("send-42")),
            serde_json::json!({"error": "forbidden", "client_ref": "send-42"})
        );
        assert_eq!(
            legacy_forbidden_error(None),
            serde_json::json!({"error": "forbidden"})
        );
    }

    #[test]
    fn multiplex_forbidden_refusal_round_trips_client_ref_and_preserves_legacy_shape() {
        assert_eq!(
            multiplex_forbidden_error("factory-a", Some("send-42")),
            serde_json::json!({
                "channel": "pty:factory-a",
                "error": {"code": "forbidden", "client_ref": "send-42"},
            })
        );
        assert_eq!(
            multiplex_forbidden_error("factory-a", None),
            serde_json::json!({
                "channel": "pty:factory-a",
                "error": {"code": "forbidden"},
            })
        );
    }

    /// cas-a0e2: a missing daemon upstream is answered with the retryable
    /// `upstream_unavailable` code on both channels, carrying the client_ref;
    /// any other failure keeps the `forbidden` refusal byte for byte.
    #[test]
    fn upstream_unavailable_is_a_distinct_retryable_code_cas_a0e2() {
        let unavailable = anyhow::Error::new(crate::hub::connector::UpstreamUnavailable {
            reason: "session upstream closed",
        });
        assert_eq!(
            legacy_send_error(&unavailable, Some("send-42")),
            serde_json::json!({
                "error": "upstream_unavailable",
                "retryable": true,
                "message": UPSTREAM_UNAVAILABLE_MESSAGE,
                "client_ref": "send-42",
            })
        );
        assert_eq!(
            multiplex_send_error(&unavailable, "factory-a", Some("send-42")),
            serde_json::json!({
                "channel": "pty:factory-a",
                "error": {
                    "code": "upstream_unavailable",
                    "retryable": true,
                    "message": UPSTREAM_UNAVAILABLE_MESSAGE,
                    "client_ref": "send-42",
                },
            })
        );
        // The browser's refusal rules must not read it as a control problem.
        for word in [
            "forbidden",
            "control",
            "lease",
            "denied",
            "permission",
            "observ",
        ] {
            assert!(
                !UPSTREAM_UNAVAILABLE_MESSAGE
                    .to_ascii_lowercase()
                    .contains(word),
                "{word}"
            );
        }

        let refused = anyhow::anyhow!("authorization refused");
        assert_eq!(
            legacy_send_error(&refused, Some("send-42")),
            legacy_forbidden_error(Some("send-42"))
        );
        assert_eq!(
            multiplex_send_error(&refused, "factory-a", None),
            multiplex_forbidden_error("factory-a", None)
        );
    }

    #[test]
    fn message_queued_reaches_only_the_socket_that_submitted_its_ref() {
        let mut pending = PendingRefs::from([(("factory-a".to_owned(), "send-42".to_owned()), PendingRefKind::Send)]);
        let queued = serde_json::to_vec(&DaemonMessage::MessageQueued {
            client_ref: Some("send-42".to_owned()),
            notification_id: 812,
            target: "patient-pelican-9".to_owned(),
            stamped: true,
            device_label: None,
            operator_label: None,
        })
        .unwrap();
        assert!(admit_correlated_daemon_frame(
            &mut pending,
            "factory-a",
            &None,
            &queued
        ));
        assert!(
            pending.is_empty(),
            "receipt is single-delivery to its submitter"
        );
        assert!(!admit_correlated_daemon_frame(
            &mut pending,
            "factory-a",
            &None,
            &queued
        ));

        let error = serde_json::to_vec(&DaemonMessage::Error {
            message: "enqueue failed".to_owned(),
            client_ref: Some("send-99".to_owned()),
        })
        .unwrap();
        pending.insert(("factory-a".to_owned(), "send-99".to_owned()), PendingRefKind::Send);
        assert!(admit_correlated_daemon_frame(
            &mut pending,
            "factory-a",
            &None,
            &error
        ));
    }

    #[test]
    fn live_operator_send_reaches_only_other_authenticated_viewers() {
        let temp = crate::test_support::private_hub_tempdir();
        let store = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
        let scopes: std::collections::BTreeSet<Scope> = [Scope::PaneRead].into_iter().collect();
        let sender = AuthContext::test_fixture("phone", "https://controller.example", scopes.clone());
        let viewer = AuthContext::test_fixture("desktop", "https://controller.example", scopes);
        let frame = serde_json::to_vec(&DaemonMessage::OperatorMessage(
            crate::ui::factory::ConversationHistoryMessage {
                notification_id: 41,
                client_ref: None,
                target: "supervisor".into(),
                text: "Question".into(),
                state: "sending".into(),
                pane_hold: None,
                stamped: true,
                reply_to: None,
                device_id: "phone".into(),
                operator_label: Some("Pixel 10".into()),
                session: "factory-a".into(),
                at: "2026-09-29T16:00:00Z".into(),
            },
        )).unwrap();
        assert!(!operator_message_allowed(&None, &frame));
        assert!(!operator_message_allowed(&Some((store.clone(), sender.clone())), &frame));
        assert!(operator_message_allowed(&Some((store.clone(), viewer)), &frame));
        let mut delivered: serde_json::Value = serde_json::from_slice(&frame).unwrap();
        delivered["OperatorMessage"]["state"] = serde_json::json!("delivered");
        let delivered = serde_json::to_vec(&delivered).unwrap();
        assert!(operator_message_allowed(&Some((store.clone(), sender.clone())), &delivered));
        // cas-062b: the sender also learns its turn is held behind its pane draft.
        let mut held: serde_json::Value = serde_json::from_slice(&frame).unwrap();
        held["OperatorMessage"]["pane_hold"] = serde_json::json!("Held: your pane draft is unsent");
        assert!(operator_message_allowed(&Some((store.clone(), sender)), &serde_json::to_vec(&held).unwrap()));
        let no_read = AuthContext::test_fixture("phone", "https://controller.example", Default::default());
        assert!(!operator_message_allowed(&Some((store, no_read)), &delivered));

    }
}

#[cfg(test)]
mod catalog_visibility_tests {
    use super::*;

    #[test]
    fn normal_catalog_keeps_running_dormant_daemons() {
        let live = super::super::fixture_session("live");
        let mut dead = live.clone();
        dead.name = "dead".into();
        dead.dormant = true;
        let mut empty = live.clone();
        empty.name = "empty".into();
        empty.workers.clear();
        let mut missing = live.clone();
        missing.name = "missing".into();
        missing.liveness = super::super::DaemonLiveness::MissingEndpoint;
        let mut crashed = live.clone();
        crashed.name = "crashed".into();
        crashed.liveness = super::super::DaemonLiveness::StaleMetadata;
        let mut ended = live.clone();
        ended.name = "ended".into();
        ended.ended = Some(crate::ui::factory::SessionEndOutcome {
            at: "2026-11-01T10:00:00Z".into(), reason: "exit".into(),
            workers_stopped: vec![], orphans: vec![], unverified: vec![],
            worker_states: vec![],
        });
        let all = vec![live, dead, empty, missing, crashed, ended];
        let visible = supervisor_sessions(all.clone(), false);
        assert_eq!(
            visible.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            vec!["live", "dead", "empty"]
        );
        assert_eq!(supervisor_sessions(all, true).iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), vec!["live", "dead", "empty"]);
    }
}

/// cas-a0e2: the send path when the session's daemon upstream is missing.
#[cfg(test)]
mod upstream_unavailable_tests {
    use super::*;
    use crate::hub::SessionMultiplexer;

    #[tokio::test]
    async fn pane_read_stream_keeps_first_authorization_without_per_frame_audit_cas_89fa() {
        let temp = crate::test_support::private_hub_tempdir();
        let root = temp.path().join("hub");
        let auth = AuthStore::open(&root, "audit-machine").unwrap();
        let now = chrono::Utc::now();
        let scopes = [Scope::PaneRead, Scope::PaneInput].into_iter().collect();
        let invite = auth.mint_pairing("https://controller.example", scopes, now).unwrap();
        let credential = auth.exchange_pairing(PairingExchange::test_fixture(
            invite.token, "audit-machine", "https://controller.example", invite.scopes.clone(),
        ), now).unwrap();
        let mut context = AuthContext::test_fixture(&credential.device_id, "https://controller.example", invite.scopes);
        context.credential_id = credential.credential_id;
        context.request_id = "read-stream-request".into();
        let session = "audit-stream-89fa";
        auth.acquire_lease(&context, session, now).unwrap();
        let trusted = Some((auth, context));
        let mut read_audit = ReadAudit::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (ready, connected) = tokio::sync::oneshot::channel();
        let (observed, delivered) = tokio::sync::oneshot::channel();
        let upstream = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(tcp).await.unwrap();
            ready.send(()).unwrap();
            for _ in 0..102 {
                let message = socket.next().await.unwrap().unwrap();
                serde_json::from_slice::<ClientMessage>(&message.into_data()).unwrap();
            }
            observed.send(()).unwrap();
            futures_util::future::pending::<()>().await;
        });
        let connector = DaemonConnector::new(SessionMultiplexer::new(8), MachineEventBus::new(8));
        let _viewer = connector.attach(session, port, std::iter::empty::<String>(), None).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), connected).await.unwrap().unwrap();
        let bytes = serde_json::to_vec(&ClientMessage::RequestPaneKeyframe { pane_id: "supervisor".into() }).unwrap();
        for _ in 0..100 {
            handle_client_message(&connector, session, &trusted, &bytes, &mut read_audit).await.unwrap();
        }
        let input = serde_json::to_vec(&ClientMessage::Input { pane_id: "supervisor".into(), data: b"x".to_vec() }).unwrap();
        for _ in 0..2 {
            handle_client_message(&connector, session, &trusted, &input, &mut read_audit).await.unwrap();
        }
        tokio::time::timeout(std::time::Duration::from_secs(5), delivered).await.unwrap().unwrap();
        drop(read_audit);
        let rows: Vec<serde_json::Value> = std::fs::read_to_string(root.join("audit.jsonl")).unwrap()
            .lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(rows.iter().filter(|row| row["action"] == "websocket_read").count(), 1);
        let mutations: Vec<_> = rows.iter().filter(|row| row["action"] == "websocket_mutation").collect();
        assert_eq!(mutations.len(), 2);
        assert!(mutations.iter().all(|row| row["request_id"] == "read-stream-request"));
        let summaries: Vec<_> = rows.iter().filter(|row| row["action"] == "websocket_read_summary").collect();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0]["request_id"], "read-stream-request");
        assert_eq!(summaries[0]["target_session"], session);
        let totals: serde_json::Value = serde_json::from_str(summaries[0]["detail"].as_str().unwrap()).unwrap();
        assert_eq!(totals["frames"], 100);
        assert_eq!(totals["bytes"], bytes.len() * 100);
        upstream.abort();
    }

    #[tokio::test]
    async fn send_refusal_preserves_pairing_scope_and_lease_causes_cas_5e60() {
        for (cause, scopes, expected_code, required_scope) in [
            ("revoked", vec![Scope::MessageSend], "pairing_required", None),
            ("message-scope", vec![Scope::PaneRead], "message_send_required", Some("message:send")),
            ("lease", vec![Scope::PaneInput], "forbidden", None),
        ] {
            let temp = crate::test_support::private_hub_tempdir();
            let auth = AuthStore::open(temp.path().join("hub"), "refusal-machine").unwrap();
            let now = chrono::Utc::now();
            let scopes = scopes.into_iter().collect();
            let invitation = auth.mint_pairing("https://controller.example", scopes, now).unwrap();
            let credential = auth.exchange_pairing(PairingExchange::test_fixture(
                invitation.token, "refusal-machine", "https://controller.example", invitation.scopes.clone(),
            ), now).unwrap();
            let context = AuthContext {
                device_id: credential.device_id, credential_id: credential.credential_id,
                device_label: "phone".into(), operator_label: "Operator".into(),
                controller_origin: "https://controller.example".into(), scopes: invitation.scopes,
                request_id: "refusal-request".into(), preview: false,
            };
            let frame = if cause == "lease" {
                serde_json::json!({"SupervisorCommand": {"command": "compact", "confirmed": false, "client_ref": "refused-send"}})
            } else {
                serde_json::json!({"SendMessage": {"target": "supervisor", "text": "Keep this message", "summary": "Test", "urgent": false, "client_ref": "refused-send", "attribution": MessageAttribution::default()}})
            };
            if cause == "revoked" {
                auth.revoke_device(&context.device_id, now).unwrap();
            }
            let connector = DaemonConnector::new(SessionMultiplexer::new(8), MachineEventBus::new(8));
            let failure = handle_client_message(&connector, "factory-a", &Some((auth, context)), &serde_json::to_vec(&frame).unwrap(), &mut ReadAudit::default())
                .await.expect_err("refusal must happen before the daemon boundary");
            assert!(!is_upstream_unavailable(&failure), "{cause}: {failure:#}");
            let legacy = legacy_send_error(&failure, Some("refused-send"));
            let multiplex = multiplex_send_error(&failure, "factory-a", Some("refused-send"));
            // pin: both socket protocols must preserve the refused operation's identity and actionable cause.
            assert_eq!(legacy["error"], expected_code, "{cause}: {failure:#}");
            assert_eq!(multiplex["error"]["code"], legacy["error"], "{cause}");
            assert_eq!(legacy["client_ref"], frame[if cause == "lease" { "SupervisorCommand" } else { "SendMessage" }]["client_ref"]);
            assert_eq!(multiplex["error"]["client_ref"], legacy["client_ref"]);
            assert_eq!(legacy["required_scope"].as_str(), required_scope, "{cause}");
            if cause != "lease" {
                assert!(legacy["message"].as_str().unwrap().contains("Pair this device again"), "{cause}");
                assert_eq!(multiplex["error"]["message"], legacy["message"]);
            }
        }
    }

    #[tokio::test]
    async fn supervisor_commands_require_control_confirmation_and_private_audited_receipts() {
        use crate::ui::factory::supervisor_commands::{SupervisorCommand, SupervisorCommandPhase, SupervisorCommandReceipt};
        let temp = crate::test_support::private_hub_tempdir();
        let root = temp.path().join("hub");
        let auth = AuthStore::open(&root, "command-machine").unwrap();
        let now = chrono::Utc::now();
        let scopes: std::collections::BTreeSet<Scope> = [Scope::PaneInput, Scope::PaneRead].into_iter().collect();
        let invitation = auth.mint_pairing("https://controller.example", scopes.clone(), now).unwrap();
        let credential = auth.exchange_pairing(PairingExchange::test_fixture(invitation.token, "command-machine", "https://controller.example", scopes.clone()), now).unwrap();
        let context = AuthContext {
            device_id: credential.device_id, credential_id: credential.credential_id,
            device_label: "phone".into(), operator_label: "Operator".into(),
            controller_origin: "https://controller.example".into(), scopes, request_id: "command-request".into(), preview: false,
        };
        let trusted = Some((auth.clone(), context.clone()));
        let connector = DaemonConnector::new(SessionMultiplexer::new(8), MachineEventBus::new(8));
        let command = |name: &str, confirmed: bool| serde_json::to_vec(&serde_json::json!({
            "SupervisorCommand": {"command": name, "confirmed": confirmed, "client_ref": "cmd-test"}
        })).unwrap();
        let no_lease = handle_client_message(&connector, "command-session", &trusted, &command("compact", false), &mut ReadAudit::default()).await.unwrap_err();
        assert!(!is_upstream_unavailable(&no_lease), "a command without control reached the daemon boundary");
        let cancel = serde_json::to_vec(&serde_json::json!({"SupervisorCommandCancel":{"client_ref":"cmd-test"}})).unwrap();
        let no_lease = handle_client_message(&connector, "command-session", &trusted, &cancel, &mut ReadAudit::default()).await.unwrap_err();
        assert!(!is_upstream_unavailable(&no_lease));
        auth.acquire_lease(&context, "command-session", now).unwrap();
        let allowed_cancel = handle_client_message(&connector, "command-session", &trusted, &cancel, &mut ReadAudit::default()).await.unwrap_err();
        assert!(is_upstream_unavailable(&allowed_cancel));
        let unconfirmed = handle_client_message(&connector, "command-session", &trusted, &command("clear", false), &mut ReadAudit::default()).await.unwrap_err();
        assert!(unconfirmed.to_string().contains("confirmation"));
        let arbitrary = handle_client_message(&connector, "command-session", &trusted, &command("/compact; whoami", true), &mut ReadAudit::default()).await.unwrap_err();
        assert!(!is_upstream_unavailable(&arbitrary));
        let allowed = handle_client_message(&connector, "command-session", &trusted, &command("compact", false), &mut ReadAudit::default()).await.unwrap_err();
        assert!(is_upstream_unavailable(&allowed), "allowlisted leased command did not reach the connector: {allowed:#}");

        let mut pending = PendingRefs::new();
        pending.insert(("command-session".into(), "cmd-test".into()), PendingRefKind::SupervisorCommand);
        let mut receipt = SupervisorCommandReceipt { device_id: "another-device".into(), client_ref: "cmd-test".into(), command: SupervisorCommand::Compact,
            phase: SupervisorCommandPhase::Observed, detail: "Native context reset observed".into(), output: String::new(), interactive: false };
        let frame = |receipt| serde_json::to_vec(&DaemonMessage::SupervisorCommandReceipt { receipt }).unwrap();
        assert!(!admit_correlated_daemon_frame(&mut pending, "command-session", &trusted, &frame(receipt.clone())));
        receipt.device_id = context.device_id;
        let bytes = frame(receipt);
        assert!(admit_correlated_daemon_frame(&mut pending, "command-session", &trusted, &bytes));
        assert!(!admit_correlated_daemon_frame(&mut pending, "command-session", &trusted, &bytes));
        let audit = std::fs::read_to_string(root.join("audit.jsonl")).unwrap();
        let rows: Vec<serde_json::Value> = audit.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert!(rows.iter().any(|row| row["action"] == "supervisor_command_invalid" && row["outcome"] == "denied"));
        // cas-7629: the refused unconfirmed Clear is denied, never left as a bare "requested".
        let clear: Vec<_> = rows.iter().filter(|row| row["action"] == "supervisor_command_clear").map(|row| row["outcome"].as_str().unwrap()).collect();
        assert_eq!(clear, ["denied"], "{audit}");
        assert!(rows.iter().any(|row| row["action"] == "supervisor_command_receipt" && row["outcome"] == "observed"));
    }

    /// cas-4039: a `!` line is typed into the supervisor's pane, so the hub
    /// itself refuses an unpaired device, one without pane:input and one without
    /// the lease, and no audit row ever carries the line.
    #[tokio::test]
    async fn a_shell_line_needs_pairing_pane_input_and_a_lease_and_stays_out_of_the_audit_cas_4039() {
        const LINE: &str = "cas hub pair --origin https://secret-4039.example";
        let temp = crate::test_support::private_hub_tempdir();
        let root = temp.path().join("hub");
        let auth = AuthStore::open(&root, "shell-machine").unwrap();
        let now = chrono::Utc::now();
        let pair = |scopes: &[Scope]| {
            let scopes: std::collections::BTreeSet<Scope> = scopes.iter().copied().collect();
            let invitation = auth.mint_pairing("https://controller.example", scopes.clone(), now).unwrap();
            let credential = auth.exchange_pairing(PairingExchange::test_fixture(
                invitation.token, "shell-machine", "https://controller.example", scopes.clone(),
            ), now).unwrap();
            AuthContext {
                device_id: credential.device_id, credential_id: credential.credential_id,
                device_label: "phone".into(), operator_label: "Operator".into(),
                controller_origin: "https://controller.example".into(), scopes, request_id: "shell-request".into(), preview: false,
            }
        };
        let reader = pair(&[Scope::MessageSend, Scope::PaneRead]);
        let writer = pair(&[Scope::PaneInput, Scope::PaneRead]);
        let frame = serde_json::to_vec(&serde_json::json!({"SupervisorCommand": {"command": "shell", "input": LINE, "client_ref": "cmd-shell"}})).unwrap();
        let connector = DaemonConnector::new(SessionMultiplexer::new(8), MachineEventBus::new(8));
        for (cause, device) in [("unpaired", None), ("no pane:input", Some(reader)), ("no lease", Some(writer.clone()))] {
            let trusted = device.map(|context| (auth.clone(), context));
            let failure = handle_client_message(&connector, "shell-session", &trusted, &frame, &mut ReadAudit::default())
                .await.expect_err("a refused device must not send a shell line");
            assert!(!is_upstream_unavailable(&failure), "{cause} reached the daemon boundary: {failure:#}");
        }
        auth.acquire_lease(&writer, "shell-session", now).unwrap();
        let allowed = handle_client_message(&connector, "shell-session", &Some((auth.clone(), writer)), &frame, &mut ReadAudit::default())
            .await.unwrap_err();
        assert!(is_upstream_unavailable(&allowed), "a leased pane:input device did not reach the connector: {allowed:#}");
        let audit = std::fs::read_to_string(root.join("audit.jsonl")).unwrap();
        assert!(audit.contains("supervisor_command_shell"), "{audit}");
        assert!(!audit.contains("secret-4039") && !audit.contains("hub pair"), "the line reached the audit log: {audit}");
    }

    /// Semantic sends need message:send alone, even without a pane lease.
    /// They reach the upstream boundary; raw terminal input remains refused.
    #[tokio::test]
    async fn a_send_with_no_daemon_upstream_is_audited_and_retryable_cas_a0e2() {
        let temp = crate::test_support::private_hub_tempdir();
        let root = temp.path().join("hub");
        let auth = AuthStore::open(&root, "machine-test").unwrap();
        let now = chrono::Utc::now();
        let scopes: std::collections::BTreeSet<Scope> =
            [Scope::MessageSend, Scope::PaneRead].into_iter().collect();
        let invitation = auth
            .mint_pairing("https://controller.example", scopes.clone(), now)
            .unwrap();
        let exchange = PairingExchange::test_fixture(
            invitation.token,
            "machine-test",
            "https://controller.example",
            scopes.clone(),
        );
        let credential = auth.exchange_pairing(exchange, now).unwrap();
        let phone = AuthContext {
            device_id: credential.device_id,
            credential_id: credential.credential_id,
            device_label: "phone".into(),
            operator_label: "Daniel".into(),
            controller_origin: "https://controller.example".into(),
            scopes,
            request_id: "request-a0e2".into(), preview: false,
        };
        let connector = DaemonConnector::new(SessionMultiplexer::new(8), MachineEventBus::new(8));
        let frame = serde_json::json!({
            "SendMessage": {
                "client_ref": "send-a0e2",
                "target": "patient-pelican-9",
                "text": "Do the burn down",
                "summary": "Cassy Cloud message",
                "urgent": false,
                "attribution": {
                    "device_id": null, "credential_id": null, "device_label": null,
                    "operator_label": null, "controller_origin": null, "request_id": null
                }
            }
        });
        let bytes = serde_json::to_vec(&frame).unwrap();

        let failure = handle_client_message(
            &connector,
            "factory-a",
            &Some((auth.clone(), phone.clone())),
            &bytes,
         &mut ReadAudit::default())
        .await
        .expect_err("no daemon upstream can take the message");
        assert!(is_upstream_unavailable(&failure), "{failure:#}");
        assert_eq!(
            multiplex_send_error(&failure, "factory-a", Some("send-a0e2"))["error"]["code"],
            "upstream_unavailable"
        );

        let audit = std::fs::read_to_string(root.join("audit.jsonl")).unwrap();
        let row = audit
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|row| row["outcome"] == "unavailable")
            .unwrap_or_else(|| panic!("no unavailable audit row in:\n{audit}"));
        assert_eq!(row["action"], "websocket_mutation");
        assert_eq!(row["target_session"], "factory-a");
        assert_eq!(row["request_id"], "request-a0e2");

        // Giving this send-only device a lease must not grant raw pane input.
        auth.acquire_lease(&phone, "factory-a", now).unwrap();
        let input = serde_json::to_vec(&ClientMessage::Input {
            pane_id: "supervisor".into(),
            data: b"whoami\n".to_vec(),
        }).unwrap();
        let refused = handle_client_message(
            &connector,
            "factory-a",
            &Some((auth.clone(), phone)),
            &input,
         &mut ReadAudit::default())
        .await
        .expect_err("message:send and a lease do not grant pane:input");
        assert!(!is_upstream_unavailable(&refused));
        let legacy = legacy_send_error(&refused, Some("send-a0e2"));
        assert_eq!(legacy["error"], "forbidden");
        assert_eq!(legacy["required_scope"], "pane:input");
        assert!(legacy["message"].as_str().unwrap().contains("Pair this device again"));
        let multiplex = multiplex_send_error(&refused, "factory-a", Some("send-a0e2"));
        assert_eq!(multiplex["error"]["message"], legacy["message"]);
    }
}
