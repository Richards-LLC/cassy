//! Hitchhiker's Guide directory operations shared by `cas guide` and the
//! `guide` tool, so both return the same JSON.

use std::path::{Path, PathBuf};

use cas_project::guide::{Entry, Guide, GuideError, Issue, Scope, parse_project};
use cas_project::store::registered_projects::{KeyRefusal, keyed_projects, resolve_project};
use serde_json::{Value, json};

use crate::tools::service::imports::*;

pub fn list(scope: Option<&str>) -> Result<Value, GuideError> {
    let scope = scope
        .map(|scope| serde_json::from_value::<Scope>(json!(scope)))
        .transpose()
        .map_err(|_| invalid("scope", "must be internal or client"))?;
    Ok(json!({"entries": Guide::configured()?.list(scope)?}))
}

/// A project registered on this machine is read through its checkout, which adds drift.
pub fn show(id: &str) -> Result<Value, GuideError> {
    let guide = Guide::configured()?;
    let saved = match guide.show(id) {
        Err(GuideError::UnknownProject) => None,
        saved => Some(saved?),
    };
    let key = saved.as_ref().and_then(|entry| entry.project.cassy_project_id.as_deref()).unwrap_or(id);
    let entry = match (registered_root(key), saved) {
        (Ok(root), _) => guide.preview(&root)?,
        (Err(_), Some(saved)) => saved,
        (Err(refusal), None) => return Err(refusal),
    };
    if entry.revision.is_none() {
        return Err(GuideError::UnknownProject);
    }
    Ok(json!(entry))
}

/// `current` answers when no registered project key is given.
pub fn preview(project: Option<&str>, current: &Path) -> Result<Value, GuideError> {
    let root = project.map_or_else(|| Ok(current.to_path_buf()), registered_root)?;
    Ok(json!(Guide::configured()?.preview(&root)?))
}

/// `document` is what show or preview returned, edited.
pub fn save(project: Option<&str>, document: &Value) -> Result<Value, GuideError> {
    let body = document
        .get("project")
        .filter(|body| body.is_object())
        .ok_or_else(|| invalid("entry", "must be the JSON object that show or preview returned"))?;
    let revision = match document.get("revision") {
        Some(Value::String(revision)) => Some(revision.as_str()),
        Some(Value::Null) => None,
        _ => return Err(invalid("revision", "must be the revision that show or preview returned")),
    };
    let key = project
        .or_else(|| body["cassy_project_id"].as_str())
        .ok_or_else(|| invalid("project", "name the registered Cassy project this entry belongs to"))?;
    let saved: Entry =
        Guide::configured()?.save(&registered_root(key)?, revision, &parse_project(&body.to_string())?)?;
    Ok(json!(saved))
}

fn registered_root(id: &str) -> Result<PathBuf, GuideError> {
    let projects = keyed_projects()
        .map_err(|_| GuideError::Io { reason: "the registered project list could not be read".into() })?;
    match resolve_project(&projects, id) {
        Ok(project) => Ok(project.root.clone()),
        Err(KeyRefusal::Unknown) => Err(GuideError::UnknownProject),
        Err(KeyRefusal::Conflict) => {
            Err(GuideError::Conflict { reason: "more than one project on this machine matches this ID".into() })
        }
    }
}

fn invalid(field: &str, problem: &'static str) -> GuideError {
    GuideError::Invalid { issues: vec![Issue { field: field.into(), problem: problem.into() }] }
}

/// A refusal is a tool error whose structured content carries its `kind`.
async fn answered(
    work: impl FnOnce() -> Result<Value, GuideError> + Send + 'static,
) -> Result<CallToolResult, McpError> {
    let outcome = tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| CasService::error(ErrorCode::INTERNAL_ERROR, "the guide task failed"))?;
    let (mut result, body) = match outcome {
        Ok(value) => (CallToolResult::success(Vec::new()), value),
        Err(error) => {
            let mut body = json!(error);
            body["message"] = json!(error.to_string());
            (CallToolResult::error(Vec::new()), body)
        }
    };
    result.content = vec![ContentBlock::text(format!("{body:#}"))];
    result.structured_content = Some(body);
    Ok(result)
}

impl CasService {
    pub(super) async fn guide_list(&self, req: GuideRequest) -> Result<CallToolResult, McpError> {
        answered(move || list(req.scope.as_deref())).await
    }

    pub(super) async fn guide_show(&self, req: GuideRequest) -> Result<CallToolResult, McpError> {
        answered(move || show(&req.project.ok_or_else(|| invalid("project", "is required"))?)).await
    }

    pub(super) async fn guide_preview(&self, req: GuideRequest) -> Result<CallToolResult, McpError> {
        let current = self.inner.cas_root.parent().unwrap_or(&self.inner.cas_root).to_path_buf();
        answered(move || preview(req.project.as_deref(), &current)).await
    }

    pub(super) async fn guide_save(&self, req: GuideRequest) -> Result<CallToolResult, McpError> {
        answered(move || save(req.project.as_deref(), &req.entry.unwrap_or_default())).await
    }
}
