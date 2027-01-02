//! Reads the Guide checkout's `projects.yaml` and rewrites one entry of it, leaving every other byte alone.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use cas_runtime::fs_stamp::{atomic_write, atomic_write_if_unchanged};
use serde::Deserialize;
use serde_json::Value as Json;
use serde_yaml::{Mapping, Value as Yaml};
use sha2::{Digest, Sha256};

use super::model::*;
use super::scan::{self, Files, Link, Scan, ScanError, TargetKind, TargetStatus};
use crate::cloud::config::{
    canonical_id_from_cas_root, canonical_id_from_config_toml, canonical_project_id, normalize_git_remote_url,
};
use crate::store::known_repos::host_cas_dir;

#[path = "onboarding_cli.rs"]
mod onboarding_cli;
#[path = "onboarding.rs"]
pub(crate) mod onboarding;

const FILE: &str = "projects.yaml";
const SETTING: &str = "guide-dir";
/// Entry key holding the scanned file hashes that drift is measured against.
const BASELINE: &str = "detected";
const NO_REGISTRY: GuideError = GuideError::Unsafe { reason: "it has no regular projects.yaml" };
const LAYOUT: GuideError = GuideError::Unsafe { reason: "projects.yaml is not a block list that can be edited in place" };
const UNREADABLE: GuideError = GuideError::Io { reason: "could not be read" };
const UNWRITABLE: GuideError = GuideError::Io { reason: "could not be written" };
const UNKNOWN_DATA: GuideError =
    GuideError::Conflict { reason: "the edit would remove or cannot place data Cassy does not know; change that part in projects.yaml" };
const ITEM_KEYS: [&[&str]; 4] = [&["key"], &["platform", "environment"], &["url"], &["title"]];

/// A Guide checkout the operator configured. Never built from a client-supplied path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Guide {
    dir: PathBuf,
}

#[derive(Deserialize)]
struct Registry {
    schema_version: u32,
    vault_convention: VaultConvention,
    projects: Vec<Project>,
}

#[derive(Deserialize)]
struct VaultConvention {
    dev_template: String,
    prod_template: String,
    shared_dev: String,
    service_account_template: String,
}

struct Loaded {
    text: String,
    modified: Option<SystemTime>,
    doc: Yaml,
    projects: Vec<Project>,
}

/// The registered key Cassy files this project under, and the checkout's origin in both spellings.
struct Identity {
    key: String,
    origin: Option<String>,
    repo: Option<String>,
}

impl Guide {
    /// Prefer `CAS_GUIDE_DIR`, then the saved checkout, then Hitchhiker’s configured hub.
    pub fn configured() -> Result<Self, GuideError> {
        match Self::resolve(std::env::var_os("CAS_GUIDE_DIR"), &host_cas_dir()) {
            Err(GuideError::NotConfigured) => Self::hub_from_env()?.ok_or(GuideError::NotConfigured),
            result => result,
        }
    }

    fn hub_from_env() -> Result<Option<Self>, GuideError> {
        std::env::var_os("HITCHHIKER_HUB").filter(|dir| !dir.is_empty()).map(|dir| Self::at(Path::new(&dir))).transpose()
    }

