//! Read-only: tracked files inside the checkout, variable names but never values.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use cas_runtime::bounded_process::{BoundedCommandError, Deadline, run_command};
use cas_runtime::git_evidence::parse_origin_url;
use crate::store::known_repos::local_git_probe;
#[cfg(test)]
use cas_runtime::bounded_process::Command;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_CONFIG_FILES: usize = 200;
const MAX_DOCS: usize = 20;
const WORKFLOWS: &str = ".github/workflows/";

pub type Files = BTreeMap<String, String>;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scan {
    pub repo: Option<String>,
    pub files: Files,
    pub workflows: Vec<Workflow>,
    pub targets: Vec<Target>,
    pub identifiers: Vec<Identifier>,
    pub env: EnvContract,
    pub docs: Vec<String>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workflow {
    pub path: String,
    pub name: Option<String>,
    pub triggers: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub kind: TargetKind,
    pub provider: Option<String>,
    pub status: TargetStatus,
    pub evidence: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Web,
    Backend,
    MobileIos,
    MobileAndroid,
    Package,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetStatus {
    /// Provider config or a deploy step exists; no live deployment was checked.
    Detected,
    Uncertain,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Identifier {
    pub label: String,
    pub value: String,
    pub source: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvContract {
    pub files: Vec<String>,
    pub declared: BTreeSet<String>,
    pub referenced: usize,
    pub missing: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy)]
pub struct Link<'a> {
    pub title: &'a str,
    pub target: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub kind: FindingKind,
    pub subject: String,
    pub message: String,
    pub evidence: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    WorkflowChanged,
    DeployConfigChanged,
    EnvContractAbsent,
    EnvNameMissing,
    LinkBroken,
    LinkStale,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ScanError {
    #[error("the project root is not a readable git checkout")]
    NotACheckout,
    #[error("reading the project's git checkout timed out")]
    TimedOut,
}

pub fn scan(root: &Path) -> Result<Scan, ScanError> {
    let root = root.canonicalize().map_err(|_| ScanError::NotACheckout)?;
    let deadline = Deadline::after(TIMEOUT);
    let listing = git(&root, deadline, &["ls-files", "-z"])?;
    let tracked: BTreeSet<&str> = listing.split('\0').filter(|path| !path.is_empty()).collect();

    let mut scan = Scan {
        repo: origin(&root)
            .and_then(|url| parse_origin_url(&url))
            .map(|repo| repo.full_name()),
        docs: tracked.iter().filter(|path| is_runbook(path)).take(MAX_DOCS).map(|path| path.to_string()).collect(),
        ..Scan::default()
    };
    if scan.repo.is_none() {
        scan.notes.push("origin is not a plain GitHub repository URL".into());
    }

    let mut targets = Targets::default();
    let configs: Vec<&str> = tracked.iter().copied().filter(|path| is_config(path)).collect();
    if configs.len() > MAX_CONFIG_FILES {
        scan.notes.push(format!("only the first {MAX_CONFIG_FILES} of {} CI and deploy files were read", configs.len()));
    }
    for path in configs.into_iter().take(MAX_CONFIG_FILES) {
        let Some(text) = read(&root, path) else {
            scan.notes.push(format!("{path} was not read: missing, linked, too large or not text"));
            continue;
        };
        scan.files.insert(path.into(), hex::encode(Sha256::digest(&text)));
        if path.starts_with(WORKFLOWS) {
            read_workflow(path, &text, &mut scan, &mut targets);
        } else {
            read_config(path, &text, &mut scan, &mut targets);
        }
    }
    scan.targets = targets.finish();
    scan.identifiers.sort();
    scan.identifiers.dedup_by(|a, b| (&a.label, &a.value) == (&b.label, &b.value));
    scan.env = env_contract(&root, deadline, &tracked, &mut scan.notes)?;
    Ok(scan)
}

/// Without a baseline only present-state findings appear.
pub fn drift(root: &Path, baseline: Option<&Files>, now: &Scan, links: &[Link<'_>]) -> Vec<Finding> {
    let mut findings = Vec::new();
    let mut changed = Vec::new();
    if let Some(before) = baseline {
        let paths: BTreeSet<&String> = before.keys().chain(now.files.keys()).collect();
        for path in paths {
            let what = match (before.get(path), now.files.get(path)) {
                (Some(old), Some(new)) if old == new => continue,
                (Some(_), Some(_)) => "changed",
                (None, _) => "was added",
                (_, None) => "was removed or can no longer be read",
            };
            changed.push(path.as_str());
            findings.push(Finding {
                kind: if path.starts_with(WORKFLOWS) { FindingKind::WorkflowChanged } else { FindingKind::DeployConfigChanged },
                subject: path.clone(),
                message: format!("{path} {what} since this entry was saved"),
                evidence: Some(path.clone()),
            });
        }
    }

    if now.env.files.is_empty() && now.env.referenced > 0 {
        findings.push(Finding {
            kind: FindingKind::EnvContractAbsent,
            subject: ".env.op".into(),
            message: format!("source reads {} environment names but no .env.op is tracked", now.env.referenced),
            evidence: None,
        });
    }
    for (name, path) in &now.env.missing {
        findings.push(Finding {
            kind: FindingKind::EnvNameMissing,
            subject: name.clone(),
            message: format!("{name} is read by {path} but not declared in .env.op"),
            evidence: Some(path.clone()),
        });
    }

    let Ok(root) = root.canonicalize() else { return findings };
    let refs = known_refs(&root);
    let repo = now.repo.as_deref();
    for link in links {
        let Some(path) = link_path(link.target, repo, &refs) else { continue };
        if !is_inside(&root, &path) {
            findings.push(Finding {
                kind: FindingKind::LinkBroken,
                subject: link.title.into(),
                message: "the linked file is not in the current checkout".into(),
                evidence: None,
            });
            continue;
        }
        let Some(text) = read(&root, &path) else { continue };
        if let Some(cause) = changed.iter().find(|cause| mentions(&root, &path, &text, cause, repo, &refs)) {
            findings.push(Finding {
                kind: FindingKind::LinkStale,
                subject: link.title.into(),
                message: format!("{path} describes {cause}, which changed since this entry was saved"),
                evidence: Some(path.clone()),
            });
        }
    }
    findings
}

/// Never borrow a parent repository's remote for a nested registered folder.
pub(super) fn origin(root: &Path) -> Option<String> {
    let deadline = Deadline::after(TIMEOUT);
    let top = git(root, deadline, &["rev-parse", "--show-toplevel"]).ok()?;
    if Path::new(top.trim()).canonicalize().ok()? != root.canonicalize().ok()? {
        return None;
    }
    Some(git(root, deadline, &["remote", "get-url", "origin"]).ok()?.trim().to_owned())
}

fn git(root: &Path, deadline: Deadline, args: &[&str]) -> Result<String, ScanError> {
    let output = run_command(local_git_probe(root).args(args), deadline, TIMEOUT).map_err(|error| match error {
        BoundedCommandError::TimedOut => ScanError::TimedOut,
        BoundedCommandError::Io => ScanError::NotACheckout,
    })?;
    if !output.status.success() && !(args[0] == "grep" && output.status.code() == Some(1)) {
        return Err(ScanError::NotACheckout);
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn is_inside(root: &Path, path: &str) -> bool {
    let full = root.join(path);
    full.starts_with(root) && full.canonicalize().is_ok_and(|real| real == full)
}

fn read(root: &Path, path: &str) -> Option<String> {
    let name = file_name(path);
    if (name.starts_with(".env") && name != ".env.op") || !is_inside(root, path) {
        return None;
    }
    let full = root.join(path);
    let meta = full.metadata().ok()?;
    (meta.is_file() && meta.len() <= MAX_FILE_BYTES).then(|| std::fs::read_to_string(full).ok())?
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn is_at(path: &str, tail: &str) -> bool {
    path.strip_suffix(tail).is_some_and(|dir| dir.is_empty() || dir.ends_with('/'))
}

fn is_config(path: &str) -> bool {
    if path.split('/').any(|part| matches!(part, "vendor" | "third_party" | "node_modules")) {
        return false;
    }
    if let Some(name) = path.strip_prefix(WORKFLOWS) {
        return !name.contains('/') && (name.ends_with(".yml") || name.ends_with(".yaml"));
    }
    let name = file_name(path);
    provider_of(path).is_some()
        || matches!(name, "eas.json" | "app.json" | "Fastfile" | "Appfile" | "project.pbxproj")
        || name.starts_with("app.config.")
        || name.starts_with("capacitor.config.")
        || is_at(path, "app/build.gradle")
        || is_at(path, "app/build.gradle.kts")
}

fn provider_of(path: &str) -> Option<&'static str> {
    Some(match file_name(path) {
        "vercel.json" => "vercel",
        "netlify.toml" => "netlify",
        "fly.toml" => "fly",
        "render.yaml" => "render",
        "railway.json" | "railway.toml" => "railway",
        "wrangler.toml" | "wrangler.json" | "wrangler.jsonc" => "cloudflare",
        "firebase.json" => "firebase",
        _ if is_at(path, "supabase/config.toml") => "supabase",
        _ => return None,
    })
}

fn is_runbook(path: &str) -> bool {
    let upper = path.to_ascii_uppercase();
    upper == "README.MD"
        || (upper.starts_with("DOCS/")
            && upper.ends_with(".MD")
            && ["RUNBOOK", "DEPLOY", "RELEASE_PROCESS", "ROLLBACK"].iter().any(|word| file_name(&upper).contains(word)))
}

#[derive(Default)]
struct Targets(BTreeMap<(TargetKind, Option<&'static str>), Target>);

impl Targets {
    fn add(&mut self, kind: TargetKind, provider: Option<&'static str>, status: TargetStatus, path: &str) {
        let target = self.0.entry((kind, provider)).or_insert_with(|| Target {
            kind,
            provider: provider.map(Into::into),
            status,
            evidence: Vec::new(),
        });
        if status == TargetStatus::Detected {
            target.status = status;
        }
        if !target.evidence.iter().any(|seen| seen == path) {
            target.evidence.push(path.into());
        }
    }

    fn finish(self) -> Vec<Target> {
        let known: BTreeSet<TargetKind> = self.0.values().filter(|t| t.provider.is_some()).map(|t| t.kind).collect();
        self.0.into_values().filter(|t| t.provider.is_some() || !known.contains(&t.kind)).collect()
    }
}

const DEPLOY_STEPS: &[(&str, &str, TargetKind)] = &[
    ("vercel-action", "vercel", TargetKind::Web),
    ("vercel deploy", "vercel", TargetKind::Web),
    ("netlify deploy", "netlify", TargetKind::Web),
    ("wrangler deploy", "cloudflare", TargetKind::Web),
    ("wrangler-action", "cloudflare", TargetKind::Web),
    ("flyctl deploy", "fly", TargetKind::Backend),
    ("supabase db push", "supabase", TargetKind::Backend),
    ("upload-testflight-build", "testflight", TargetKind::MobileIos),
    ("upload_to_testflight", "testflight", TargetKind::MobileIos),
    ("upload-google-play", "google_play", TargetKind::MobileAndroid),
    ("npm publish", "npm", TargetKind::Package),
    ("cargo publish", "crates_io", TargetKind::Package),
    ("gh release create", "github_releases", TargetKind::Package),
    ("action-gh-release", "github_releases", TargetKind::Package),
];

fn read_workflow(path: &str, text: &str, scan: &mut Scan, targets: &mut Targets) {
    let Ok(yaml) = serde_yaml::from_str::<serde_yaml::Value>(text) else {
        scan.notes.push(format!("{path} is not valid YAML"));
        scan.workflows.push(Workflow { path: path.into(), name: None, triggers: Vec::new() });
        return;
    };
    let on = &yaml["on"];
    let triggers = if let Some(one) = on.as_str() {
        vec![one.to_owned()]
    } else if let Some(many) = on.as_sequence() {
        many.iter().filter_map(|t| t.as_str().map(Into::into)).collect()
    } else {
        on.as_mapping().into_iter().flat_map(|map| map.keys()).filter_map(|t| t.as_str().map(Into::into)).collect()
    };
    scan.workflows.push(Workflow {
        path: path.into(),
        name: yaml["name"].as_str().filter(|name| is_safe(name)).map(Into::into),
        triggers: triggers.into_iter().filter(|t: &String| is_safe(t)).collect(),
    });
    let mut steps = String::new();
    collect_steps(&yaml["jobs"], &mut steps);
    let steps = steps.replace("\\\n", " ");
    for (step, provider, kind) in DEPLOY_STEPS {
        if steps.contains(step) {
            // These hosts serve sites and APIs alike; the step does not say which.
            let status = if matches!(*provider, "vercel" | "cloudflare") { TargetStatus::Uncertain } else { TargetStatus::Detected };
            targets.add(*kind, Some(provider), status, path);
        }
    }
    static EAS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\beas (?:build|submit)\b(?:[^\n]*?\s(?:--platform|-p)[ =](ios|android|all)\b)?").expect("eas pattern")
    });
    for step in EAS.captures_iter(&steps) {
        let platform = step.get(1).map(|platform| platform.as_str());
        for (kind, name) in [(TargetKind::MobileIos, "ios"), (TargetKind::MobileAndroid, "android")] {
            match platform {
                Some(only) if only == name || only == "all" => targets.add(kind, Some("eas"), TargetStatus::Detected, path),
                Some(_) => {}
                None => targets.add(kind, Some("eas"), TargetStatus::Uncertain, path),
            }
        }
    }
}

fn collect_steps(value: &serde_yaml::Value, steps: &mut String) {
    match value {
        serde_yaml::Value::Sequence(items) => items.iter().for_each(|item| collect_steps(item, steps)),
        serde_yaml::Value::Mapping(map) => {
            for (key, value) in map {
                match (key.as_str(), value.as_str()) {
                    (Some("run" | "uses"), Some(text)) => {
                        for line in text.lines().filter(|line| !line.trim_start().starts_with('#')) {
                            steps.push_str(line);
                            steps.push('\n');
                        }
                    }
                    _ => collect_steps(value, steps),
                }
            }
        }
        _ => {}
    }
}

fn read_config(path: &str, text: &str, scan: &mut Scan, targets: &mut Targets) {
    use TargetKind::{Backend, MobileAndroid, MobileIos, Web};
    use TargetStatus::{Detected, Uncertain};

    let name = file_name(path);
    if let Some(provider) = provider_of(path) {
        let backend = matches!(provider, "fly" | "supabase")
            || path.split('/').any(|part| matches!(part, "backend" | "api" | "server"));
        targets.add(if backend { Backend } else { Web }, Some(provider), Detected, path);
    } else if name == "eas.json" {
        let json: serde_json::Value = serde_json::from_str(text).unwrap_or_default();
        for (kind, platform) in [(MobileIos, "ios"), (MobileAndroid, "android")] {
            let submits = json["submit"].as_object().is_some_and(|all| all.values().any(|profile| profile.get(platform).is_some()));
            targets.add(kind, Some("eas"), if submits { Detected } else { Uncertain }, path);
        }
    } else if name == "project.pbxproj" {
        targets.add(MobileIos, None, Uncertain, path);
    } else if name.starts_with("build.gradle") {
        targets.add(MobileAndroid, None, Uncertain, path);
    } else if name.starts_with("capacitor.config.") || name.starts_with("app.config.") || (name == "app.json" && text.contains("\"expo\"")) {
        targets.add(MobileIos, None, Uncertain, path);
        targets.add(MobileAndroid, None, Uncertain, path);
    } else if name == "Fastfile" {
        for (step, provider, kind) in [
            ("upload_to_testflight", "testflight", MobileIos),
            ("upload_to_play_store", "google_play", MobileAndroid),
        ] {
            if text.lines().any(|line| line.trim_start().starts_with(step)) {
                targets.add(kind, Some(provider), Detected, path);
            }
        }
    }

    static IDENTIFIERS: LazyLock<Vec<(&str, Regex)>> = LazyLock::new(|| {
        let id = r"([A-Za-z][A-Za-z0-9_-]*(?:\.[A-Za-z0-9_-]+)+)";
        [
            ("ios_bundle_id", format!(r#"(?m)(?:^|[\s{{,])(?:"?bundleIdentifier"?\s*:\s*["']|PRODUCT_BUNDLE_IDENTIFIER = "?){id}["';]"#)),
            ("android_package", format!(r#"(?m)(?:^|[\s{{,])(?:"?package"?\s*:\s*|applicationId\s*=?\s*)["']{id}["']"#)),
            ("app_id", format!(r#"(?m)^\s*"?appId"?\s*:\s*["']{id}["']"#)),
            ("eas_project_id", r#"(?m)^\s*"?projectId"?\s*:\s*["']([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})["']"#.into()),
            ("supabase_project_id", r#"(?m)^project_id\s*=\s*"([A-Za-z0-9_-]+)""#.into()),
        ]
        .into_iter()
        .map(|(label, pattern)| (label, Regex::new(&pattern).expect("identifier pattern")))
        .collect()
    });
    for (label, pattern) in IDENTIFIERS.iter() {
        for found in pattern.captures_iter(text).filter(|found| is_safe(&found[1])) {
            scan.identifiers.push(Identifier { label: (*label).into(), value: found[1].into(), source: path.into() });
        }
    }
}

fn is_safe(text: &str) -> bool {
    text.len() <= 200 && !text.contains('\n') && cas_core::secrets::first_secret(text).is_none()
}

const ENV_READS: &str = r#"((process|import\.meta)\.env\.|process\.env\[['"]|environ(\.get\(|\[)['"]|(getenv|Getenv|env::var|env::var_os|[cC]onfigService\.get(<[a-zA-Z]+>)?)\(['"])[A-Z][A-Z0-9_]+"#;

fn is_ambient(name: &str) -> bool {
    matches!(name, "NODE_ENV" | "CI" | "PATH" | "HOME" | "USER" | "SHELL" | "TMPDIR" | "PWD" | "TERM" | "MODE" | "DEV" | "PROD" | "SSR" | "BASE_URL")
        || ["VERCEL_", "GITHUB_", "RUNNER_", "CARGO_"].iter().any(|prefix| name.starts_with(prefix))
        || name == "VERCEL"
}

fn env_contract(root: &Path, deadline: Deadline, tracked: &BTreeSet<&str>, notes: &mut Vec<String>) -> Result<EnvContract, ScanError> {
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new("^[A-Z][A-Z0-9_]*$").expect("name pattern"));

    let mut env = EnvContract::default();
    for path in tracked.iter().filter(|path| file_name(path) == ".env.op") {
        let Some(text) = read(root, path) else {
            notes.push(format!("{path} was not read: missing, linked, too large or not text"));
            continue;
        };
        env.files.push(path.to_string());
        for line in text.lines() {
            // The value is dropped here: it may be a mislabelled secret.
            let key = line.split_once('=').map(|(key, _)| key.trim());
            env.declared.extend(key.filter(|key| NAME.is_match(key)).map(Into::into));
        }
    }

    let mut args = vec!["grep", "-I", "-o", "-z", "-E", "-e", ENV_READS, "--"];
    args.extend(["*.ts", "*.tsx", "*.mts", "*.js", "*.jsx", "*.mjs", "*.cjs", "*.vue", "*.svelte", "*.py", "*.rs", "*.go"]);
    args.extend([":(exclude)*.test.*", ":(exclude)*.spec.*", ":(exclude,glob)**/tests/**", ":(exclude,glob)**/__tests__/**", ":(exclude,glob)**/vendor/**", ":(exclude,glob)**/third_party/**"]);
    let mut readers: BTreeMap<String, String> = BTreeMap::new();
    for (path, hit) in git(root, deadline, &args)?.lines().filter_map(|line| line.split_once('\0')) {
        let name = hit.rsplit(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')).next().unwrap_or_default();
        if !is_ambient(name) {
            readers.entry(name.into()).or_insert_with(|| path.into());
        }
    }
    env.referenced = readers.len();
    if !env.files.is_empty() {
        readers.retain(|name, _| !env.declared.contains(name));
        env.missing = readers;
    }
    Ok(env)
}

fn known_refs(root: &Path) -> Vec<String> {
    let listing = git(root, Deadline::after(TIMEOUT), &["for-each-ref", "--format=%(refname)", "refs/heads", "refs/tags", "refs/remotes"]);
    listing
        .unwrap_or_default()
        .lines()
        .filter_map(|name| {
            let (kind, name) = name.strip_prefix("refs/")?.split_once('/')?;
            Some(if kind == "remotes" { name.split_once('/')?.1 } else { name }.to_owned())
        })
        .collect()
}

fn link_path(target: &str, repo: Option<&str>, refs: &[String]) -> Option<String> {
    let target = target.split(['#', '?']).next()?.replace("%20", " ");
    let Some(rest) = target.strip_prefix("https://github.com/") else {
        let path = target.trim_start_matches("./");
        return (!path.is_empty() && !path.contains(':')).then(|| path.to_owned());
    };
    let (found, rest) = rest.split_once("/blob/")?;
    if !repo.is_some_and(|repo| repo.eq_ignore_ascii_case(found)) {
        return None;
    }
    refs.iter()
        .filter_map(|name| rest.strip_prefix(name.as_str())?.strip_prefix('/'))
        .min_by_key(|path| path.len())
        .or_else(|| rest.split_once('/').map(|(_, path)| path))
        .map(Into::into)
}

fn mentions(root: &Path, doc: &str, text: &str, path: &str, repo: Option<&str>, refs: &[String]) -> bool {
    let name = file_name(path);
    let is_word = |c: char| c.is_alphanumeric() || "_-/".contains(c);
    text.match_indices(name).any(|(at, _)| {
        let mut after = text[at + name.len()..].chars();
        let ends = match after.next() {
            Some('.') => !after.next().is_some_and(is_word),
            next => !next.is_some_and(is_word),
        };
        let start = text[..at].rfind(|c: char| !(is_word(c) || ".@:%".contains(c))).map_or(0, |before| {
            before + text[before..].chars().next().map_or(0, char::len_utf8)
        });
        ends && refers_to(root, doc, &text[start..at + name.len()], path, repo, refs)
    })
}

fn refers_to(root: &Path, doc: &str, reference: &str, path: &str, repo: Option<&str>, refs: &[String]) -> bool {
    if let Some(url) = reference.find("https://") {
        return link_path(&reference[url..], repo, refs).as_deref() == Some(path);
    }
    let reference = reference.rsplit(':').next().unwrap_or(reference);
    if let Some(from_root) = reference.strip_prefix('/') {
        return from_root == path;
    }
    let dir = doc.rsplit_once('/').map_or("", |(dir, _)| dir);
    let beside = resolve(dir, reference);
    if beside.as_deref() == Some(path) {
        return true;
    }
    if beside.is_some_and(|beside| is_inside(root, &beside)) {
        return false;
    }
    let reference = reference.trim_start_matches("./");
    reference == path
        || path.strip_prefix(WORKFLOWS).is_some_and(|name| reference.strip_prefix("workflows/").unwrap_or(reference) == name)
}

fn resolve(dir: &str, reference: &str) -> Option<String> {
    let mut parts: Vec<&str> = dir.split('/').filter(|part| !part.is_empty()).collect();
    for part in reference.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

#[cfg(test)]
#[path = "scan_tests.rs"]
mod tests;
