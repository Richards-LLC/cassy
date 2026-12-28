//! Guide transport: clients name a registered project key and the host picks
//! the checkout. Guide rules, redaction and validation live in `cas_project::guide`.
use super::*;
use axum::body::Bytes;
use cas_project::guide::{Entry, Guide, GuideError, ProjectScope, parse_project};
use cas_project::store::registered_projects::{KeyRefusal, KeyedProject, keyed_projects, resolve_project};

const SAVE_ENDPOINT: &str = "/v1/guide/save";

#[derive(Debug)]
enum Refusal {
    Guide(GuideError),
    Key(KeyRefusal),
    Unavailable,
}

impl From<GuideError> for Refusal {
    fn from(error: GuideError) -> Self {
        Self::Guide(error)
    }
}

impl From<KeyRefusal> for Refusal {
    fn from(refusal: KeyRefusal) -> Self {
        Self::Key(refusal)
    }
}

impl From<anyhow::Error> for Refusal {
    fn from(error: anyhow::Error) -> Self {
        tracing::warn!(%error, "Guide request could not complete");
        Self::Unavailable
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let error = match self {
            Self::Guide(error) => error,
            Self::Key(refusal) => {
                let (status, code) = match refusal {
                    KeyRefusal::Unknown => (StatusCode::NOT_FOUND, "unknown_project"),
                    KeyRefusal::Conflict => (StatusCode::CONFLICT, "conflict"),
                };
                return launch_error(status, code, &refusal.to_string());
            }
            Self::Unavailable => return launch_error(StatusCode::SERVICE_UNAVAILABLE, "io", "The Guide request could not complete. Reload before trying again."),
        };
        let status = match &error {
            GuideError::UnknownProject => StatusCode::NOT_FOUND,
            GuideError::Conflict { .. } | GuideError::Stale => StatusCode::CONFLICT,
            GuideError::Secret { .. } | GuideError::Invalid { .. } | GuideError::UntrustedRoot { .. } => StatusCode::UNPROCESSABLE_ENTITY,
            GuideError::NotConfigured | GuideError::Unsafe { .. } | GuideError::Io { .. } | GuideError::Malformed { .. } => StatusCode::SERVICE_UNAVAILABLE,
        };
        let mut body = serde_json::to_value(&error).unwrap_or_default();
        body["error"] = body["kind"].take();
        body["detail"] = error.to_string().into();
        if let Some(body) = body.as_object_mut() {
            body.remove("kind");
        }
        (status, Json(body)).into_response()
    }
}

fn registered(key: &str) -> Result<KeyedProject, Refusal> {
    Ok(resolve_project(&keyed_projects()?, key)?.clone())
}

async fn read<R: SessionReadModel, T: Serialize + Send + 'static>(
    state: &HubState<R>,
    headers: &HeaderMap,
    endpoint: &str,
    work: impl FnOnce() -> Result<T, Refusal> + Send + 'static,
) -> Response {
    if let Err(error) = authorize(state, HubAction::MachineRead, Scope::MachineRead, headers, "GET", endpoint) {
        return with_cors(unauthorized_for(&error), headers);
    }
    with_cors(respond(tokio::task::spawn_blocking(work).await), headers)
}

fn respond<T: Serialize>(result: Result<Result<T, Refusal>, tokio::task::JoinError>) -> Response {
    match result {
        Ok(Ok(body)) => Json(body).into_response(),
        Ok(Err(refusal)) => refusal.into_response(),
        Err(error) => Refusal::from(anyhow::Error::from(error)).into_response(),
    }
}

#[derive(Deserialize)]
pub(super) struct ListQuery {
    scope: Option<ProjectScope>,
}

#[derive(Serialize)]
struct Importable {
    project_key: String,
    name: String,
    /// The unlinked Guide entry for the same repository.
    slug: Option<String>,
}

#[derive(Serialize)]
struct Directory {
    projects: Vec<Entry>,
    importable: Vec<Importable>,
}