    fn resolve(env: Option<OsString>, host: &Path) -> Result<Self, GuideError> {
        if let Some(dir) = env.filter(|dir| !dir.is_empty()) {
            return Self::at(Path::new(&dir));
        }
        let saved = std::fs::read_to_string(host.join(SETTING)).map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => GuideError::NotConfigured,
            _ => GuideError::Unsafe { reason: "the saved Guide checkout setting could not be read" },
        })?;
        Self::at(Path::new(saved.trim()))
    }

    pub fn at(dir: &Path) -> Result<Self, GuideError> {
        if !dir.is_absolute() {
            return Err(GuideError::Unsafe { reason: "its path is not absolute" });
        }
        let dir = dir.canonicalize().map_err(|_| GuideError::Unsafe { reason: "it does not exist" })?;
        let guide = Self { dir };
        guide.registry_file()?;
        Ok(guide)
    }

    /// Saves the checkout for every Cassy surface on this machine.
    pub fn remember(dir: &Path) -> Result<Self, GuideError> {
        Self::remember_in(&host_cas_dir(), dir)
    }

    fn remember_in(host: &Path, dir: &Path) -> Result<Self, GuideError> {
        let guide = Self::at(dir)?;
        let path = guide.dir.to_str().ok_or(GuideError::Unsafe { reason: "its path is not UTF-8" })?;
        std::fs::create_dir_all(host).map_err(|_| UNWRITABLE)?;
        atomic_write(&host.join(SETTING), path).map_err(|_| UNWRITABLE)?;
        Ok(guide)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn list(&self, scope: Option<ProjectScope>) -> Result<Vec<Entry>, GuideError> {
        let loaded = self.load()?;
        let wanted = loaded.projects.iter().enumerate().filter(|(_, project)| scope.is_none() || project.scope == scope);
        Ok(wanted.map(|(i, project)| on_disk(loaded.raw(i), project)).collect())
    }

    /// `id` is a slug or the Cassy project ID stored in the entry. No checkout is read.
    pub fn show(&self, id: &str) -> Result<Entry, GuideError> {
        let loaded = self.load()?;
        let wanted = canonical_project_id(id);
        let found = loaded.projects.iter().position(|project| {
            project.slug == id || wanted.is_some() && project.cassy_project_id.as_deref().and_then(canonical_project_id) == wanted
        });
        found.map(|i| on_disk(loaded.raw(i), &loaded.projects[i])).ok_or(GuideError::UnknownProject)
    }

    /// What saving `project_root` would start from, with its current scan and drift. Writes nothing.
    pub fn preview(&self, project_root: &Path) -> Result<Entry, GuideError> {
        let id = identity(project_root)?;
        let loaded = self.load()?;
        let index = target(&loaded.projects, &id)?;
        Self::observed(project_root, id, &loaded, index, None)
    }

    fn observed(project_root: &Path, id: Identity, loaded: &Loaded, index: Option<usize>, edit: Option<&Project>) -> Result<Entry, GuideError> {
        let scanned = scan::scan(project_root);
        let (mut entry, baseline) = match index {
            Some(i) => (on_disk(loaded.raw(i), &loaded.projects[i]), baseline(loaded.raw(i))),
            None => (
                Entry {
                    revision: None,
                    state: State::New,
                    project: draft(&id, scanned.as_ref().ok()),
                    scan: None,
                    scan_error: None,
                    drift: Vec::new(),
                },
                None,
            ),
        };
        entry.project.cassy_project_id.get_or_insert(id.key);
        if let Some(edit) = edit {
            if edit.slug != entry.project.slug || edit.cassy_project_id != entry.project.cassy_project_id || edit.repo != entry.project.repo {
                return Err(GuideError::Conflict { reason: "the slug, repository and Cassy project ID must match the preview" });
            }
            entry.project = edit.clone();
        }
        observe(&mut entry, project_root, scanned, baseline.as_ref());
        Ok(entry)
    }

    /// Adds or replaces the entry of `project_root`. `base_revision` is the revision the edit was read at.
    pub fn save(&self, project_root: &Path, base_revision: Option<&str>, project: &Project) -> Result<Entry, GuideError> {
        let id = identity(project_root)?;
        let loaded = self.load()?;
        let index = target(&loaded.projects, &id)?;
        let current = index.map(|i| &loaded.projects[i]);
        let mut project = project.clone();
        project.cassy_project_id = current.and_then(|current| current.cassy_project_id.clone()).or(Some(id.key));
        if let Some(field) = secret_field(&project, is_credential) {
            return Err(GuideError::Secret { field });
        }
        if index.map(|i| revision(loaded.raw(i))).as_deref() != base_revision {
            return Err(GuideError::Stale);
        }
        if current.is_some_and(|current| current.slug != project.slug) {
            return Err(GuideError::Conflict { reason: "the slug of an existing entry cannot change" });
        }

        let yaml = |project: &Project| serde_yaml::to_value(project).map_err(|_| UNWRITABLE);
        let before = current.map(yaml).transpose()?;
        let mut raw = graft(index.map(|i| loaded.raw(i)), before.as_ref(), &yaml(&project)?)?;
        let scanned = scan::scan(project_root);
        if let (Ok(scan), Some(entry)) = (&scanned, raw.as_mapping_mut()) {
            let files: Files = scan.files.iter().filter(|(path, _)| !is_credential(path)).map(|(path, hash)| (path.clone(), hash.clone())).collect();
            let files = serde_yaml::to_value(files).map_err(|_| UNWRITABLE)?;
            match entry.get_mut(BASELINE).and_then(Yaml::as_mapping_mut) {
                Some(detected) => {
                    detected.insert("files".into(), files);
                }
                None => {
                    entry.insert(BASELINE.into(), Yaml::Mapping(Mapping::from_iter([("files".into(), files)])));
                }
            }
        }
        let text = splice(&loaded.text, &loaded.doc, index, &raw)?;
        if let Err(issues) = parse(&text) {
            let own = format!("projects[{}].", index.unwrap_or(loaded.projects.len()));
            let issues = issues.into_iter().map(|issue| Issue { field: issue.field.replacen(&own, "", 1), ..issue }).collect();
            return Err(GuideError::Invalid { issues });
        }
        match atomic_write_if_unchanged(&self.registry_file()?, &loaded.text, loaded.modified, &text) {
            Ok(true) => {}
            Ok(false) => return Err(GuideError::Stale),
            Err(_) => return Err(UNWRITABLE),
        }
        let mut entry = on_disk(&raw, &project);
        observe(&mut entry, project_root, scanned, None);
        Ok(entry)
    }

    fn registry_file(&self) -> Result<PathBuf, GuideError> {
        let path = self.dir.join(FILE);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => Ok(path),
            _ => Err(NO_REGISTRY),
        }
    }

    fn load(&self) -> Result<Loaded, GuideError> {
        let path = self.registry_file()?;
        let modified = std::fs::metadata(&path).and_then(|meta| meta.modified()).ok();
        let text = std::fs::read_to_string(&path).map_err(|_| UNREADABLE)?;
        let (doc, projects) = parse(&text).map_err(|issues| GuideError::Malformed { issues })?;
        Ok(Loaded { text, modified, doc, projects })
    }
}

