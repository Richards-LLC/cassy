//! Session-scoped media tickets and bounded, credential-free blob streaming.
use super::*;
pub use crate::hub::auth::MediaTicket;
use crate::artifacts::paths::LocalFileRefusal;
use cas_store::PublishedArtifact;
use cas_types::ARTIFACT_MAX_BYTES;
use std::io::{self, Read, Seek};

#[derive(Deserialize)]
pub(super) struct MediaQuery {
    t: Option<String>,
    download: Option<String>,
}

/// A route can add a restrictive policy without replacing the application CSP.
/// Multiple CSP fields are enforced together by browsers.
#[derive(Clone)]
pub(crate) struct AdditionalContentSecurityPolicy(pub HeaderValue);

const MEDIA_MIME_ALLOWLIST: &[&str] = &["image/*", "video/*", "audio/*", "application/pdf"];
/// Every type: for what a page loads under its own sandbox policy.
const ANY_MIME: &[&str] = &["*/*"];
/// A published artifact's bytes never change under its id, so the device may
/// keep them for as long as a ticket lasts. Never a shared cache.
const IMMUTABLE_CACHE: &str = "private, max-age=28800, immutable";
/// The other types the media routes hand over, never as a document: each is a
/// sandboxed attachment. HTML needs an explicit `download=1`.
const DOWNLOAD_FILE_MIME_ALLOWLIST: &[&str] = &[
    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    "application/zip",
    "application/json",
    "text/csv",
    "text/plain",
    "text/markdown",
    "text/vtt",
    "text/html",
];

/// How an admitted artifact is served.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Delivery {
    /// Under its own type, by the route's allowlist.
    Inline,
    /// As sandboxed UTF-8 plain text.
    Text,
    /// As a sandboxed download of the original bytes.
    Attachment,
}

/// `attachment` under the file's own name. The quoted form is safe ASCII; a name
/// it cannot carry exactly is also given in the RFC 5987 form.
fn attachment(name: &str) -> HeaderValue {
    let name: String = name.chars().filter(|ch| !ch.is_control() && !matches!(ch, '"' | '/' | '\\')).collect();
    let name = if name.trim().is_empty() { "download" } else { name.as_str() };
    let ascii: String = name.chars().map(|ch| if ch.is_ascii() { ch } else { '_' }).collect();
    let mut value = format!("attachment; filename=\"{ascii}\"");
    if ascii != name || name.contains('%') {
        value.push_str(&format!("; filename*=UTF-8''{}", urlencoding::encode(name)));
    }
    HeaderValue::from_str(&value).unwrap_or_else(|_| HeaderValue::from_static("attachment"))
}

fn mime_allowed(mime: &str, allowlist: &'static [&'static str]) -> bool {
    let valid_token = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'+'))
    };
    let Some((family, subtype)) = mime.split_once('/') else {
        return false;
    };
    valid_token(family)
        && valid_token(subtype)
        && allowlist.iter().any(|allowed| {
            *allowed == mime
                || *allowed == "*/*"
                || allowed
                    .strip_suffix("/*")
                    .is_some_and(|allowed_family| allowed_family == family)
        })
}

enum ArtifactSource {
    Cloud(std::path::PathBuf),
    Composer(std::fs::File),
    /// A previewable file a reply names by path, proven by `local_image`.
    Local(std::fs::File),
    PublishedImage(Vec<u8>),
}

struct ScopedArtifact {
    record: PublishedArtifact,
    source: ArtifactSource,
}

/// What a route asks a session for.
#[derive(Clone, Copy)]
enum Target<'a> {
    /// A published artifact, an own upload or a `local-…`/`file-…` reference.
    Artifact(&'a str),
    /// Only an artifact attached to the session's thread: never a path on
    /// disk and never an upload, whatever the reference looks like.
    Attached(&'a str),
    /// The file at `path` beside the local page `page`.
    Beside { page: &'a str, path: &'a str },
}

impl ScopedArtifact {
    fn local_file(&self) -> bool {
        matches!(self.source, ArtifactSource::Local(_))
            && self.record.id.starts_with(super::local_image::LOCAL_FILE_PREFIX)
    }

    /// How the route serves this artifact, or `None` when it does not. Only the
    /// media routes serve more than their allowlist.
    fn admission(&self, allowlist: &'static [&'static str], download: bool) -> Option<Delivery> {
        let mime = self.record.mime.as_str();
        let allowed = mime_allowed(mime, allowlist);
        let deliverable = allowlist == MEDIA_MIME_ALLOWLIST && mime_allowed(mime, DOWNLOAD_FILE_MIME_ALLOWLIST);
        if download && (allowed || deliverable) {
            Some(Delivery::Attachment)
        } else if allowed {
            Some(Delivery::Inline)
        } else if !deliverable || mime == "text/html" {
            None
        } else if (self.local_file() && matches!(mime, "text/markdown" | "text/vtt"))
            || (matches!(self.source, ArtifactSource::Composer(_)) && mime == "text/plain")
        {
            // Commander previews local Markdown, a clip's chapters and an
            // uploaded note from their text.
            Some(Delivery::Text)
        } else {
            Some(Delivery::Attachment)
        }
    }
}

