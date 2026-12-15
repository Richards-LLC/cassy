use super::*;
use crate::theme::capture::Viewport;
use crate::theme::library::ThemeLibrary;
use crate::theme::ops::Themes;
use crate::theme::show::{ShowStore, list_saved, play_saved};
use crate::theme::store::{Author, Intent, RevertTo, ThemeChoice, ThemeState, ThemeStore};
use crate::theme::{Refusal, RefusalCode, Role, Scheme, solve};
use super::super::visual_pages::{PageContentSecurityPolicy, scene_csp, scene_wrapper_csp};
use base64::Engine as _;
use serde_json::json;

/// A manual change from Commander: exactly one field.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ThemeWrite {
    /// Apply a built-in colourway.
    colourway: Option<String>,
    /// Re-apply a history entry.
    history_id: Option<String>,
    /// Let supervisors theme Commander to their mood.
    mood_themes: Option<bool>,
    /// `true`: hand the theme back to supervisors.
    hand_back: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ThemeRevert {
    #[serde(default)]
    to: RevertTo,
}

fn store<R: SessionReadModel>(
    state: &HubState<R>,
    action: HubAction,
    method: &str,
    uri: &str,
    headers: &HeaderMap,
) -> Result<ThemeStore, Response> {
    if let Err(error) = authorize(state, action, Scope::MachineRead, headers, method, uri) {
        return Err(with_cors(unauthorized_for(&error), headers));
    }
    let Some(auth) = &state.auth else {
        return Err(with_cors(StatusCode::SERVICE_UNAVAILABLE.into_response(), headers));
    };
    Ok(ThemeStore::new(auth.root()))
}

fn written<R: SessionReadModel>(
    state: &HubState<R>,
    result: Result<ThemeState, Refusal>,
    headers: &HeaderMap,
) -> Response {
    let response = match result {
        Ok(theme) => {
            state.events.theme_changed(theme.revision, theme.set_at);
            Json(theme).into_response()
        }
        Err(refusal) => refused(refusal),
    };
    with_cors(response, headers)
}

fn refused(refusal: Refusal) -> Response {
    let status = match refusal.code {
        RefusalCode::HubStateUnwritable => StatusCode::INTERNAL_SERVER_ERROR,
        RefusalCode::LibraryNotFound => StatusCode::NOT_FOUND,
        RefusalCode::LibraryNameTaken => StatusCode::CONFLICT,
        RefusalCode::ShowRateLimited => StatusCode::TOO_MANY_REQUESTS,
        _ => StatusCode::UNPROCESSABLE_ENTITY,
    };
    if status == StatusCode::TOO_MANY_REQUESTS && let Some(retry_at) = refusal.retry_at {
        #[derive(Serialize)]
        struct ShowRateLimit {
            #[serde(flatten)]
            refusal: Refusal,
            retry_after_ms: i64,
        }

        let retry_after_ms = (retry_at - chrono::Utc::now()).num_milliseconds().max(0);
        return (status, Json(ShowRateLimit { refusal, retry_after_ms })).into_response();
    }
    (status, Json(refusal)).into_response()
}

const LIBRARY: &str = "/v1/theme/library";
const SWATCH_ROLES: [Role; 5] = [Role::Canvas, Role::Surface, Role::Ink, Role::Action, Role::Link];