impl Loaded {
    fn raw(&self, index: usize) -> &Yaml {
        &self.doc["projects"][index]
    }
}

fn on_disk(raw: &Yaml, project: &Project) -> Entry {
    Entry {
        revision: Some(revision(raw)),
        state: if project.cassy_project_id.is_some() { State::Linked } else { State::Unlinked },
        project: project.clone(),
        scan: None,
        scan_error: None,
        drift: Vec::new(),
    }
}

/// Covers keys the model does not know, so an edit made elsewhere to any of them is a stale read too.
fn revision(raw: &Yaml) -> String {
    hex::encode(Sha256::digest(serde_yaml::to_string(raw).unwrap_or_default()))
}

fn baseline(raw: &Yaml) -> Option<Files> {
    serde_yaml::from_value(raw.get(BASELINE)?.get("files")?.clone()).ok()
}

fn observe(entry: &mut Entry, root: &Path, scanned: Result<Scan, ScanError>, baseline: Option<&Files>) {
    match scanned {
        Ok(scan) => {
            let docs = entry.project.docs.iter().map(|doc| Link { title: &doc.title, target: &doc.url });
            let procedures = entry.project.procedures.iter();
            let procedures = procedures.filter_map(|procedure| Some(Link { title: &procedure.title, target: procedure.doc_url.as_deref()? }));
            let links: Vec<Link<'_>> = docs.chain(procedures).collect();
            entry.drift = scan::drift(root, baseline, &scan, &links);
            entry.scan = Some(scan);
        }
        Err(error) => entry.scan_error = Some(error.to_string()),
    }
}

fn identity(root: &Path) -> Result<Identity, GuideError> {
    let cas_root = root.join(".cas");
    if !root.is_absolute() || !cas_root.is_dir() {
        return Err(GuideError::UntrustedRoot { reason: "it is not a Cassy project root" });
    }
    let remote = scan::origin(root).and_then(|url| normalize_git_remote_url(&url));
    let (key, origin) = identity_keys(&cas_root, remote.as_deref())
        .ok_or(GuideError::UntrustedRoot { reason: "it has no registered project key that is safe to store" })?;
    let repo = remote.and_then(|origin| {
        let origin = bare(&origin);
        let (host, repo) = origin.trim_end_matches('/').trim_end_matches(".git").split_once('/')?;
        (host.eq_ignore_ascii_case("github.com") && repo.matches('/').count() == 1 && !is_credential(repo)).then(|| repo.to_owned())
    });
    Ok(Identity { key, origin, repo })
}

/// A checkout's registered key and normalized origin, for every Guide surface. URL user info, queries and
/// fragments are dropped; a path hash or a key that still looks like a credential is no identity.
pub(crate) fn checkout_identity(cas_root: &Path) -> Option<(String, Option<String>)> {
    let remote = scan::origin(cas_root.parent()?).and_then(|url| normalize_git_remote_url(&url));
    identity_keys(cas_root, remote.as_deref())
}

fn identity_keys(cas_root: &Path, remote: Option<&str>) -> Option<(String, Option<String>)> {
    let safe = |id: String| canonical_project_id(&bare(&id)).filter(|id| !id.contains('@') && !is_credential(id));
    let origin = remote.and_then(canonical_project_id);
    let key = canonical_id_from_config_toml(cas_root).or_else(|| origin.clone())
        .or_else(|| canonical_id_from_cas_root(cas_root)).and_then(safe)?;
    Some((key, origin.and_then(safe)))
}

fn bare(id: &str) -> String {
    let id = id.split(['?', '#']).next().unwrap_or_default();
    match id.split_once('/') {
        Some((authority, path)) => format!("{}/{path}", authority.rsplit_once('@').map_or(authority, |(_, host)| host)),
        None => id.to_owned(),
    }
}

