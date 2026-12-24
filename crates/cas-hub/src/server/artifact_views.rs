use std::time::Instant;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use super::{
    HubState, artifact_proxy, authorize, generic_not_found, internal_error, unauthorized,
    unauthorized_for, with_cors,
};
use crate::hub::factory_hooks::bridge_host;
use crate::hub::{HubAction, Scope, SessionReadModel};

/// A short-lived signed URL for viewing an artifact the session published
/// (cassy#910), so a Commander report card can open the hosted copy. The
/// machine asks Cloud with its own credentials: the browser never holds a
/// Cloud token, and the URL it gets points at the blob store's own origin.
/// Only a record Cloud committed has one; the reply says why otherwise.
pub(super) async fn artifact_view_url<R: SessionReadModel>(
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
        let root = bridge_host().session_project_root(&session)?;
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
pub(super) async fn visual_page_ticket<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path((session, artifact)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    use crate::hub::visual_pages::PAGE_MIME_ALLOWLIST;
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
pub(super) struct PageQuery {
    theme: Option<String>,
}

/// Serve a visual reply page, or a passive asset it references by artifact
/// id, under the sandbox policy (cas-3aff). Bytes come through the shared
/// session artifact path with the minting device's context, rechecked live;
/// every refusal keeps Commander's own strict policy.
pub(super) async fn visual_page<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path((ticket, artifact)): Path<(String, String)>,
    Query(query): Query<PageQuery>,
    headers: HeaderMap,
) -> Response {
    use crate::hub::visual_pages::{
        PAGE_MIME_ALLOWLIST, SUB_ASSET_MIME_ALLOWLIST, declare_scheme, local_page_csp, page_csp,
        page_scheme,
    };
    let Some(held) = state.pages.resolve(&ticket, Instant::now()) else {
        return generic_not_found();
    };
    let is_page = artifact == held.page;
    // GH #2987: a reply's local file is one self-contained document. Its
    // ticket opens no sibling, and its policy names no hub source.
    let local = held.page.starts_with(super::local_image::LOCAL_FILE_PREFIX);
    if local && !is_page {
        return generic_not_found();
    }
    let allowlist = if is_page {
        PAGE_MIME_ALLOWLIST
    } else {
        SUB_ASSET_MIME_ALLOWLIST
    };
    let origin = &held.context.controller_origin;
    let policy = if local { local_page_csp(origin) } else { page_csp(origin) };
    let Ok(policy) = HeaderValue::from_str(&policy) else {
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
    if local && response.status().is_success() {
        // The local file resolver proved UTF-8 text; say so, as a file with
        // no charset of its own would otherwise be read as Latin-1.
        response.headers_mut().insert(
            "content-type",
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
    }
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
        extensions.insert(crate::hub::visual_pages::PageContentSecurityPolicy(policy));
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
