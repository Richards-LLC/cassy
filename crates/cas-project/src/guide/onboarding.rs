//! A local preview stays available even when the installed Guide cannot onboard.
use cas_runtime::harness_policy::role_name_from_env;
use serde::{Deserialize, Serialize};

use super::*;
use crate::guide::{Caller, TokenError, TokenStore};
use super::onboarding_cli::{AUTH, Destination, Hitchhiker, UNVERIFIED, inventory};

#[derive(Debug, Clone, Copy)]
pub enum OnboardMode<'a> {
    Preview,
    /// None is an explicit create-only request. Never infer an update revision.
    Apply { revision: Option<&'a str>, evidence: &'a str, sync: bool },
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
pub struct InfraService {
    pub vendor_name: String,
    pub category: String,
}

/// The inventory fields suitable for display. No raw scanner output or environment names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Infra {
    pub sources: Vec<String>,
    pub services: Vec<InfraService>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Onboarding {
    pub entry: Entry,
    /// Hitchhiker's opaque precondition. entry.revision is only for local Guide::save.
    pub revision: Option<String>,
    /// Binds the checkout scan, inventory and reviewed documentation and procedure links.
    pub evidence: String,
    pub infra: Option<Infra>,
    pub capabilities: Vec<String>,
    pub changed: Vec<String>,
    pub missing: Vec<String>,
    pub vaults: Vec<VaultStatus>,
    pub status: OnboardStatus,
    pub recovery: Option<String>,
}

const UNUSABLE_TOKEN: GuideError = GuideError::Unsafe { reason: "this project's saved 1Password token is not usable. Save it again with `cas guide token set`" };
const UNSUPPORTED: &str = "install Hitchhiker with project onboarding support and preview again";