/// The entry that belongs to the project: linked by its key or origin, else the one unlinked entry naming its repository.
fn target(projects: &[Project], id: &Identity) -> Result<Option<usize>, GuideError> {
    let positions = |belongs: &dyn Fn(&Project) -> bool| -> Vec<usize> {
        projects.iter().enumerate().filter(|(_, project)| belongs(project)).map(|(i, _)| i).collect()
    };
    let linked = positions(&|project| {
        let stored = project.cassy_project_id.as_deref().and_then(canonical_project_id);
        stored.is_some_and(|stored| stored == id.key || Some(&stored) == id.origin.as_ref())
    });
    match linked.as_slice() {
        [] => {}
        [one] => return Ok(Some(*one)),
        _ => return Err(GuideError::Conflict { reason: "more than one Guide entry is linked to this Cassy project" }),
    }
    let same_repo = positions(&|project| matches!((&project.repo, &id.repo), (Some(a), Some(b)) if a.eq_ignore_ascii_case(b)));
    match same_repo.as_slice() {
        [] => Ok(None),
        [one] if projects[*one].cassy_project_id.is_none() => Ok(Some(*one)),
        [_] => Err(GuideError::Conflict { reason: "the Guide entry for this repository is linked to another Cassy project" }),
        _ => Err(GuideError::Conflict { reason: "more than one Guide entry names this repository" }),
    }
}

/// A new entry's starting point. Scan facts fill it once; they never replace what an operator saved.
fn draft(id: &Identity, scan: Option<&Scan>) -> Project {
    let name = id.repo.as_deref().unwrap_or(&id.key).rsplit('/').next().unwrap_or_default();
    let slug = words(name, "-");
    let mut project = Project {
        name: name.to_owned(),
        repo: id.repo.clone(),
        classification: Classification::Candidate,
        classification_reason: "Added from Cassy; owner and classification still to be decided".into(),
        scope: None,
        cassy_project_id: None,
        primary_owner: "TBD".into(),
        backup_owner: "TBD".into(),
        slack_channel: None,
        vaults: Vaults { dev: format!("ps-{slug}-dev"), prod: format!("ps-{slug}-prod") },
        service_account: format!("sa-ps-{slug}-dev"),
        env_files: vec![".env.op".into()],
        docs: Vec::new(),
        rehearsal_status: RehearsalStatus::Unverified,
        strings: Vec::new(),
        ci_deploy: None,
        procedures: Vec::new(),
        slug,
    };
    if let Some(repo) = &id.repo {
        let value = format!("https://github.com/{repo}");
        project.strings.push(ProjectString { key: "repo_url".into(), label: "Repository".into(), value, kind: StringKind::Repo });
    }
    let Some(scan) = scan else { return project };
    let safe = |paths: &[String]| -> Vec<String> { paths.iter().filter(|path| !is_credential(path)).cloned().collect() };
    if !scan.env.files.is_empty() {
        project.env_files = safe(&scan.env.files);
    }
    if let Some(repo) = &id.repo {
        project.docs = safe(&scan.docs).iter().map(|path| DocLink {
            title: path.clone(),
            url: format!("https://github.com/{repo}/blob/HEAD/{path}"),
            link_status: LinkStatus::Unverified,
        }).collect();
    }
    let mut keys: HashSet<String> = project.strings.iter().map(|string| string.key.clone()).collect();
    for found in scan.identifiers.iter().filter(|found| !is_credential(&found.value) && !is_credential(&found.label)) {
        let base = words(&found.label, "_");
        let key = (1..).map(|n| if n == 1 { base.clone() } else { format!("{base}_{n}") }).find(|key| keys.insert(key.clone()));
        project.strings.push(ProjectString {
            key: key.unwrap_or_default(),
            label: found.label.clone(),
            value: found.value.clone(),
            kind: StringKind::Identifier,
        });
    }
    let workflows: Vec<String> = scan.workflows.iter().map(|workflow| workflow.path.clone()).collect();
    let targets: Vec<DeployTarget> = scan.targets.iter().map(|target| DeployTarget {
        platform: match target.kind {
            TargetKind::Web => DeployPlatform::Web,
            TargetKind::Backend => DeployPlatform::Api,
            TargetKind::MobileIos => DeployPlatform::MobileIos,
            TargetKind::MobileAndroid => DeployPlatform::MobileAndroid,
            TargetKind::Package => DeployPlatform::Other,
        },
        environment: "unknown".into(),
        method: target.provider.clone().unwrap_or_else(|| "unknown".into()),
        url: None,
        notes: Some(format!(
            "{} from {}",
            if target.status == TargetStatus::Detected { "Detected" } else { "Uncertain; inferred" },
            safe(&target.evidence).join(", ")
        )),
        verified: false,
    }).filter(|target| !is_credential(&target.method)).collect();
    if !workflows.is_empty() || !targets.is_empty() {
        project.ci_deploy = Some(CiDeploy {
            ci_provider: (!workflows.is_empty()).then(|| "GitHub Actions".into()),
            workflows: safe(&workflows),
            targets,
            rollback: None,
            last_audited: None,
        });
    }
    project
}