pub(super) async fn list<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Query(query): Query<ListQuery>,
    headers: HeaderMap,
) -> Response {
    read(&state, &headers, "/v1/guide/projects", move || {
        let mut projects = Guide::configured()?.list(None)?;
        let importable = keyed_projects()?
            .into_iter()
            .filter(|project| {
                !project.ambiguous
                    && !projects.iter().any(|entry| {
                        let id = entry.project.cassy_project_id.as_deref();
                        id == Some(&project.key) || (id.is_some() && id == project.remote.as_deref())
                    })
            })
            .map(|project| Importable {
                slug: projects
                    .iter()
                    .filter(|entry| entry.project.cassy_project_id.is_none())
                    .find(|entry| {
                        let repo = entry.project.repo.as_ref().map(|repo| format!("github.com/{}", repo.to_lowercase()));
                        repo.is_some() && repo == project.remote
                    })
                    .map(|entry| entry.project.slug.clone()),
                project_key: project.key,
                name: project.name,
            })
            .collect();
        if query.scope.is_some() {
            projects.retain(|entry| entry.project.scope == query.scope);
        }
        Ok(Directory { projects, importable })
    })
    .await
}

#[derive(Deserialize)]
pub(super) struct KeyQuery {
    key: String,
}

/// A linked project with a checkout here is read through `preview`, which
/// carries current drift; any other entry is registry-only.
pub(super) async fn show<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Query(query): Query<KeyQuery>,
    headers: HeaderMap,
) -> Response {
    read(&state, &headers, "/v1/guide/project", move || {
        let guide = Guide::configured()?;
        let entry = guide.show(&query.key)?;
        let Some(key) = entry.project.cassy_project_id.as_deref() else { return Ok(entry) };
        match registered(key) {
            Ok(project) => Ok(guide.preview(&project.root)?),
            Err(Refusal::Key(KeyRefusal::Unknown)) => Ok(entry),
            Err(refusal) => Err(refusal),
        }
    })
    .await
}

pub(super) async fn preview<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Query(query): Query<KeyQuery>,
    headers: HeaderMap,
) -> Response {
    read(&state, &headers, "/v1/guide/preview", move || {
        Ok(Guide::configured()?.preview(&registered(&query.key)?.root)?)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveRequest {
    project_key: String,
    base_revision: Option<String>,
    project: serde_json::Value,
}

pub(super) async fn save<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let context = match authorize(&state, HubAction::Mutation, Scope::FactoryOperate, &headers, "POST", SAVE_ENDPOINT) {
        Ok(Some(context)) => context,
        Ok(None) => return with_cors(unauthorized(), &headers),
        Err(error) if error.is::<ScopeDenied>() => return with_cors(
            (StatusCode::FORBIDDEN, Json(serde_json::json!({"error":"scope_denied","required_scope":"factory:operate"}))).into_response(),
            &headers,
        ),
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    let Some(auth) = state.auth.clone() else {
        return with_cors(unauthorized(), &headers);
    };
    // Serde's error text can quote the input, so it never reaches the client.
    let Ok(request) = serde_json::from_slice::<SaveRequest>(&body) else {
        return with_cors(launch_error(StatusCode::BAD_REQUEST, "invalid_request", "Send project_key, base_revision and project."), &headers);
    };
    let _lock = state.operations.lock().await;
    let result = tokio::task::spawn_blocking(move || {
        let target = registered(&request.project_key)?;
        let audit = |outcome| {
            auth.audit_operation(&context, outcome, "guide:save", Scope::FactoryOperate, "", Some(target.key.clone()), chrono::Utc::now())
        };
        auth.ensure_active_context(&context, chrono::Utc::now())?;
        audit("requested")?;
        let saved = parse_project(&request.project.to_string()).and_then(|project| {
            Guide::configured()?.save(&target.root, request.base_revision.as_deref(), &project)
        });
        audit(if saved.is_ok() { "allowed" } else { "failed" })?;
        Ok(saved?)
    })
    .await;
    with_cors(respond(result), &headers)
}