/// Resolve only a published thread ref, the session's own composer upload or
/// a local file its project's write roots admit.
async fn scoped<R: SessionReadModel>(
    state: &HubState<R>,
    session: &str,
    target: Target<'_>,
) -> Result<ScopedArtifact, Response> {
    let found = state
        .catalog
        .list()
        .await
        .map_err(|_| generic_not_found())?
        .into_iter()
        .find(|candidate| candidate.name == session)
        .ok_or_else(generic_not_found)?;
    let project = found.project_dir.ok_or_else(generic_not_found)?;
    let attached_only = matches!(target, Target::Attached(_));
    let (artifact, beside) = match target {
        Target::Artifact(artifact) | Target::Attached(artifact) => (artifact.to_owned(), None),
        Target::Beside { page, path } => (path.to_owned(), Some(page.to_owned())),
    };
    let session = session.to_owned();
    tokio::task::spawn_blocking(move || {
        let root = crate::store::find_cas_root_ignoring_env(std::path::Path::new(&project)).ok()?;
        if let Some(page) = beside {
            let (record, file) = super::local_image::open_page_sibling(&root, &page, &artifact).ok()?;
            return Some(Ok(ScopedArtifact { record, source: ArtifactSource::Local(file) }));
        }
        if !attached_only && (artifact.starts_with(super::local_image::LOCAL_IMAGE_PREFIX) || artifact.starts_with(super::local_image::LOCAL_FILE_PREFIX)) {
            return match super::local_image::open_local_image(&root, &artifact) {
                Ok((record, file)) => Some(Ok(ScopedArtifact { record, source: ArtifactSource::Local(file) })),
                Err(error) => error.downcast::<LocalFileRefusal>().ok().map(Err),
            };
        }
        let store = cas_store::SqliteArtifactStore::open(&root).ok()?;
        if !attached_only
            && let Some(record) = store.get(&artifact).ok()?
            && record.revocation.is_none()
            && record.task_id == format!("commander-{session}")
        {
            let file = super::composer_upload::open_preview(&root, &session, &record).ok()?;
            return Some(Ok(ScopedArtifact {
                record,
                source: ArtifactSource::Composer(file),
            }));
        }
        let record = store.get_for_session(&artifact, &session).ok()??;
        if record.revocation.is_some()
            || record.size_bytes == 0
            || record.size_bytes > ARTIFACT_MAX_BYTES
        {
            return None;
        }
        let source = match (record.status.as_str(), record.cloud_artifact_id.as_deref()) {
            ("committed", Some(id)) if !id.is_empty() => ArtifactSource::Cloud(root),
            ("local", None) if crate::artifacts::is_preview_image(&record.mime) => {
                let relative = store.preview_source(&record.id).ok()?;
                let path = std::path::Path::new(relative.as_deref().unwrap_or(&record.name));
                ArtifactSource::PublishedImage(super::local_image::read_published_image(&root, &record, path)?)
            }
            _ => return None,
        };
        Some(Ok(ScopedArtifact { record, source }))
    })
    .await
    .ok()
    .flatten()
    .ok_or_else(generic_not_found)?
    .map_err(|refused| {
        let code = match refused {
            LocalFileRefusal::OutsideWriteRoots => "outside_write_roots",
            LocalFileRefusal::PrivatePath => "private_path",
        };
        (StatusCode::FORBIDDEN, Json(serde_json::json!({ "error": code }))).into_response()
    })
}

fn private(response: Response, headers: &HeaderMap) -> Response {
    cached(response, headers, "private, no-store")
}

fn cached(mut response: Response, headers: &HeaderMap, policy: &'static str) -> Response {
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static(policy));
    with_cors(response, headers)
}