fn words(text: &str, separator: &str) -> String {
    let lower = text.to_ascii_lowercase();
    lower.split(|c: char| !c.is_ascii_alphanumeric()).filter(|word| !word.is_empty()).collect::<Vec<_>>().join(separator)
}

/// `now` laid over what is on disk. `before` is the model's view of `raw`, so whatever `raw` holds beyond it is
/// data Cassy does not know: it is carried over, and an edit that would drop or misplace it is refused.
fn graft(raw: Option<&Yaml>, before: Option<&Yaml>, now: &Yaml) -> Result<Yaml, GuideError> {
    match (raw, before, now) {
        (Some(raw), Some(before), now) if before == now => Ok(raw.clone()),
        (Some(Yaml::Mapping(raw)), Some(Yaml::Mapping(before)), Yaml::Mapping(now)) => {
            let mut out = Mapping::new();
            for (key, old) in raw {
                match (now.get(key), before.get(key)) {
                    (Some(value), known) => {
                        out.insert(key.clone(), graft(Some(old), known, value)?);
                    }
                    (None, None) => {
                        out.insert(key.clone(), old.clone());
                    }
                    (None, Some(known)) if holds_unknown(old, known) => return Err(UNKNOWN_DATA),
                    (None, Some(_)) => {}
                }
            }
            out.extend(now.iter().filter(|(key, _)| !raw.contains_key(key)).map(|(key, value)| (key.clone(), value.clone())));
            Ok(Yaml::Mapping(out))
        }
        (Some(Yaml::Sequence(raw)), Some(Yaml::Sequence(before)), Yaml::Sequence(now)) if raw.len() == before.len() => {
            let mut from: Vec<Option<usize>> = vec![None; now.len()];
            let mut taken = vec![false; raw.len()];
            let mut pair = |unique: bool, same: &dyn Fn(&Yaml, &Yaml) -> bool| {
                for n in (0..now.len()).filter(|&n| from[n].is_none()).collect::<Vec<_>>() {
                    let mut found = (0..before.len()).filter(|&old| !taken[old] && same(&before[old], &now[n]));
                    if let (Some(old), more) = (found.next(), found.next()) && !(unique && more.is_some()) {
                        from[n] = Some(old);
                        taken[old] = true;
                    }
                }
            };
            pair(false, &|old, new| old == new);
            for keys in ITEM_KEYS {
                pair(true, &|old, new| keys.iter().all(|key| old.get(key).is_some() && old.get(key) == new.get(key)));
            }
            if (0..raw.len()).any(|old| !taken[old] && holds_unknown(&raw[old], &before[old])) {
                return Err(UNKNOWN_DATA);
            }
            let items = now.iter().zip(from).map(|(item, old)| match old {
                Some(old) => graft(Some(&raw[old]), Some(&before[old]), item),
                None => Ok(item.clone()),
            });
            Ok(Yaml::Sequence(items.collect::<Result<_, _>>()?))
        }
        _ => Ok(now.clone()),
    }
}

/// Whether `raw` holds a key with content that the model's view of it lacks. An empty or null key may simply be
/// an optional field the Guide left blank.
fn holds_unknown(raw: &Yaml, before: &Yaml) -> bool {
    match (raw, before) {
        (Yaml::Mapping(raw), Yaml::Mapping(before)) => raw.iter().any(|(key, value)| match before.get(key) {
            Some(known) => holds_unknown(value, known),
            None => match value {
                Yaml::Null => false,
                Yaml::String(text) => !text.is_empty(),
                Yaml::Sequence(items) => !items.is_empty(),
                Yaml::Mapping(fields) => !fields.is_empty(),
                _ => true,
            },
        }),
        (Yaml::Sequence(raw), Yaml::Sequence(before)) => raw.iter().zip(before).any(|(raw, before)| holds_unknown(raw, before)),
        _ => false,
    }
}

