//! Guide transport: clients name a registered project key and the host picks
//! the checkout. Guide rules, redaction and validation live in `cas_project::guide`.
use super::*;
use axum::body::Bytes;
use cas_core::env_overlay::HookEnvironment;
use cas_project::guide::{Caller, Entry, Guide, GuideError, OnboardMode, OnboardStatus, ProjectScope, parse_project, registered_root};
use cas_project::store::registered_projects::keyed_projects;

const SAVE_ENDPOINT: &str = "/v1/guide/save";

#[derive(Debug)]
enum Refusal {
    Guide(GuideError),
    Unavailable,
}

impl From<GuideError> for Refusal {
    fn from(error: GuideError) -> Self {
        Self::Guide(error)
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

pub(super) async fn show<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Query(query): Query<KeyQuery>,
    headers: HeaderMap,
) -> Response {
    read(&state, &headers, "/v1/guide/project", move || {
        Ok(Guide::configured()?.read(&query.key)?)
    })
    .await
}

pub(super) async fn preview<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Query(query): Query<KeyQuery>,
    headers: HeaderMap,
) -> Response {
    read(&state, &headers, "/v1/guide/preview", move || {
        Ok(Guide::configured()?.preview(&registered_root(&query.key)?)?)
    })
    .await
}

// Keep the local save wire format separate from explicit sharing consent.
// A missing or empty update revision must never turn an update into a create.
#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum SaveRequest {
    Local {
        project_key: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        base_revision: Option<String>,
        project: serde_json::Value,
    },
    Onboard {
        project_key: String,
        action: Action,
        project: Option<serde_json::Value>,
        evidence: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Preview,
    CreateAndSync,
    UpdateAndSync { revision: String },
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
        return with_cors(launch_error(StatusCode::BAD_REQUEST, "invalid_request", "Send a Guide preview, local save or explicit sync request."), &headers);
    };
    let _lock = state.operations.lock().await;
    let result = tokio::task::spawn_blocking(move || {
        let (key, action) = match &request {
            SaveRequest::Local { project_key, .. } => (project_key, "guide:save"),
            SaveRequest::Onboard { project_key, action: Action::Preview, .. } => (project_key, "guide:preview"),
            SaveRequest::Onboard { project_key, .. } => (project_key, "guide:sync"),
        };
        let root = registered_root(key)?;
        let audit = |outcome| {
            auth.audit_operation(&context, outcome, action, Scope::FactoryOperate, "", Some(key.clone()), chrono::Utc::now())
        };
        auth.ensure_active_context(&context, chrono::Utc::now())?;
        audit("requested")?;
        let saved = (|| {
            let guide = Guide::configured()?;
            match &request {
                SaveRequest::Local { base_revision, project, .. } => {
                    let edit = parse_project(&project.to_string())?;
                    let entry = guide.save(&root, base_revision.as_deref(), &edit)?;
                    Ok((serde_json::json!(entry), true))
                }
                SaveRequest::Onboard { action, project, evidence, .. } => {
                    let edit = project.as_ref().map(|value| parse_project(&value.to_string())).transpose()?;
                    let mode = match (action, edit.as_ref(), evidence.as_deref().filter(|v| !v.trim().is_empty())) {
                        (Action::Preview, _, _) => OnboardMode::Preview,
                        (Action::CreateAndSync, Some(_), Some(evidence)) => OnboardMode::Apply { revision: None, sync: true, evidence },
                        (Action::UpdateAndSync { revision }, Some(_), Some(evidence)) if !revision.trim().is_empty() => {
                            OnboardMode::Apply { revision: Some(revision), sync: true, evidence }
                        }
                        _ => return Err(GuideError::Conflict { reason: "sync needs the reviewed project and checkout evidence, and updates need a revision" }),
                    };
                    // `authorize` proved an operator's paired device, so the caller is a person. A hub
                    // restarted from an agent's pane inherits that agent's identity, which is not the caller's.
                    let _person = std::sync::Arc::new(HookEnvironment::new().without_prefix("CAS_AGENT_")).scope();
                    let plan = guide.onboard(&Caller::default(), &root, edit.as_ref(), mode)?;
                    let allowed = matches!(action, Action::Preview) || plan.status == OnboardStatus::Synced;
                    Ok((serde_json::json!(plan), allowed))
                }
            }
        })();
        audit(if matches!(saved, Ok((_, true))) { "allowed" } else { "failed" })?;
        Ok(saved?.0)
    })
    .await;
    with_cors(respond(result), &headers)
}
