//! The Guide's `projects.yaml` entry, field for field, plus what Cassy returns around it.

use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use super::scan::{Finding, Scan};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// `None` until the entry is in `projects.yaml`.
    pub revision: Option<String>,
    pub state: State,
    pub project: Project,
    pub scan: Option<Scan>,
    pub scan_error: Option<String>,
    pub drift: Vec<Finding>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Linked,
    Unlinked,
    New,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub slug: String,
    pub name: String,
    pub repo: Option<String>,
    pub classification: Classification,
    pub classification_reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<ProjectScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cassy_project_id: Option<String>,
    pub primary_owner: String,
    pub backup_owner: String,
    pub slack_channel: Option<String>,
    pub vaults: Vaults,
    pub service_account: String,
    pub env_files: Vec<String>,
    pub docs: Vec<DocLink>,
    pub rehearsal_status: RehearsalStatus,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub strings: Vec<ProjectString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci_deploy: Option<CiDeploy>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub procedures: Vec<Procedure>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectScope {
    Internal,
    Client,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectString {
    pub key: String,
    pub label: String,
    pub value: String,
    pub kind: StringKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StringKind {
    Url,
    Repo,
    Identifier,
    Note,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiDeploy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workflows: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<DeployTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_audited: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeployTarget {
    pub platform: DeployPlatform,
    pub environment: String,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(default)]
    pub verified: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeployPlatform {
    Web,
    Api,
    MobileIos,
    MobileAndroid,
    Desktop,
    Worker,
    Infra,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Procedure {
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<String>,
    #[serde(default)]
    pub verified: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Classification {
    Assigned,
    Candidate,
    SharedDependency,
    OutOfScope,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Vaults {
    pub dev: String,
    pub prod: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocLink {
    pub title: String,
    pub url: String,
    pub link_status: LinkStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkStatus {
    Verified,
    Broken,
    Unverified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RehearsalStatus {
    Verified,
    Unverified,
}

/// Every message and field is safe to show: positions and fixed text, never input or host paths.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GuideError {
    #[error("no Guide checkout is configured; run `cas guide setup <checkout>` or set CAS_GUIDE_DIR")]
    NotConfigured,
    #[error("the Guide checkout cannot be used: {reason}")]
    Unsafe { reason: &'static str },
    #[error("the Guide registry {reason}")]
    Io { reason: &'static str },
    #[error("projects.yaml has {} problem(s) and was left unchanged", .issues.len())]
    Malformed { issues: Vec<Issue> },
    #[error("the project root is not trusted: {reason}")]
    UntrustedRoot { reason: &'static str },
    #[error("no Guide entry matches that project")]
    UnknownProject,
    #[error("the edit conflicts with the registry: {reason}")]
    Conflict { reason: &'static str },
    #[error("the entry changed since it was read; reload it and apply the edit again")]
    Stale,
    #[error("{field} looks like it contains a secret; keep it in 1Password")]
    Secret { field: String },
    #[error("the edit has {} problem(s) and nothing was written", .issues.len())]
    Invalid { issues: Vec<Issue> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Issue {
    pub field: String,
    pub problem: &'static str,
}

impl GuideError {
    pub(super) fn invalid(field: impl Into<String>, problem: &'static str) -> Self {
        Self::Invalid { issues: vec![Issue { field: field.into(), problem }] }
    }
}

/// Reads a whole entry sent by a client without repeating any of its text in the error.
pub fn parse_project(json: &str) -> Result<Project, GuideError> {
    strict(serde_json::from_str(json).map_err(|_| GuideError::invalid("project", "is not valid JSON"))?)
}

impl Project {
    /// Applies a JSON merge patch; `null` clears an optional field.
    pub fn patched(&self, patch_json: &str) -> Result<Project, GuideError> {
        let patch = serde_json::from_str(patch_json).map_err(|_| GuideError::invalid("project", "is not valid JSON"))?;
        let mut merged = serde_json::json!(self);
        merge(&mut merged, patch);
        strict(merged)
    }
}

fn merge(target: &mut Json, patch: Json) {
    match (target, patch) {
        (Json::Object(target), Json::Object(patch)) => {
            for (key, value) in patch {
                merge(target.entry(key).or_insert(Json::Null), value);
            }
        }
        (target, patch) => *target = patch,
    }
}

fn strict(input: Json) -> Result<Project, GuideError> {
    let project: Project =
        serde_json::from_value(input.clone()).map_err(|_| GuideError::invalid("project", "does not have the shape of a Guide entry"))?;
    match unknown(&input, &serde_json::json!(project), "") {
        Some(holder) if holder.is_empty() => Err(GuideError::invalid("project", "has a field the Guide entry does not define")),
        Some(holder) => Err(GuideError::invalid(holder, "has a field the Guide entry does not define")),
        None => Ok(project),
    }
}

/// Names the holder of an unrecognized field. The Guide omits empty optional fields, so only one that carries something counts.
fn unknown(input: &Json, known: &Json, path: &str) -> Option<String> {
    match (input, known) {
        (Json::Object(input), Json::Object(known)) => input.iter().find_map(|(key, value)| match known.get(key) {
            Some(known) if path.is_empty() => unknown(value, known, key),
            Some(known) => unknown(value, known, &format!("{path}.{key}")),
            None => carries_data(value).then(|| path.to_owned()),
        }),
        (Json::Array(input), Json::Array(known)) => {
            input.iter().zip(known).enumerate().find_map(|(i, (input, known))| unknown(input, known, &format!("{path}[{i}]")))
        }
        _ => None,
    }
}

fn carries_data(value: &Json) -> bool {
    match value {
        Json::Null => false,
        Json::String(text) => !text.is_empty(),
        Json::Array(items) => !items.is_empty(),
        _ => true,
    }
}