/// Replaces the lines of one list item, or appends one, and proves the result parses to exactly the intended document.
fn splice(text: &str, doc: &Yaml, index: Option<usize>, entry: &Yaml) -> Result<String, GuideError> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let empty = lines.iter().position(|line| line.trim_end() == "projects: []").filter(|_| index.is_none());
    let (from, to, pad) = match empty {
        Some(line) => (line, line + 1, 2),
        None => item_lines(&lines, index)?,
    };

    let item = serde_yaml::to_string(&Yaml::Sequence(vec![entry.clone()])).map_err(|_| UNWRITABLE)?;
    let mut edited = lines[..from].concat();
    if !edited.is_empty() && !edited.ends_with('\n') {
        edited.push('\n');
    }
    if empty.is_some() {
        edited.push_str("projects:\n");
    }
    for line in item.lines() {
        if !line.is_empty() {
            edited.push_str(&" ".repeat(pad));
            edited.push_str(line);
        }
        edited.push('\n');
    }
    edited.push_str(&lines[to..].concat());

    let mut intended = doc.clone();
    let projects = intended.get_mut("projects").and_then(Yaml::as_sequence_mut).ok_or(LAYOUT)?;
    match index {
        Some(item) => projects[item] = entry.clone(),
        None => projects.push(entry.clone()),
    }
    if serde_yaml::from_str::<Yaml>(&edited).ok() != Some(intended) {
        return Err(LAYOUT);
    }
    Ok(edited)
}

/// Where item `index` of the `projects:` block list sits, or where the next item goes, and the list's indent.
fn item_lines(lines: &[&str], index: Option<usize>) -> Result<(usize, usize, usize), GuideError> {
    let first = lines.iter().position(|line| line.trim_end() == "projects:").ok_or(LAYOUT)? + 1;
    let after = lines[first..].iter().position(|line| !line.starts_with([' ', '-', '#', '\r', '\n']));
    let after = after.map_or(lines.len(), |offset| first + offset);
    let indent = |line: &str| line.len() - line.trim_start_matches(' ').len();
    let pad = lines[first..after].iter().find(|line| line.trim_start_matches(' ').starts_with("- ")).map(|line| indent(line));
    let pad = pad.ok_or(LAYOUT)?;
    let starts: Vec<usize> =
        (first..after).filter(|&n| indent(lines[n]) == pad && lines[n][pad..].starts_with("- ")).collect();
    let between = |line: &str| line.trim().is_empty() || line.trim_start().starts_with('#') && indent(line) <= pad;
    let end_of = |item: usize| {
        let mut end = starts.get(item + 1).copied().unwrap_or(after);
        while end > starts[item] + 1 && between(lines[end - 1]) {
            end -= 1;
        }
        end
    };
    match index {
        Some(item) if item < starts.len() => Ok((starts[item], end_of(item), pad)),
        Some(_) => Err(LAYOUT),
        None => {
            let end = end_of(starts.len() - 1);
            Ok((end, end, pad))
        }
    }
}

fn parse(text: &str) -> Result<(Yaml, Vec<Project>), Vec<Issue>> {
    let broken = |error: serde_yaml::Error| {
        let field = error.location().map_or_else(|| FILE.to_owned(), |at| format!("{FILE} line {}", at.line()));
        vec![Issue { field, problem: "is not a valid Guide registry" }]
    };
    let registry: Registry = serde_yaml::from_str(text).map_err(broken)?;
    let doc: Yaml = serde_yaml::from_str(text).map_err(broken)?;
    let issues = check(&registry);
    if issues.is_empty() { Ok((doc, registry.projects)) } else { Err(issues) }
}

/// The offline Guide's own registry rules, so a file Cassy accepts is one the Guide accepts.
fn check(registry: &Registry) -> Vec<Issue> {
    let mut issues = Vec::new();
    let mut flag = |field: String, problem: &'static str| issues.push(Issue { field, problem });
    if registry.schema_version != 1 {
        flag("schema_version".into(), "is not 1");
    }
    let convention = &registry.vault_convention;
    for (field, found, expected) in [
        ("dev_template", &convention.dev_template, "ps-{slug}-dev"),
        ("prod_template", &convention.prod_template, "ps-{slug}-prod"),
        ("shared_dev", &convention.shared_dev, "ps-shared-dev"),
        ("service_account_template", &convention.service_account_template, "sa-ps-{slug}-dev"),
    ] {
        if found != expected {
            flag(format!("vault_convention.{field}"), "does not match the vault contract");
        }
    }
    issues.extend(check_projects(&registry.projects));
    issues
}