pub(super) async fn library<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = store(&state, HubAction::MachineRead, "GET", LIBRARY, &headers) {
        return response;
    }
    let result = tokio::task::spawn_blocking(|| {
        let library = Arc::new(ThemeLibrary::for_user()?);
        let mut entries = library.list()?;
        entries.sort_by_key(|entry| !entry.name.eq_ignore_ascii_case("Rose after hours"));
        Ok::<_, Refusal>((library, entries))
    }).await;
    let (library, entries) = match result {
        Ok(Ok(catalog)) => catalog,
        Ok(Err(error)) => return with_cors(refused(error), &headers),
        Err(error) => return with_cors(internal_error(error.into()), &headers),
    };
    let themes: Vec<_> = stream::iter(entries).map(|entry| {
        let library = Arc::clone(&library);
        tokio::task::spawn_blocking(move || {
            let palette = library.get(&entry.name).ok().and_then(|entry| solve(&entry.content.spec).ok()).map(|solved| {
                let colours = |roles: &std::collections::BTreeMap<Role, String>| SWATCH_ROLES.map(|role| roles[&role].clone());
                json!({"light": colours(&solved.theme.light), "dark": colours(&solved.theme.dark)})
            });
            json!({"name": entry.name, "description": entry.description, "palette": palette})
        })
    }).buffered(4).collect().await;
    match themes.into_iter().collect::<Result<Vec<_>, _>>() {
        Ok(themes) => with_cors(Json(json!({"themes": themes})).into_response(), &headers),
        Err(error) => with_cors(internal_error(error.into()), &headers),
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum LibraryChoice {
    Preview { name: String, viewport: Viewport, scheme: Scheme },
    Apply { name: String, preview_id: String },
    Rename { name: String, new_name: String },
    Delete { name: String },
}

pub(super) async fn library_choice<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
    Json(choice): Json<LibraryChoice>,
) -> Response {
    let store = match store(&state, HubAction::Mutation, "POST", LIBRARY, &headers) {
        Ok(store) => store,
        Err(response) => return response,
    };
    let result = tokio::task::spawn_blocking(move || -> Result<_, Refusal> {
        let library = ThemeLibrary::for_user()?;
        let themes = Themes::new(store.dir().parent().expect("theme directory has a hub root"));
        let now = chrono::Utc::now();
        match choice {
            LibraryChoice::Preview { name, viewport, scheme } => {
                let preview = themes.preview_library(&library, library.get(&name)?.content, now)?;
                let image = preview.captures.as_ref().ok().into_iter().flatten()
                    .find(|capture| capture.viewport == viewport && capture.scheme == scheme)
                    .and_then(|capture| std::fs::read(&capture.path).ok())
                    .map(|bytes| base64::engine::general_purpose::STANDARD.encode(bytes));
                let can_apply = image.is_some() || !preview.theme.paints_freely();
                Ok((json!({"preview_id": preview.preview_id, "image": image, "can_apply": can_apply, "captures_unavailable": preview.captures.as_ref().err()}), None))
            }
            LibraryChoice::Apply { name, preview_id } => {
                let entry = library.get(&name)?;
                themes.set_from_library(Author::operator(), entry.content, Some(entry.metadata.id), preview_id, Some("requested".into()), now)?;
                let theme = store.read().map_err(|error| Refusal::new(RefusalCode::HubStateUnwritable, error.to_string()))?;
                let announcement = (theme.revision, theme.set_at);
                Ok((json!(theme), Some(announcement)))
            }
            LibraryChoice::Rename { name, new_name } => {
                let renamed = themes.rename_library(&library, &name, &new_name)?;
                let announcement = renamed.state.as_ref().map(|theme| (theme.revision, theme.set_at));
                Ok((json!(renamed), announcement))
            }
            LibraryChoice::Delete { name } => {
                let deleted = themes.delete_library(&library, &name)?;
                let announcement = deleted.state.as_ref().map(|theme| (theme.revision, theme.set_at));
                Ok((json!(deleted), announcement))
            }
        }
    }).await;
    let response = match result {
        Ok(Ok((body, announcement))) => {
            if let Some((revision, set_at)) = announcement {
                state.events.theme_changed(revision, set_at);
            }
            Json(body).into_response()
        }
        Ok(Err(error)) => refused(error),
        Err(error) => internal_error(error.into()),
    };
    with_cors(response, &headers)
}

const SHOWS: &str = "/v1/theme/shows";

pub(super) async fn shows<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = store(&state, HubAction::MachineRead, "GET", SHOWS, &headers) {
        return response;
    }
    let response = match tokio::task::spawn_blocking(|| list_saved(None)).await {
        Ok(catalog) => Json(catalog).into_response(),
        Err(error) => internal_error(error.into()),
    };
    with_cors(response, &headers)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PlayShow {
    name: String,
}

pub(super) async fn play_show<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
    Json(request): Json<PlayShow>,
) -> Response {
    let store = match store(&state, HubAction::Mutation, "POST", SHOWS, &headers) {
        Ok(store) => store,
        Err(response) => return response,
    };
    let result = tokio::task::spawn_blocking(move || {
        let themes = Themes::new(store.dir().parent().expect("theme directory has a hub root"));
        play_saved(&themes, None, Author::operator(), &request.name)
    }).await;
    let response = match result {
        Ok(Ok(show)) => Json(show).into_response(),
        Ok(Err(refusal)) => refused(refusal),
        Err(error) => internal_error(error.into()),
    };
    with_cors(response, &headers)
}

pub(super) async fn read<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
) -> Response {
    let store = match store(&state, HubAction::MachineRead, "GET", "/v1/theme", &headers) {
        Ok(store) => store,
        Err(response) => return response,
    };
    match store.read() {
        Ok(theme) => with_cors(Json(theme).into_response(), &headers),
        Err(error) => internal_error(error),
    }
}

pub(super) async fn image<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let store = match store(&state, HubAction::MachineRead, "GET", &format!("/v1/theme/image/{id}"), &headers) {
        Ok(store) => store,
        Err(response) => return response,
    };
    let named = id.len() == 16 && id.bytes().all(|byte| byte.is_ascii_hexdigit());
    let kept = named.then(|| std::fs::read(store.dir().join("images").join(&id)).ok()).flatten();
    let Some((bytes, media_type)) = kept.and_then(|bytes| crate::theme::css::still_image(&bytes).ok().map(|media_type| (bytes, media_type))) else {
        return with_cors(generic_not_found(), &headers);
    };
    let mut response = with_cors(bytes.into_response(), &headers);
    response.headers_mut().insert("content-type", HeaderValue::from_static(media_type));
    response.headers_mut().insert("cache-control", HeaderValue::from_static("private, max-age=31536000, immutable"));
    response
}

