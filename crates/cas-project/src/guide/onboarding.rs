//! A local preview stays available even when the installed Guide cannot onboard.
use serde::{Deserialize, Serialize};

use super::*;
use super::hitchhiker::{AUTH, Hitchhiker, UNVERIFIED, inventory};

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
        if Self::hub_from_env()?.is_some_and(|hub| hub != *self) {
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
        if let Some(field) = secret_field(&entry, is_credential) {
            return Err(GuideError::Secret { field });
        }
        let project = &entry.project;
        let issues = check_projects(std::slice::from_ref(project));
        if !issues.is_empty() {
            return Err(GuideError::Invalid { issues });
        }
        if index.is_none() && loaded.projects.iter().any(|other| other.slug == project.slug) {
            return Err(GuideError::Conflict { reason: "the proposed slug belongs to another Guide project" });
        }
        let infra = !inventory(self.dir(), &project.slug)?;
        let input = patch(&loaded, index, &entry)?;
        let mut result = Onboarding {
            missing: missing(project, !infra),
            changed: input.keys().cloned().collect(),
            vaults: [&project.vaults.dev, &project.vaults.prod].map(|name| VaultStatus {
                name: name.clone(),
                state: "unverified".into(),
            }).to_vec(),
            entry,
            revision: None,
            status: OnboardStatus::Preview,
            recovery: None,
        };
        let root = root.canonicalize().map_err(|_| GuideError::UntrustedRoot { reason: "checkout unavailable" })?;
        let Some(cli) = Hitchhiker::discover(self.dir(), &root)?.filter(Hitchhiker::supported) else {
            if matches!(mode, OnboardMode::Apply { .. }) {
                return Err(GuideError::Unsafe { reason: UNSUPPORTED });
            }
            result.status = OnboardStatus::Unsupported;
            result.recovery = Some(UNSUPPORTED.into());
            return Ok(result);
        };
        let slug = &result.entry.project.slug;
        let input = serde_json::to_vec(&input).map_err(|_| UNWRITABLE)?;
        let plan = match cli.plan(slug, &root, &input, index.is_none()) {
            Err(AUTH) if matches!(mode, OnboardMode::Preview) => {
                result.status = OnboardStatus::AuthRequired;
                result.recovery = Some(AUTH.to_string());
                return Ok(result);
            }
            plan => plan?,
        };
        // An edit between our local read and HHG's plan must not acquire the newer revision.
        if self.load()?.text != loaded.text {
            return Err(GuideError::Stale);
        }
        result.vaults.clone_from(&plan.vaults);
        result.changed.clone_from(&plan.changed);
        if infra {
            result.changed.push("infra".into());
        }
        let OnboardMode::Apply { revision, sync } = mode else {
            result.revision = plan.revision;
            return Ok(result);
        };
        if revision != plan.revision.as_deref() {
            return Err(GuideError::Stale);
        }
        let applied = cli.apply(slug, &root, &input, &plan, infra, sync)?;
        if !cli.validate() || !inventory(self.dir(), slug).unwrap_or(false) {
            return Err(UNVERIFIED);
        }
        let after = cli.plan(slug, &root, b"{}", false).map_err(|_| UNVERIFIED)?;
        let reread = self.preview(&root).map_err(|_| UNVERIFIED)?;
        if after.revision.as_deref() != Some(&applied.revision) || reread.state != State::Linked
            || reread.project != result.entry.project || secret_field(&reread, is_credential).is_some() {
            return Err(UNVERIFIED);
        }
        result.revision = after.revision;
        result.entry = reread;
        result.missing = missing(&result.entry.project, true);
        result.status = if !sync {
            OnboardStatus::LocalOnly
        } else if applied.pushed && cli.synced() {
            OnboardStatus::Synced
        } else {
            result.recovery = Some("Saved locally. Check the Guide remote and retry sharing with the returned revision.".into());
            OnboardStatus::SyncFailed
        };
        Ok(result)
    }
}

/// Send just the edited fields. A cleared optional value must survive serde's omission rules.
fn patch(loaded: &Loaded, index: Option<usize>, entry: &Entry) -> Result<serde_json::Map<String, Json>, GuideError> {
    let project = &entry.project;
    let current = index.map(|i| &loaded.projects[i]);
    if current.map_or(RehearsalStatus::Unverified, |p| p.rehearsal_status) != project.rehearsal_status {
        return Err(GuideError::invalid("rehearsal_status", "must be recorded through a Guide rehearsal"));
    }
    let raw = index.map(|i| loaded.raw(i));
    let before = current.map(serde_yaml::to_value).transpose().map_err(|_| UNWRITABLE)?;
    let now = serde_yaml::to_value(project).map_err(|_| UNWRITABLE)?;
    let merged = graft(raw, before.as_ref(), &now)?;
    let mut patch = serde_json::Map::new();
    for key in ["name", "scope", "classification", "classification_reason", "primary_owner", "backup_owner",
        "repo", "slack_channel", "cassy_project_id", "env_files", "docs", "strings", "ci_deploy", "procedures"] {
        if before.as_ref().and_then(|p| p.get(key)) != now.get(key) {
            let value = match merged.get(key) {
                Some(value) => serde_json::to_value(value).map_err(|_| UNWRITABLE)?,
                None if matches!(key, "strings" | "procedures") => Json::Array(vec![]),
                None => Json::Null,
            };
            patch.insert(key.into(), value);
        }
    }
    if let Some(scan) = &entry.scan && raw.and_then(baseline).as_ref() != Some(&scan.files) {
        let mut detected = raw.and_then(|p| p.get(BASELINE)).map(serde_json::to_value)
            .transpose().map_err(|_| UNKNOWN_DATA)?.unwrap_or_else(|| serde_json::json!({}));
        if !detected.is_object() {
            return Err(UNKNOWN_DATA);
        }
        detected["files"] = serde_json::json!(scan.files);
        patch.insert(BASELINE.into(), detected);
    }
    // A changed field can carry unknown registry data that wasn't in the typed entry.
    if secret_field(&patch, is_credential).is_some() {
        return Err(GuideError::Secret { field: "project patch".into() });
    }
    Ok(patch)
}

fn missing(project: &Project, inventory_saved: bool) -> Vec<String> {
    let blank = |value: &str| ["", "tbd", "unknown"].contains(&value.trim().to_ascii_lowercase().as_str());
    let targets = project.ci_deploy.as_ref().map_or(&[][..], |ci| ci.targets.as_slice());
    [
        ("primary_owner", blank(&project.primary_owner)),
        ("backup_owner", blank(&project.backup_owner)),
        ("docs", project.docs.is_empty()),
        ("procedures", project.procedures.iter().all(|p| p.steps.is_empty() && p.doc_url.is_none() && blank(&p.summary))),
        ("infra", !inventory_saved),
        ("ci_deploy.targets", targets.is_empty() || targets.iter().any(|t| blank(&t.environment) || blank(&t.method))),
        ("ci_deploy.rollback", project.ci_deploy.as_ref().and_then(|ci| ci.rollback.as_deref()).is_none_or(blank)),
    ].into_iter().filter_map(|(field, absent)| absent.then(|| field.to_owned())).collect()
}
