//! Hitchhiker's Guide directory operations shared by `cas guide` and the
//! `guide` tool, so both return the same JSON.

use std::path::Path;

use cas_project::guide::{Caller, Entry, Guide, GuideError, Issue, OnboardMode, ProjectScope, parse_project, registered_root};
use serde_json::{Value, json};

use crate::tools::service::imports::*;

pub fn list(scope: Option<&str>) -> Result<Value, GuideError> {
    let scope = scope
        .map(|scope| serde_json::from_value::<ProjectScope>(json!(scope)))
        .transpose()
        .map_err(|_| invalid("scope", "must be internal or client"))?;
    Ok(json!({"entries": Guide::configured()?.list(scope)?}))
}

pub fn show(id: &str) -> Result<Value, GuideError> {
    Ok(json!(Guide::configured()?.read(id)?))
}

pub fn preview(root: &Path) -> Result<Value, GuideError> {
    Ok(json!(Guide::configured()?.preview(root)?))
}

/// An omitted revision must never turn into permission to create.
fn read_revision(document: &Value) -> Result<Option<&str>, GuideError> {
    match document.get("revision") {
        Some(Value::String(revision)) if !revision.trim().is_empty() => Ok(Some(revision)),
        Some(Value::Null) => Ok(None),
        _ => Err(invalid("revision", "keep the revision returned by the Guide, including null for a new project")),
    }
}

/// `supervisor` is the caller's proven role. An agent without it is refused, whatever else is unknown about it.
pub fn onboard(caller: &Caller, supervisor: bool, root: &Path, plan: Option<&Value>, apply: bool, local_only: bool) -> Result<Value, GuideError> {
    if caller.agent && !supervisor {
        return Err(GuideError::Unsafe { reason: "an agent must be a registered supervisor to onboard its project; ask the supervisor to run this" });
    }
    if local_only && !apply {
        return Err(invalid("local_only", "only applies when saving an approved plan"));
    }
    let Some(plan) = plan else {
        if apply {
            return Err(invalid("plan", "preview with onboard first, then supply the approved plan"));
        }
        return Ok(json!(Guide::configured()?.onboard(caller, root, None, OnboardMode::Preview)?));
    };
    let revision = read_revision(plan)?;
    if apply && revision.is_none() && plan["entry"]["state"] != "new" {
        return Err(invalid("revision", "only a new project can use null. Preview again before applying"));
    }
    let project = parse_project(&plan["entry"]["project"].to_string())?;
    let mode = if apply {
        let evidence = plan["evidence"].as_str().filter(|s| !s.is_empty())
            .ok_or_else(|| invalid("evidence", "preview again and keep the returned evidence unchanged"))?;
        OnboardMode::Apply { revision, sync: !local_only, evidence }
    } else {
        OnboardMode::Preview
    };
    let result = Guide::configured()?.onboard(caller, root, Some(&project), mode)?;
    // Link edits need fresh findings, but must never refresh a stale registry revision.
    if !apply && (result.revision.as_deref() != revision
        || result.entry.revision.as_deref() != read_revision(&plan["entry"])?) {
        return Err(GuideError::Stale);
    }
    Ok(json!(result))
}

/// Keep the local result and recovery instructions when sharing failed.
pub fn sync_failed(value: &Value) -> bool {
    value["status"] == "sync_failed"
}

/// `document` is what show or preview returned, edited.
pub fn save(project: Option<&str>, document: &Value) -> Result<Value, GuideError> {
    let body = document
        .get("project")
        .filter(|body| body.is_object())
        .ok_or_else(|| invalid("entry", "must be the JSON object that show or preview returned"))?;
    let revision = read_revision(document)?;
    let key = project
        .or_else(|| body["cassy_project_id"].as_str())
        .ok_or_else(|| invalid("project", "name the registered Cassy project this entry belongs to"))?;
    let saved: Entry =
        Guide::configured()?.save(&registered_root(key)?, revision, &parse_project(&body.to_string())?)?;
    Ok(json!(saved))
}

fn invalid(field: &str, problem: &'static str) -> GuideError {
    GuideError::Invalid { issues: vec![Issue { field: field.into(), problem }] }
}

pub fn refusal_body(refusal: &GuideError) -> Value {
    let mut body = json!(refusal);
    body["message"] = json!(refusal.to_string());
    body
}

/// A refusal is a tool error whose structured content carries its `kind`.
async fn answered(
    work: impl FnOnce() -> Result<Value, GuideError> + Send + 'static,
) -> Result<CallToolResult, McpError> {
    let outcome = tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| CasService::error(ErrorCode::INTERNAL_ERROR, "the guide task failed"))?;
    let (mut result, body) = match outcome {
        Ok(value) if sync_failed(&value) => (CallToolResult::error(Vec::new()), value),
        Ok(value) => (CallToolResult::success(Vec::new()), value),
        Err(error) => (CallToolResult::error(Vec::new()), refusal_body(&error)),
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
        answered(move || preview(&req.project.map_or(Ok(current), |key| registered_root(&key))?)).await
    }

    pub(super) async fn guide_onboard(&self, req: GuideRequest) -> Result<CallToolResult, McpError> {
        let current = self.inner.cas_root.parent().unwrap_or(&self.inner.cas_root).to_path_buf();
        let caller = Caller { agent: true, ..Caller::from_env(Some(current.clone())) };
        let supervisor = self.server_caller().is_some_and(|agent| agent.role == crate::types::AgentRole::Supervisor);
        answered(move || {
            if req.project.is_some() || req.entry.is_some() || req.scope.is_some() {
                return Err(invalid("plan", "onboard uses the current project. Pass edits in plan.entry.project"));
            }
            onboard(&caller, supervisor, &current, req.plan.as_ref(), req.apply.unwrap_or_default(), req.local_only.unwrap_or_default())
        }).await
    }

    pub(super) async fn guide_save(&self, req: GuideRequest) -> Result<CallToolResult, McpError> {
        answered(move || save(req.project.as_deref(), &req.entry.unwrap_or_default())).await
    }
}