impl Guide {
    /// Previews or applies the entry of `root`. A person may name any project; an agent must be that project's supervisor.
    pub fn onboard(&self, caller: &Caller, root: &Path, edit: Option<&Project>, mode: OnboardMode<'_>) -> Result<Onboarding, GuideError> {
        let role = role_name_from_env();
        if caller.worker || !matches!(role.as_deref(), None | Some("supervisor")) {
            return Err(GuideError::Unsafe { reason: "only a supervisor or a person can onboard a project; ask the supervisor to run this" });
        }
        if Self::hub_from_env()?.is_some_and(|hub| hub != *self) {
            return Err(GuideError::Conflict { reason: "HITCHHIKER_HUB and the configured Guide checkout differ" });
        }
        let id = identity(root)?;
        let loaded = self.load()?;
        let index = target(&loaded.projects, &id)?;
        if caller.agent || role.is_some() {
            const OTHER: GuideError = GuideError::UntrustedRoot { reason: "a supervisor can only onboard its own project" };
            let own = identity(caller.project_root.as_deref().ok_or(OTHER)?)?;
            if own.key != id.key && (index.is_none() || target(&loaded.projects, &own)? != index) {
                return Err(OTHER);
            }
        }
        let key = id.key.clone();
        let entry = Self::observed(root, id, &loaded, index, edit)?;
        if let Some(field) = secret_field(&entry, is_credential) {
            return Err(GuideError::Secret { field: field.strip_prefix("project.").unwrap_or("checkout evidence").into() });
        }
        let project = &entry.project;
        let issues = check_projects(std::slice::from_ref(project));
        if !issues.is_empty() {
            return Err(GuideError::Invalid { issues });
        }
        if index.is_none() && loaded.projects.iter().any(|other| other.slug == project.slug) {
            return Err(GuideError::Conflict { reason: "the proposed slug belongs to another Guide project" });
        }
        let input = patch(&loaded, index, &entry)?;
        let root = root.canonicalize().map_err(|_| GuideError::UntrustedRoot { reason: "checkout unavailable" })?;
        let destination = Destination::read(self.dir())?;
        let cli = Hitchhiker::discover(self.dir(), &root, destination)?.filter(Hitchhiker::supported);
        let saved = inventory(self.dir(), &project.slug)?;
        let save_infra = saved.is_none();
        let (evidence, infra) = self.evidence(&root, &key, &entry, saved.as_ref(), cli.as_ref())?;
        let mut result = Onboarding {
            evidence,
            infra,
            missing: missing(project, !save_infra),
            capabilities: vec!["preview".into()],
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
        let Some(cli) = cli else {
            if matches!(mode, OnboardMode::Apply { .. }) {
                return Err(GuideError::Unsafe { reason: UNSUPPORTED });
            }
            result.status = OnboardStatus::Unsupported;
            result.recovery = Some(UNSUPPORTED.into());
            return Ok(result);
        };
        let slug = &result.entry.project.slug;
        let input = serde_json::to_vec(&input).map_err(|_| UNWRITABLE)?;
        // A new project has no service account yet, so a missing token leaves its vaults unverified.
        let token = match mode {
            OnboardMode::Preview => None,
            OnboardMode::Apply { .. } => match TokenStore::configured().and_then(|store| store.load(&result.entry.project.service_account)) {
                Err(TokenError::Missing { .. }) => None,
                token => Some(token.map_err(|_| UNUSABLE_TOKEN)?),
            },
        };
        let plan = match cli.plan(slug, &root, &input, index.is_none(), token.as_deref()) {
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
        result.capabilities.extend(["apply".into(), "sync".into()]);
        result.vaults.clone_from(&plan.vaults);
        result.changed.clone_from(&plan.changed);
        if save_infra {
            result.changed.push("infra".into());
        }
        let OnboardMode::Apply { revision, evidence, sync } = mode else {
            result.revision = plan.revision;
            return Ok(result);
        };
        if revision != plan.revision.as_deref() || evidence != result.evidence {
            return Err(GuideError::Stale);
        }
        let applied = cli.apply(slug, &root, &input, &plan, save_infra, sync)?;
        if !cli.validate() {
            return Err(UNVERIFIED);
        }
        let after = cli.plan(slug, &root, &input, false, None).map_err(|_| UNVERIFIED)?;
        let reread = self.preview(&root).map_err(|_| UNVERIFIED)?;
        if !after.changed.is_empty() || after.revision.as_deref() != Some(&applied.revision) || reread.state != State::Linked
            || reread.project != result.entry.project || secret_field(&reread, is_credential).is_some() {
            return Err(UNVERIFIED);
        }
        let snapshot = inventory(self.dir(), slug).map_err(|_| UNVERIFIED)?.ok_or(UNVERIFIED)?;
        let (evidence, infra) = self.evidence(&root, &key, &reread, Some(&snapshot), Some(&cli)).map_err(|_| UNVERIFIED)?;
        if infra != result.infra || reread.scan != result.entry.scan || saved.is_some_and(|before| before != snapshot) {
            return Err(UNVERIFIED);
        }
        result.evidence = evidence;
        result.revision = after.revision;
        result.entry = reread;
        result.missing = missing(&result.entry.project, true);
        result.status = if !sync {
            OnboardStatus::LocalOnly
        } else if applied.pushed && cli.synced(&result.entry.project.slug) {
            OnboardStatus::Synced
        } else {
            result.recovery = Some("Saved locally. Check the Guide remote and retry sharing with the returned revision.".into());
            OnboardStatus::SyncFailed
        };
        Ok(result)
    }

    fn evidence(&self, root: &Path, key: &str, entry: &Entry, saved: Option<&Json>, cli: Option<&Hitchhiker<'_>>) -> Result<(String, Option<Infra>), GuideError> {
        let proposed = match (saved.is_none(), cli) {
            (true, Some(cli)) => Some(cli.inspect(root)?),
            _ => None,
        };
        // Links may point outside the tracked runbook set. Saving a new baseline can
        // clear stale findings, so return a fresh observation after each successful save.
        let project = &entry.project;
        let docs = project.docs.iter().map(|doc| &doc.url);
        let links: Vec<_> = docs.chain(project.procedures.iter().filter_map(|p| p.doc_url.as_ref())).collect();
        let findings: Vec<_> = entry.drift.iter().filter(|finding| {
            matches!(finding.kind, scan::FindingKind::LinkBroken | scan::FindingKind::LinkStale)
        }).collect();
        let destination = cli.and_then(|cli| cli.destination.as_ref());
        let inputs = (self.dir(), destination, root, key, &project.cassy_project_id, &project.repo, &project.slug, &entry.scan, &entry.scan_error, saved, &proposed, links, findings);
        let bytes = serde_json::to_vec(&inputs).map_err(|_| UNWRITABLE)?;
        let evidence = hex::encode(Sha256::digest(bytes));
        let report = saved.map(|snapshot| &snapshot["report"]).or(proposed.as_ref());
        if secret_field(&saved.or(proposed.as_ref()), is_credential).is_some() {
            return Err(GuideError::Secret { field: "infra".into() });
        }
        let infra = report.map(Infra::deserialize).transpose()
            .map_err(|_| GuideError::Unsafe { reason: "the Guide infrastructure report is incomplete" })?;
        Ok((evidence, infra))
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
    // Even a sync-only retry publishes preserved extensions that are absent from the patch.
    if let Some(record) = raw
        && secret_field(&serde_json::to_value(record).map_err(|_| UNKNOWN_DATA)?, is_credential).is_some() {
        return Err(GuideError::Secret { field: "saved project".into() });
    }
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
    Ok(patch)
}

fn missing(project: &Project, inventory_saved: bool) -> Vec<String> {
    let blank = |value: &str| ["", "tbd", "unknown"].contains(&value.trim().to_ascii_lowercase().as_str());
    let targets = project.ci_deploy.as_ref().map_or(&[][..], |ci| ci.targets.as_slice());
    [
        ("primary_owner", blank(&project.primary_owner)),
        ("backup_owner", blank(&project.backup_owner)),
        ("docs", project.docs.is_empty()),
        ("procedures", project.procedures.iter().all(|p| blank(&p.summary) && p.doc_url.as_deref().is_none_or(blank) && p.steps.iter().all(|step| blank(step)))),
        ("infra", !inventory_saved),
        ("ci_deploy.targets", targets.is_empty() || targets.iter().any(|t| blank(&t.environment) || blank(&t.method))),
        ("ci_deploy.rollback", project.ci_deploy.as_ref().and_then(|ci| ci.rollback.as_deref()).is_none_or(blank)),
    ].into_iter().filter_map(|(field, absent)| absent.then(|| field.to_owned())).collect()
}