fn check_projects(projects: &[Project]) -> Vec<Issue> {
    let mut issues = Vec::new();
    let mut flag = |field: String, problem: &'static str| issues.push(Issue { field, problem });
    let mut slugs = HashSet::new();
    for (i, project) in projects.iter().enumerate() {
        let at = |field: &str| format!("projects[{i}].{field}");
        let slug = &project.slug;
        let kebab = slug.split('-').all(|word| !word.is_empty() && word.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()));
        if !kebab {
            flag(at("slug"), "is not lowercase kebab-case");
        }
        if slug == "shared" {
            flag(at("slug"), "is reserved");
        }
        if !slugs.insert(slug) {
            flag(at("slug"), "is used more than once");
        }

        let mut required = Vec::new();
        for (n, doc) in project.docs.iter().enumerate() {
            required.push((format!("docs[{n}].url"), &doc.url));
        }
        if let Some(id) = &project.cassy_project_id {
            required.push(("cassy_project_id".into(), id));
        }
        let mut keys = HashSet::new();
        for (n, string) in project.strings.iter().enumerate() {
            required.push((format!("strings[{n}].key"), &string.key));
            required.push((format!("strings[{n}].label"), &string.label));
            required.push((format!("strings[{n}].value"), &string.value));
            if !keys.insert(string.key.trim()) {
                flag(at(&format!("strings[{n}].key")), "repeats an earlier key");
            }
        }
        for (n, target) in project.ci_deploy.iter().flat_map(|ci| &ci.targets).enumerate() {
            required.push((format!("ci_deploy.targets[{n}].environment"), &target.environment));
            required.push((format!("ci_deploy.targets[{n}].method"), &target.method));
        }
        for (n, procedure) in project.procedures.iter().enumerate() {
            required.push((format!("procedures[{n}].title"), &procedure.title));
        }
        for (field, _) in required.into_iter().filter(|(_, value)| value.trim().is_empty()) {
            flag(at(&field), "is empty");
        }
        if let Some(field) = secret_field(project, looks_like_secret) {
            flag(at(&field), "looks like it contains a secret");
        }
        if kebab {
            for (field, found, expected) in [
                ("vaults.dev", &project.vaults.dev, format!("ps-{slug}-dev")),
                ("vaults.prod", &project.vaults.prod, format!("ps-{slug}-prod")),
                ("service_account", &project.service_account, format!("sa-ps-{slug}-dev")),
            ] {
                if *found != expected {
                    flag(at(field), "does not follow the vault convention");
                }
            }
        }
    }
    issues
}

/// Position of the first secret. Never put the secret itself in an error path.
fn secret_field(project: &impl serde::Serialize, is_secret: impl Fn(&str) -> bool) -> Option<String> {
    fn find(value: &Json, path: String, is_secret: &dyn Fn(&str) -> bool) -> Option<String> {
        match value {
            Json::String(text) => is_secret(text).then_some(path),
            Json::Array(items) => items.iter().enumerate().find_map(|(i, item)| find(item, format!("{path}[{i}]"), is_secret)),
            Json::Object(fields) => fields.iter().find_map(|(name, item)| {
                if is_secret(name) { return Some(path.clone()); }
                find(item, if path.is_empty() { name.clone() } else { format!("{path}.{name}") }, is_secret)
            }),
            _ => None,
        }
    }
    find(&serde_json::json!(project), String::new(), &is_secret)
}

fn is_credential(text: &str) -> bool {
    looks_like_secret(text) || cas_core::secrets::first_secret(text).is_some() || has_secret_param(text)
}

/// Query parameters the Guide's own test does not name, so a link such as `?api-key=` is never saved or shared.
fn has_secret_param(text: &str) -> bool {
    use std::sync::LazyLock;
    static PARAM: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)[?&](?:[a-z0-9_-]*(?:api[-_]?key|access[-_]?key|secret[-_]?key)|auth|authorization|pass|passwd|pwd|credentials?|sig)=([^&#\s]+)").unwrap()
    });
    PARAM.captures_iter(text).any(|found| !found[1].starts_with("op://"))
}

/// The Guide's env_op.rs grammar, requiring at least one project pointer.
/// Comments and non-secret literals must pass the same screen as Guide entries.
pub fn is_env_op_contract(text: &str) -> bool {
    env_op_entries(text, None).is_ok()
}