/// Mint a ticket for the scene of theme `id`, which Commander puts in an
/// iframe: a frame can't send DPoP, so the ticket in the path is the
/// capability, bound to the minting device and its Commander origin.
pub(super) async fn scene_ticket<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let uri = format!("/v1/theme/scene/{id}");
    let context = match authorize(&state, HubAction::MachineRead, Scope::MachineRead, &headers, "POST", &uri) {
        Ok(Some(context)) => context,
        // A scene needs a paired device's live context to recheck per fetch.
        Ok(None) => return with_cors(unauthorized(), &headers),
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    let Some(auth) = &state.auth else {
        return with_cors(StatusCode::SERVICE_UNAVAILABLE.into_response(), &headers);
    };
    if ThemeStore::new(auth.root()).scene(&id).is_none() {
        return with_cors(generic_not_found(), &headers);
    }
    let (ticket, expires) = state.scenes.issue("scene", &id, &context, Instant::now());
    let expires_at = chrono::Utc::now() + chrono::Duration::from_std(expires.saturating_duration_since(Instant::now())).unwrap_or_default();
    let mut response = with_cors(
        Json(serde_json::json!({"url": format!("/v1/scenes/{ticket}/{id}/wrapper"), "expires_at": expires_at.to_rfc3339()})).into_response(),
        &headers,
    );
    response.headers_mut().insert("cache-control", HeaderValue::from_static("no-store"));
    response
}

/// A theme's scene, under the visual-reply sandbox with script allowed
/// ([`scene_csp`]), framed only by the
/// minting device's Commander origin and the trusted hub wrapper. The device is rechecked on
/// every fetch, so revoking it closes the scene.
pub(super) async fn scene<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path((ticket, id)): Path<(String, String)>,
) -> Response {
    scene_document(&state, &ticket, &id, false)
}

pub(super) async fn scene_wrapper<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Path((ticket, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    // frame-ancestors applies only to embedding, not top-level navigation.
    if headers.get("sec-fetch-dest").and_then(|value| value.to_str().ok()) != Some("iframe") {
        return generic_not_found();
    }
    scene_document(&state, &ticket, &id, true)
}

fn scene_document<R: SessionReadModel>(state: &HubState<R>, ticket: &str, id: &str, wrapper: bool) -> Response {
    let Some(held) = state.scenes.resolve(&ticket, Instant::now()).filter(|held| held.page == id) else {
        return generic_not_found();
    };
    let Some(auth) = &state.auth else {
        return generic_not_found();
    };
    if !held.context.has(Scope::MachineRead) || auth.ensure_active_context(&held.context, chrono::Utc::now()).is_err() {
        return generic_not_found();
    }
    let policy = if wrapper {
        scene_wrapper_csp(&held.context.controller_origin)
    } else {
        scene_csp(&format!("{} 'self'", held.context.controller_origin))
    };
    let Ok(policy) = HeaderValue::from_str(&policy) else {
        return generic_not_found();
    };
    let Some(html) = ThemeStore::new(auth.root()).scene(&id) else {
        return generic_not_found();
    };
    let mut response = if wrapper { super::super::visual_pages::scene_wrapper() } else { html }.into_response();
    let headers = response.headers_mut();
    headers.insert("content-type", HeaderValue::from_static("text/html; charset=utf-8"));
    headers.insert("content-disposition", HeaderValue::from_static("inline"));
    headers.insert("cache-control", HeaderValue::from_static("no-store"));
    response.extensions_mut().insert(PageContentSecurityPolicy(policy));
    response
}

pub(super) async fn write<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
    Json(request): Json<ThemeWrite>,
) -> Response {
    let store = match store(&state, HubAction::Mutation, "PUT", "/v1/theme", &headers) {
        Ok(store) => store,
        Err(response) => return response,
    };
    let now = chrono::Utc::now();
    let result = match request {
        ThemeWrite { colourway: Some(key), history_id: None, mood_themes: None, hand_back: None } => {
            store.set(ThemeChoice::Colourway(key), Author::operator(), Intent::Manual, now)
        }
        ThemeWrite { colourway: None, history_id: Some(id), mood_themes: None, hand_back: None } => {
            store.set_from_history(&id, Author::operator(), Intent::Manual, now)
        }
        ThemeWrite { colourway: None, history_id: None, mood_themes: Some(enabled), hand_back: None } => {
            store.set_mood_themes(enabled)
        }
        ThemeWrite { colourway: None, history_id: None, mood_themes: None, hand_back: Some(true) } => store.hand_back(),
        _ => Err(Refusal::new(
            RefusalCode::OutOfBounds,
            "send exactly one of colourway, history_id, mood_themes or hand_back: true",
        )),
    };
    written(&state, result, &headers)
}