fn refusal(error: &anyhow::Error) -> Response {
    if error.is::<ScopeDenied>() {
        (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({"error":"forbidden"})),
        )
            .into_response()
    } else {
        unauthorized_for(error)
    }
}

/// Issue a reusable ticket only for a live SessionRead context and a published
/// ref in that session's thread or its own upload. `allowlist` is a static, server-owned MIME list,
/// never request input; page routes can admit HTML without relaxing media routes.
pub async fn issue_session_artifact_ticket<R: SessionReadModel>(
    state: &HubState<R>,
    context: &AuthContext,
    session: &str,
    artifact: &str,
    allowlist: &'static [&'static str],
) -> Result<MediaTicket, Response> {
    let auth = state.auth.as_ref().ok_or_else(unauthorized)?;
    if !context.has(Scope::SessionRead) {
        return Err(refusal(&ScopeDenied.into()));
    }
    auth.ensure_active_context(context, chrono::Utc::now())
        .map_err(|error| refusal(&error))?;
    let found = scoped(state, session, Target::Artifact(artifact)).await
        // Only the media ticket explains a refused path.
        .map_err(|refused| if allowlist == MEDIA_MIME_ALLOWLIST { refused } else { generic_not_found() })?;
    // One media ticket views and downloads. An HTML file's only downloads: its
    // page is served by the page route under the page policy.
    if found.admission(allowlist, true).is_none() {
        return Err(generic_not_found());
    }
    let mut ticket = auth.issue_media_ticket(context, session, artifact, chrono::Utc::now())
        .map_err(|error| refusal(&error))?;
    ticket.name = Some(found.record.name);
    ticket.mime = Some(found.record.mime);
    ticket.size_bytes = Some(found.record.size_bytes);
    Ok(ticket)
}

/// The opaque URL itself supplies the bound session after HMAC, expiry and
/// pairing-generation checks. Call fetch_session_artifact next to recheck the
/// thread ref, live permission and the route's own MIME allowlist.
pub fn authenticate_session_artifact_ticket<R: SessionReadModel>(
    state: &HubState<R>,
    ticket: &str,
    artifact: &str,
) -> Result<(String, AuthContext), Response> {
    state
        .auth
        .as_ref()
        .ok_or_else(unauthorized)?
        .authenticate_artifact_ticket(ticket, artifact, chrono::Utc::now())
        .map_err(|error| refusal(&error))
}

pub(super) async fn ticket<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path((session, artifact)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let uri = format!("/v1/sessions/{session}/artifacts/{artifact}/ticket");
    let context = match authorize(
        &state,
        HubAction::SessionRead,
        Scope::SessionRead,
        &headers,
        "POST",
        &uri,
    ) {
        Ok(Some(context)) => context,
        Ok(None) => return private(unauthorized(), &headers),
        Err(error) => return private(refusal(&error), &headers),
    };
    match issue_session_artifact_ticket(
        &state,
        &context,
        &session,
        &artifact,
        MEDIA_MIME_ALLOWLIST,
    )
    .await
    {
        Ok(ticket) => private(Json(ticket).into_response(), &headers),
        Err(response) => private(response, &headers),
    }
}

pub(super) async fn preflight<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    uri: OriginalUri,
    headers: HeaderMap,
) -> Response {
    let mut response = super::preflight(State(state), uri, headers).await;
    if response.status() == StatusCode::NO_CONTENT {
        response.headers_mut().insert(
            "access-control-allow-headers",
            HeaderValue::from_static("Authorization, DPoP, Content-Type, Range"),
        );
    }
    response
}

/// One byte range; metadata bounds it before any upstream request.
fn range(headers: &HeaderMap, size: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(header) = headers.get("range") else {
        return Ok(None);
    };
    let (start, end) = header
        .to_str()
        .map_err(|_| ())?
        .strip_prefix("bytes=")
        .ok_or(())?
        .split_once('-')
        .ok_or(())?;
    let (start, end) = if start.is_empty() {
        let suffix = end.parse::<u64>().map_err(|_| ())?;
        if suffix == 0 {
            return Err(());
        }
        (size.saturating_sub(suffix), size - 1)
    } else {
        let start = start.parse::<u64>().map_err(|_| ())?;
        let end = if end.is_empty() {
            size - 1
        } else {
            end.parse::<u64>().map_err(|_| ())?.min(size - 1)
        };
        (start, end)
    };
    if start >= size || start > end {
        return Err(());
    }
    Ok(Some((start, end)))
}