/// The `KEY=VALUE` pairs of a safe `.env.op`, without its comments, or every problem by line. With `vaults`,
/// a pointer to any other vault is a problem, and so is a literal that `op` would expand into something else.
pub(super) fn env_op_entries<'a>(text: &'a str, vaults: Option<&[&str]>) -> Result<Vec<(&'a str, &'a str)>, Vec<Issue>> {
    use regex::Regex;
    use std::sync::LazyLock;

    static KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-zA-Z_][a-zA-Z0-9_]*$").unwrap());
    static POINTER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^op://(ps-[a-z0-9-]+-(?:dev|prod))/[a-zA-Z0-9_.-]+/[a-zA-Z0-9_.-]+$").unwrap()
    });
    // A mistyped scheme such as `op:/` would otherwise pass as a literal and reach the command unresolved.
    static POINTER_LIKE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)op://|^["']?\s*op\s*(?::|//)"#).unwrap());
    // The Guide matches these markers, except PWD and _PW, anywhere in an assignment key. A
    // commented-out assignment or an inline comment is still visible to Read.
    static SECRET_ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:(?:KEY|SECRET|TOKEN|PASS|PWD|PRIVATE|CREDENTIAL|DATABASE_URL|DSN|AUTH)[a-z0-9_]*|_PW)\s*[:=]").unwrap()
    });

    const SECRET: &str = "looks like it contains a secret; use an op:// pointer";
    let mut entries = Vec::new();
    let mut has_pointer = false;
    let mut read = |line: &'a str| -> Result<(), &'static str> {
        // Header detection is anchored at the start of the value or comment.
        if let Some((_, comment)) = line.split_once('#')
            && (is_credential(comment.trim())
                || comment.split_once('=').is_some_and(|(_, value)| is_credential(value.trim())))
        {
            return Err(SECRET);
        }
        if !line.starts_with('#') {
            let (key, value) = line.split_once('=').ok_or("is not KEY=VALUE")?;
            let (key, value) = (key.trim(), value.trim());
            if !KEY.is_match(key) {
                return Err("is not KEY=VALUE");
            }
            if is_credential(value) {
                return Err(SECRET);
            }
            entries.push((key, value));
            if let Some(pointer) = POINTER.captures(value) {
                has_pointer = true;
                let allowed = vaults.is_none_or(|vaults| vaults.contains(&&pointer[1]));
                return if allowed { Ok(()) } else { Err("points to a vault that is not this project's") };
            }
            if POINTER_LIKE.is_match(value) {
                return Err("is not op://<project vault>/<item>/<field>");
            }
            let bare = ['"', '\''].iter().find_map(|quote| value.strip_prefix(*quote)?.strip_suffix(*quote)).unwrap_or(value);
            if vaults.is_some() && bare.contains(['$', '\\', '`', '"', '\'']) {
                return Err("has a variable, escape or stray quote, which op could expand");
            }
        }
        if SECRET_ASSIGNMENT.is_match(line) || is_credential(line) { Err(SECRET) } else { Ok(()) }
    };
    let mut issues = Vec::new();
    for (n, line) in text.lines().map(str::trim).enumerate().filter(|(_, line)| !line.is_empty()) {
        if let Err(problem) = read(line) {
            issues.push(Issue { field: format!("line {}", n + 1), problem });
        }
    }
    if text.contains('\0') {
        issues.push(Issue { field: ".env.op".into(), problem: "is not text" });
    } else if issues.is_empty() && !has_pointer {
        issues.push(Issue { field: ".env.op".into(), problem: "has no op:// pointer" });
    }
    if issues.is_empty() { Ok(entries) } else { Err(issues) }
}

/// The Guide's credential test: a known token format, a private key, a secret query parameter or a URL with a password.
fn looks_like_secret(text: &str) -> bool {
    const TOKEN_PREFIXES: [&str; 9] = ["sk_live_", "sk_test_", "rk_live_", "ghp_", "gho_", "ghs_", "ghu_", "github_pat_", "AKIA"];
    const LONG_TOKEN_PREFIXES: [&str; 7] = ["sk-", "glpat-", "xox", "xapp-", "ops_", "AIza", "eyJ"];
    const SECRET_PARAMS: [&str; 5] = ["token=", "signature=", "password=", "secret=", "api_key="];

    let text = ["\\n", "\\r", "\\t"].iter().fold(text.to_owned(), |text, escape| text.replace(escape, " "));
    let lower = text.to_ascii_lowercase();
    let secret_param = SECRET_PARAMS.iter().any(|param| {
        lower.split(param).skip(1).any(|value| !value.trim_start_matches(['"', '\'']).starts_with("op://"))
    });
    let private_key = text.split_once("BEGIN ").is_some_and(|(_, rest)| rest.contains("PRIVATE KEY"));
    let url_password = text.split("://").skip(1).any(|rest| {
        let authority = rest.split(|c: char| c.is_whitespace() || "/?#".contains(c)).next();
        authority.and_then(|authority| authority.rsplit_once('@')).is_some_and(|(user, _)| user.contains(':'))
    });
    let token = text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')).map(|word| word.trim_start_matches(['-', '_'])).any(|word| {
        word.split('-').any(|part| TOKEN_PREFIXES.iter().any(|prefix| part.starts_with(prefix)))
            || word.len() >= 16 && LONG_TOKEN_PREFIXES.iter().any(|prefix| word.starts_with(prefix))
    });
    private_key || url_password || text.contains("-----BEGIN") || secret_param || token
}

#[cfg(test)]
#[path = "registry_tests.rs"]
mod tests;