pub(super) async fn revert<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
    Json(request): Json<ThemeRevert>,
) -> Response {
    let store = match store(&state, HubAction::Mutation, "POST", "/v1/theme/revert", &headers) {
        Ok(store) => store,
        Err(response) => return response,
    };
    written(&state, store.revert(request.to, Author::operator(), chrono::Utc::now()), &headers)
}

/// Announces theme writes and fired shows made outside this process, such as
/// an agent's `theme set` or `theme celebrate`, by watching `<hub_root>/theme/`.
/// Keep the watcher alive for as long as the hub serves.
pub fn watch_theme(hub_root: &std::path::Path, events: MachineEventBus) -> anyhow::Result<notify::RecommendedWatcher> {
    use notify::Watcher;
    let store = ThemeStore::new(hub_root);
    std::fs::create_dir_all(store.dir())?;
    let dir = store.dir().to_path_buf();
    let shows = ShowStore::new(&dir);
    let revision = if cfg!(target_os = "linux") {
        store.read().map_or(0, |theme| theme.revision)
    } else {
        0
    };
    let seq = shows.read().map_or(0, |log| log.seq);
    events.skip_theme_and_shows_through(revision, seq);
    let mut watcher = notify::recommended_watcher(move |event| {
        announce_theme_write(event, &store, &shows, &events);
    })?;
    watcher.watch(&dir, notify::RecursiveMode::NonRecursive)?;
    Ok(watcher)
}

fn announce_theme_write(
    event: notify::Result<notify::Event>,
    store: &ThemeStore,
    shows: &ShowStore,
    events: &MachineEventBus,
) {
    use notify::EventKind;

    let Ok(event) = event else { return };
    // On Linux, reading the stores creates more inotify open/close events.
    if cfg!(target_os = "linux")
        && !matches!(event.kind, EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_))
    {
        return;
    }
    // The bus deduplicates revisions and sequences across route writes and watcher events.
    if let Ok(theme) = store.read() {
        events.theme_changed(theme.revision, theme.set_at);
    }
    if let Ok(log) = shows.read()
        && let Some(newest) = log.fired.first()
        && let Ok(record) = serde_json::to_value(newest)
    {
        events.show_fired(newest.seq, record);
    }
}

#[cfg(all(test, target_os = "linux"))]
#[tokio::test]
async fn watcher_ignores_access_and_announces_atomic_writes_once() {
    use crate::hub::events::MachineEventKind;
    use notify::event::{AccessKind, AccessMode, ModifyKind};
    use notify::{Event, EventKind};

    let root = tempfile::tempdir().unwrap();
    let store = ThemeStore::new(root.path());
    let shows = ShowStore::new(store.dir());
    let now = chrono::Utc::now();
    let show = crate::theme::show::validate(json!({"shells": [{"shape": "heart"}]})).unwrap();
    let set_theme = |colourway: &str| {
        store
            .set(ThemeChoice::Colourway(colourway.into()), Author::operator(), Intent::Manual, now)
            .unwrap()
    };
    let fire_show = |at| shows.fire(show.clone(), Author::operator(), at).unwrap();
    set_theme("moss");
    fire_show(now - chrono::Duration::minutes(5));

    let events = MachineEventBus::new(16);
    for kind in [
        EventKind::Access(AccessKind::Open(AccessMode::Any)),
        EventKind::Access(AccessKind::Close(AccessMode::Read)),
        EventKind::Any,
        EventKind::Other,
    ] {
        announce_theme_write(Ok(Event::new(kind)), &store, &shows, &events);
    }
    assert!(events.history().is_empty(), "access to unannounced state triggered an announcement");

    let mut stream = events.subscribe();
    let _watcher = watch_theme(root.path(), events.clone()).unwrap();
    let theme = set_theme("moss");
    let show = fire_show(now);
    let mut received = Vec::new();
    for _ in 0..2 {
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), stream.recv())
            .await
            .unwrap()
            .unwrap();
        received.push((event.kind, event.payload.unwrap()));
    }
    assert!(received.contains(&(
        MachineEventKind::ThemeChanged,
        json!({"revision": theme.revision, "set_at": theme.set_at}),
    )));
    assert!(received.contains(&(MachineEventKind::ShowFired, serde_json::to_value(show).unwrap())));

    announce_theme_write(
        Ok(Event::new(EventKind::Modify(ModifyKind::Any))),
        &store,
        &shows,
        &events,
    );
    assert_eq!(events.history().len(), 2, "each revision and sequence is announced once");
}
