use std::time::Instant;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use super::{
    AuthContext, HubState, artifact_proxy, authorize, generic_not_found, internal_error,
    unauthorized, unauthorized_for, with_cors,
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

/// Mint a ticket that opens one HTML page, framed only by the minting
/// device's Commander origin (cas-3aff): a published page attached to the
/// session's thread (`art-…`), a local file a reply names (`file-…`), or the
/// empty page a reply's live HTML is written into (`stage-live`). The
/// page is served by [`visual_page`]; an iframe or tab can't send DPoP, so the
/// ticket is the capability. The shared artifact path refuses, before any
/// fetch, a reference that isn't an HTML page this session may read.
pub(super) async fn visual_page_ticket<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path((session, artifact)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    use crate::hub::visual_pages::{LIVE_PAGE, PAGE_MIME_ALLOWLIST};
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
    if artifact == LIVE_PAGE {
        // A live page has no file to admit: it opens empty, for a session
        // this machine runs.
        if !live_page_open(&state, &context, &session).await {
            return with_cors(generic_not_found(), &headers);
        }
    } else if let Err(refused) = super::artifact_proxy::issue_session_artifact_ticket(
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

/// Whether a live page may be minted or served now. It is what the shared
/// artifact path rechecks before every read (`artifact_proxy::fetch_artifact`),
/// less the file: the minting device is still paired with the credential,
/// origin and session scope its ticket was minted under, and the session is
/// one this machine runs. Revoking the device, rotating its credential or
/// narrowing its scopes closes a live ticket as it closes any other page.
async fn live_page_open<R: SessionReadModel>(
    state: &HubState<R>,
    context: &AuthContext,
    session: &str,
) -> bool {
    let Some(auth) = &state.auth else {
        return false;
    };
    context.has(Scope::SessionRead)
        && auth.ensure_active_context(context, chrono::Utc::now()).is_ok()
        && state
            .catalog
            .list()
            .await
            .is_ok_and(|sessions| sessions.iter().any(|found| found.name == session))
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct PageQuery {
    theme: Option<String>,
}

/// Serve a page, or what it loads from beside itself, under the page's
/// sandbox policy (cas-3aff). A published page's siblings are the artifacts
/// attached to its session's thread, named by id; a local page's are the files
/// in its own directory, named by relative path. Bytes come through the shared
/// session artifact path with the minting device's context, rechecked live;
/// every refusal keeps Commander's own strict policy.
pub(super) async fn visual_page<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path((ticket, path)): Path<(String, String)>,
    Query(query): Query<PageQuery>,
    headers: HeaderMap,
) -> Response {
    use crate::hub::visual_pages::{
        LIVE_PAGE, PAGE_MIME_ALLOWLIST, page_csp, page_scheme, stage_document,
    };
    let Some(held) = state.pages.resolve(&ticket, Instant::now()) else {
        return generic_not_found();
    };
    let Ok(policy) = HeaderValue::from_str(&page_csp(&held.context.controller_origin)) else {
        return generic_not_found();
    };
    let is_page = path == held.page;
    let local = held.page.starts_with(super::local_image::LOCAL_FILE_PREFIX);
    // A sibling is resolved by the kind of page the ticket opened, never by
    // what its own name looks like.
    let mut response = if held.page == LIVE_PAGE {
        // The empty document and nothing beside it: a live page reads no file
        // and no artifact of the session. No shared artifact fetch stands
        // behind it, so its permission is rechecked here.
        if !is_page || !live_page_open(&state, &held.context, &held.session).await {
            return generic_not_found();
        }
        (
            [("content-type", "text/html"), ("cache-control", "no-store")],
            "<!doctype html>",
        )
            .into_response()
    } else if is_page {
        artifact_proxy::fetch_session_artifact(&state, held.context, &held.session, &path, &headers, PAGE_MIME_ALLOWLIST).await
    } else if local {
        artifact_proxy::fetch_page_sibling(&state, held.context, &held.session, &held.page, &path, &headers).await
    } else {
        artifact_proxy::fetch_thread_artifact(&state, held.context, &held.session, &path, &headers).await
    };
    // No origin may read a refusal, or the page itself: it is navigated to.
    response.headers_mut().remove("access-control-allow-origin");
    if !response.status().is_success() {
        return response;
    }
    let html = response.headers().get("content-type").is_some_and(|mime| mime == "text/html");
    if html && local {
        // A file with no charset of its own would otherwise be read as Latin-1.
        response.headers_mut().insert(
            "content-type",
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
    }
    // A ranged read keeps the stored bytes; a whole document gets the bridge.
    if html && response.status() == StatusCode::OK {
        let scheme = query.theme.as_deref().and_then(page_scheme).filter(|_| is_page);
        response = stage_document(response, scheme).await;
    }
    let out = response.headers_mut();
    if !is_page {
        // The page's origin is opaque, so its own module scripts, fetches and
        // fonts are cross-origin reads. The ticket in the path is the
        // capability, and no credential is sent.
        out.insert("access-control-allow-origin", HeaderValue::from_static("*"));
    }
    out.insert("content-disposition", HeaderValue::from_static("inline"));
    response
        .extensions_mut()
        .insert(crate::hub::visual_pages::PageContentSecurityPolicy(policy));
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