fn unsatisfied(size: u64) -> Response {
    let mut response = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
    response.headers_mut().insert(
        "content-range",
        HeaderValue::from_str(&format!("bytes */{size}")).unwrap(),
    );
    response
}

pub(super) async fn content<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path((session, artifact)): Path<(String, String)>,
    Query(query): Query<MediaQuery>,
    headers: HeaderMap,
) -> Response {
    if state.auth.is_none() {
        return private(unauthorized(), &headers);
    }
    let uri = format!("/v1/sessions/{session}/artifacts/{artifact}/content");
    let context = if headers.contains_key("authorization") {
        match authorize(
            &state,
            HubAction::SessionRead,
            Scope::SessionRead,
            &headers,
            "GET",
            &uri,
        ) {
            Ok(Some(context)) => context,
            Err(error) => return private(refusal(&error), &headers),
            _ => return private(unauthorized(), &headers),
        }
    } else {
        let Some(ticket) = query.t.as_deref() else {
            return private(unauthorized(), &headers);
        };
        match authenticate_session_artifact_ticket(&state, ticket, &artifact) {
            Ok((bound_session, context))
                if bound_session == session
                    && origin(&headers)
                        .is_none_or(|origin| origin == context.controller_origin) =>
            {
                context
            }
            Ok(_) => return private(unauthorized(), &headers),
            Err(response) => return private(response, &headers),
        }
    };
    let download = matches!(query.download.as_deref(), Some("1" | "true"));
    fetch_session_media(&state, context, &session, &artifact, &headers, download).await
}

/// Fixed media facade: callers cannot relax which types are viewed and which
/// only download.
async fn fetch_session_media<R: SessionReadModel>(
    state: &HubState<R>,
    context: AuthContext,
    session: &str,
    artifact: &str,
    headers: &HeaderMap,
    download: bool,
) -> Response {
    if origin(headers).is_some_and(|origin| origin != context.controller_origin) {
        return private(unauthorized(), headers);
    }
    let mut response = fetch_artifact(
        state,
        context,
        session,
        Target::Artifact(artifact),
        headers,
        MEDIA_MIME_ALLOWLIST,
        download,
    )
    .await;
    if response.status().is_success()
        && response.headers().get("content-type").is_some_and(|mime| {
            mime.to_str()
                .is_ok_and(|mime| mime.eq_ignore_ascii_case("image/svg+xml"))
        })
    {
        response
            .extensions_mut()
            .insert(AdditionalContentSecurityPolicy(HeaderValue::from_static(
                "default-src 'none'; sandbox",
            )));
    }
    response
}

/// Fetch only a server-resolved, session-referenced artifact. All consumers
/// retain reusable Range handling, cancellation/backpressure and no upstream
/// bearer forwarding. A published artifact keeps Cloud's 25 MiB ceiling and may
/// be cached privately; a local file streams at any size and is never stored.
/// A caller admitting HTML must apply its own sandbox/CSP and HTTP Origin
/// policy before returning it. Origin binding for the media route remains in
/// the fixed media facade.
pub async fn fetch_session_artifact<R: SessionReadModel>(
    state: &HubState<R>,
    context: AuthContext,
    session: &str,
    artifact: &str,
    headers: &HeaderMap,
    allowlist: &'static [&'static str],
) -> Response {
    fetch_artifact(state, context, session, Target::Artifact(artifact), headers, allowlist, false).await
}

/// Fetch what a published page names beside itself: an artifact of any type
/// attached to the session's thread, and nothing else. A `file-…` or `local-…`
/// reference, or an upload's id, is not found. The caller applies the page's
/// sandbox policy.
pub(crate) async fn fetch_thread_artifact<R: SessionReadModel>(
    state: &HubState<R>,
    context: AuthContext,
    session: &str,
    artifact: &str,
    headers: &HeaderMap,
) -> Response {
    fetch_artifact(state, context, session, Target::Attached(artifact), headers, ANY_MIME, false).await
}

/// Fetch the file at `path` beside the local page `page`, of any known type.
/// The caller applies the page's sandbox policy.
pub(crate) async fn fetch_page_sibling<R: SessionReadModel>(
    state: &HubState<R>,
    context: AuthContext,
    session: &str,
    page: &str,
    path: &str,
    headers: &HeaderMap,
) -> Response {
    fetch_artifact(state, context, session, Target::Beside { page, path }, headers, ANY_MIME, false).await
}

