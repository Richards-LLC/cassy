//! A local preview stays available even when the installed Guide cannot onboard.
use serde::{Deserialize, Serialize};

use super::*;

#[derive(Debug, Clone, Copy)]
pub enum OnboardMode<'a> {
    Preview,
    /// None is an explicit create-only request. Never infer an update revision.
    Apply { revision: Option<&'a str>, sync: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnboardStatus {
    Preview,
    Unsupported,
    AuthRequired,
    LocalOnly,
    SyncFailed,
    Synced,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultStatus {
    pub name: String,
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Onboarding {
    pub entry: Entry,
    /// Hitchhiker's opaque precondition. entry.revision is only for local Guide::save.
    pub revision: Option<String>,
    pub changed: Vec<String>,
    pub missing: Vec<String>,
    pub vaults: Vec<VaultStatus>,
    pub status: OnboardStatus,
    pub recovery: Option<String>,
}

const UNSUPPORTED: &str = "install Hitchhiker with project onboarding support and preview again";

impl Guide {
    pub fn onboard(&self, root: &Path, edit: Option<&Project>, mode: OnboardMode<'_>) -> Result<Onboarding, GuideError> {
        if Self::hub_override()?.is_some_and(|hub| hub != *self) {
            return Err(GuideError::Conflict { reason: "HITCHHIKER_HUB and the configured Guide checkout differ" });
        }
        let id = identity(root)?;
        let loaded = self.load()?;
        let index = target(&loaded.projects, &id)?;
        let mut entry = Self::observed(root, id, &loaded, index);
        if let Some(edit) = edit {
            if edit.slug != entry.project.slug || edit.cassy_project_id != entry.project.cassy_project_id || edit.repo != entry.project.repo {
                return Err(GuideError::Conflict { reason: "the slug, repository and Cassy project ID must match the preview" });
            }
            entry.project = edit.clone();
        }
        if let Some(field) = secret_field(&entry.project, is_credential) {
            return Err(GuideError::Secret { field });
        }
        if matches!(mode, OnboardMode::Apply { .. }) {
            return Err(GuideError::Unsafe { reason: UNSUPPORTED });
        }
        let before = index.map(|i| serde_json::json!(&loaded.projects[i])).unwrap_or_default();
        let after = serde_json::json!(&entry.project);
        let changed = after.as_object().into_iter().flatten().filter(|(key, value)| before.get(key) != Some(*value))
            .map(|(key, _)| key.clone()).collect();
        Ok(Onboarding {
            missing: missing(&entry.project),
            entry,
            revision: None,
            changed,
            vaults: Vec::new(),
            status: OnboardStatus::Unsupported,
            recovery: Some(UNSUPPORTED.into()),
        })
    }
}

fn missing(project: &Project) -> Vec<String> {
    let blank = |value: &str| ["", "tbd", "unknown"].contains(&value.trim().to_ascii_lowercase().as_str());
    let targets = project.ci_deploy.as_ref().map_or(&[][..], |ci| ci.targets.as_slice());
    [
        ("primary_owner", blank(&project.primary_owner)),
        ("backup_owner", blank(&project.backup_owner)),
        ("docs", project.docs.is_empty()),
        ("procedures", project.procedures.is_empty()),
        ("infra", !targets.iter().any(|t| t.platform == DeployPlatform::Infra)),
        ("ci_deploy.targets", targets.is_empty() || targets.iter().any(|t| blank(&t.environment) || blank(&t.method))),
        ("ci_deploy.rollback", project.ci_deploy.as_ref().and_then(|ci| ci.rollback.as_deref()).is_none_or(blank)),
    ].into_iter().filter_map(|(field, absent)| absent.then(|| field.to_owned())).collect()
}