async fn fetch_artifact<R: SessionReadModel>(
    state: &HubState<R>,
    context: AuthContext,
    session: &str,
    target: Target<'_>,
    headers: &HeaderMap,
    allowlist: &'static [&'static str],
    download: bool,
) -> Response {
    let Some(auth) = state.auth.clone() else {
        return private(unauthorized(), headers);
    };
    if !context.has(Scope::SessionRead) {
        return private(refusal(&ScopeDenied.into()), headers);
    }
    if let Err(error) = auth.ensure_active_context(&context, chrono::Utc::now()) {
        return private(refusal(&error), headers);
    }
    let found = match scoped(state, session, target).await {
        Ok(found) => found,
        Err(response) => return private(response, headers),
    };
    let Some(delivery) = found.admission(allowlist, download) else {
        return private(generic_not_found(), headers);
    };
    let ScopedArtifact { record, source } = found;
    let cache = match source {
        ArtifactSource::Cloud(_) | ArtifactSource::PublishedImage(_) => IMMUTABLE_CACHE,
        ArtifactSource::Composer(_) | ArtifactSource::Local(_) => "private, no-store",
    };
    if HeaderValue::from_str(&record.mime).is_err() {
        return private(generic_not_found(), headers);
    }
    let requested = match range(headers, record.size_bytes) {
        Ok(range) => range,
        Err(()) => return private(unsatisfied(record.size_bytes), headers),
    };
    let (start, end) = requested.unwrap_or((0, record.size_bytes - 1));
    let size = record.size_bytes;
    let count = end - start + 1;
    let mime = record.mime.clone();
    let record_name = record.name.clone();
    #[cfg(any(test, feature = "test-support"))]
    let injected = state.artifact_cloud_client.clone();
    #[cfg(any(test, feature = "test-support"))]
    let stream_clock = state.artifact_stream_clock.clone();
    let (head_tx, head_rx) = tokio::sync::oneshot::channel();
    let (body_tx, body_rx) = tokio::sync::mpsc::channel::<Result<Vec<u8>, io::Error>>(4);
    tokio::task::spawn_blocking(move || {
        // Resolve only the server-owned cloud id after all local checks. The
        // signed URL and upstream errors never appear in client errors/logs.
        // The reader, how many leading bytes to discard to reach `start`, and
        // whether the stream must end exactly where the range does.
        let opened = (|| -> anyhow::Result<(Box<dyn Read + Send + Sync>, u64, bool)> {
            auth.ensure_active_context(&context, chrono::Utc::now())?;
            let root = match source {
                ArtifactSource::Composer(mut file) | ArtifactSource::Local(mut file) => {
                    // Seek, so a late range of a large clip reads only itself.
                    file.seek(io::SeekFrom::Start(start))?;
                    return Ok((Box::new(file), 0, requested.is_none()));
                }
                ArtifactSource::PublishedImage(bytes) => {
                    return Ok((Box::new(io::Cursor::new(bytes)), start, requested.is_none()));
                }
                ArtifactSource::Cloud(root) => root,
            };
            #[cfg(any(test, feature = "test-support"))]
            let client = injected.or_else(|| crate::artifacts::cloud_client(&root));
            #[cfg(not(any(test, feature = "test-support")))]
            let client = crate::artifacts::cloud_client(&root);
            let client = client.context("media unavailable")?;
            let view = client.view_url(
                record
                    .cloud_artifact_id
                    .as_deref()
                    .context("media unavailable")?,
            )?;
            if let Some(expiry) = view.expires_at.as_deref() {
                anyhow::ensure!(
                    chrono::DateTime::parse_from_rfc3339(expiry)? > chrono::Utc::now(),
                    "media unavailable"
                );
            }
            let url = url::Url::parse(&view.url)?;
            anyhow::ensure!(
                url.username().is_empty()
                    && url.password().is_none()
                    && (url.scheme() == "https"
                        || (url.scheme() == "http"
                            && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "::1")))),
                "media unavailable"
            );
            let agent = ureq::AgentBuilder::new()
                .redirects(0)
                // A paused downstream consumer can backpressure this stream for
                // longer than two minutes. Bound socket inactivity, not total
                // body lifetime; a client can re-ticket and resume after failure.
                .timeout_connect(Duration::from_secs(10))
                .timeout_read(Duration::from_secs(120))
                .timeout_write(Duration::from_secs(120))
                .build();
            let mut request = agent.get(url.as_str()).set("Accept-Encoding", "identity");
            if requested.is_some() {
                request = request.set("Range", &format!("bytes={start}-{end}"));
            }
            let response = request.call()?;
            let partial = response.status() == 206;
            anyhow::ensure!(
                response.status() == 200 || (partial && requested.is_some()),
                "media unavailable"
            );
            if let Some(length) = response.header("content-length") {
                anyhow::ensure!(
                    length.parse::<u64>()? <= ARTIFACT_MAX_BYTES,
                    "media unavailable"
                );
            }
            if partial {
                anyhow::ensure!(
                    response.header("content-range")
                        == Some(format!("bytes {start}-{end}/{size}").as_str()),
                    "media unavailable"
                );
            }
            let skip = if partial { 0 } else { start };
            Ok((response.into_reader(), skip, partial || requested.is_none()))
        })();
        let (mut reader, skip, exact) = match opened {
            Ok(opened) => opened,
            Err(_) => {
                let _ = head_tx.send(false);
                return;
            }
        };
        if head_tx.send(true).is_err() {
            return;
        }
        let transfer = (|| -> io::Result<()> {
            if io::copy(&mut reader.by_ref().take(skip), &mut io::sink())? != skip {
                return Err(io::Error::other("short media stream"));
            }
            let mut remaining = count;
            let mut last_auth_check: Option<Instant> = None;
            while remaining > 0 {
                let mut chunk = vec![0; remaining.min(64 * 1024) as usize];
                let read = reader.read(&mut chunk)?;
                if read == 0 {
                    return Err(io::Error::other("short media stream"));
                }
                // Check after reading, so a stalled upstream cannot release a
                // chunk using authorization from before the pause. The eager
                // checks above still authorize before resolving or fetching bytes.
                #[cfg(any(test, feature = "test-support"))]
                let now = stream_clock
                    .as_ref()
                    .map_or_else(Instant::now, |clock| clock());
                #[cfg(not(any(test, feature = "test-support")))]
                let now = Instant::now();
                if last_auth_check
                    .is_none_or(|last| now.duration_since(last) >= Duration::from_secs(1))
                {
                    if auth
                        .ensure_active_context(&context, chrono::Utc::now())
                        .is_err()
                    {
                        return Err(io::Error::other("media authorization ended"));
                    }
                    last_auth_check = Some(now);
                }
                chunk.truncate(read);
                remaining -= read as u64;
                if body_tx.blocking_send(Ok(chunk)).is_err() {
                    return Ok(());
                }
            }
            // A full or upstream-partial body must match its metadata exactly.
            if exact && reader.read(&mut [0u8; 1])? != 0 {
                return Err(io::Error::other("oversize media stream"));
            }
            Ok(())
        })();
        if transfer.is_err() {
            // io/transport errors may contain a capability URL; emit a fixed error.
            let _ = body_tx.blocking_send(Err(io::Error::other("media stream interrupted")));
        }
    });
    if head_rx.await != Ok(true) {
        return private(StatusCode::BAD_GATEWAY.into_response(), headers);
    }
    let stream = stream::unfold(body_rx, |mut receiver| async move {
        receiver.recv().await.map(|chunk| (chunk, receiver))
    });
    let mut response = Response::new(Body::from_stream(stream));
    *response.status_mut() = if requested.is_some() {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };
    let out = response.headers_mut();
    if delivery == Delivery::Text {
        // The upload sniffer and local file resolver prove Markdown and plain
        // text are UTF-8; a chapter file is read by Commander as text only.
        out.insert(
            "content-type",
            HeaderValue::from_static("text/plain; charset=utf-8"),
        );
        out.insert("content-disposition", HeaderValue::from_static("inline"));
    } else {
        out.insert(
            "content-type",
            HeaderValue::from_str(&mime).expect("validated media MIME"),
        );
        if delivery == Delivery::Attachment {
            out.insert("content-disposition", attachment(&record_name));
        }
    }
    out.insert(
        "content-length",
        HeaderValue::from_str(&count.to_string()).unwrap(),
    );
    out.insert("accept-ranges", HeaderValue::from_static("bytes"));
    out.insert(
        "access-control-expose-headers",
        HeaderValue::from_static("Content-Type, Content-Length, Content-Range, Accept-Ranges, Content-Disposition"),
    );
    if requested.is_some() {
        out.insert(
            "content-range",
            HeaderValue::from_str(&format!("bytes {start}-{end}/{size}")).unwrap(),
        );
    }
    if delivery != Delivery::Inline {
        response
            .extensions_mut()
            .insert(AdditionalContentSecurityPolicy(HeaderValue::from_static(
                "default-src 'none'; sandbox",
            )));
    }
    cached(response, headers, cache)
}
