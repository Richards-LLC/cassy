//! Versioned journey impact reports. Registry matching itself has no I/O.

use crate::{
    config::QaConfig,
    qa_registry::{Entry, EnvironmentStatus, Problem},
};
use anyhow::Result;
use serde::Serialize;
use std::{collections::BTreeMap, path::Path};

/// Read failures have a distinct CLI exit code without bypassing normal teardown.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ReadError(pub String);

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct UsageError(pub String);

#[derive(Debug, Clone)]
pub struct Change {
    pub status: String,
    pub file: String,
    pub old_file: Option<String>,
}

impl Change {
    pub fn modified(file: impl Into<String>) -> Self {
        Self {
            status: "M".into(),
            file: file.into(),
            old_file: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Impact {
    pub version: u32,
    pub source: String,
    pub registry: RegistryInfo,
    pub journeys: Vec<JourneyImpact>,
    pub areas: Vec<Area>,
    pub unowned: Vec<Unowned>,
    pub ignored: Vec<String>,
    pub upkeep: Upkeep,
    pub warnings: Vec<String>,
    /// GH #1346: the registry's QA safety policy, when declared.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub safety: Option<crate::qa_registry::Safety>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RegistryInfo {
    pub path: String,
    pub present: bool,
    pub valid: bool,
    pub errors_from_diff: Vec<Problem>,
    pub debt_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct JourneyImpact {
    pub id: String,
    pub name: String,
    pub status: String,
    pub kind: Option<String>,
    /// Declared in the registry's `main_journeys`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub main: bool,
    /// The registry's steps, read in process; the batch walk names one state per step.
    #[serde(skip)]
    pub steps: Vec<String>,
    pub share_pct: Option<f64>,
    pub basis: Option<String>,
    pub entry: Option<Entry>,
    pub env_status: BTreeMap<String, EnvironmentStatus>,
    pub invariants: Vec<InvariantImpact>,
    pub fixtures: Vec<String>,
    pub spec: Option<String>,
    pub known_failure: Option<String>,
    pub matches: Vec<Match>,
    pub evidence_required: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct InvariantImpact {
    pub id: String,
    pub statement: String,
    pub check: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Match {
    pub file: String,
    pub glob: String,
    pub via: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct CodemapLabel {
    pub prefix: String,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Area {
    pub prefix: String,
    pub summary: String,
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Unowned {
    pub file: String,
    pub surface: bool,
    pub codemap: Option<CodemapLabel>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Upkeep {
    pub registry: UpkeepItem,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct UpkeepItem {
    pub required: bool,
    pub reasons: Vec<String>,
}

#[path = "qa_impact_io.rs"]
pub mod io;

pub fn analyze(
    repo: &Path,
    qa: &QaConfig,
    changes: &[Change],
    base: Option<&str>,
    head: Option<&str>,
) -> Result<Impact> {
    io::analyze(repo, qa, changes, base, head)
}

/// Pure registry/glob pass. Filesystem and legacy-selector adapters enrich this report.
pub fn impact_for_changes(
    registry: Option<&crate::qa_registry::Registry>,
    qa: &QaConfig,
    changes: &[Change],
    codemap: &str,
) -> Impact {
    impact_for_selected_changes(registry, qa, changes, codemap, None)
}

fn journey_input(path: &str) -> bool {
    // Test-side suites and shared inputs still carry explicit journey coverage.
    !crate::qa_pass::fixture_directory(&path.to_ascii_lowercase())
}

/// Selection never grants ownership. Some(empty) authoritatively selects none.
fn impact_for_selected_changes(
    registry: Option<&crate::qa_registry::Registry>,
    qa: &QaConfig,
    changes: &[Change],
    codemap: &str,
    selected: Option<&std::collections::BTreeSet<String>>,
) -> Impact {
    use crate::qa_registry::matches_path;
    use std::collections::{BTreeMap, BTreeSet};
    let mut report = Impact {
        version: 1,
        source: if registry.is_some() {
            "registry"
        } else {
            "codemap_fallback"
        }
        .into(),
        registry: RegistryInfo {
            path: qa.registry.path.clone(),
            present: registry.is_some(),
            valid: false,
            errors_from_diff: vec![],
            debt_count: 0,
        },
        journeys: vec![],
        areas: vec![],
        unowned: vec![],
        ignored: vec![],
        upkeep: Upkeep::default(),
        warnings: vec![],
        safety: registry.and_then(|r| r.safety.clone()),
    };
    let labels = codemap_labels(codemap);
    let files: BTreeSet<&str> = changes
        .iter()
        .flat_map(|change| std::iter::once(change.file.as_str()).chain(change.old_file.as_deref()))
        .collect();
    let mut remaining = Vec::new();
    for file in files {
        if registry.is_some_and(|r| {
            !journey_input(file) || matches_path(r.ignore.iter().map(String::as_str), file)
        }) {
            report.ignored.push(file.to_owned());
        } else {
            remaining.push(file);
        }
    }
    let mut owned = BTreeSet::new();
    if let Some(registry) = registry {
        for journey in &registry.journeys {
            // Only an emitted journey can account for a file in the manifest.
            // Semantic selection may exclude every registry owner (cas-3b77).
            if selected.is_some_and(|ids| !ids.contains(&journey.id)) {
                continue;
            }
            let mut patterns: Vec<(&str, String)> = journey
                .owners
                .globs()
                .into_iter()
                .map(|glob| (glob, "owners".into()))
                .collect();
            for name in &journey.owner_groups {
                if let Some(group) = registry.owner_groups.get(name) {
                    patterns.extend(
                        group
                            .globs
                            .iter()
                            .map(|glob| (glob.as_str(), format!("owner_groups.{name}"))),
                    );
                }
            }
            let mut matches = Vec::new();
            for file in &remaining {
                if !matches_path(patterns.iter().map(|(glob, _)| *glob), file) {
                    continue;
                }
                owned.insert(*file);
                for (glob, via) in &patterns {
                    if !glob.starts_with('!') && matches_path([*glob], file) {
                        matches.push(Match {
                            file: (*file).into(),
                            glob: (*glob).into(),
                            via: via.clone(),
                        });
                    }
                }
            }
            if selected.is_none() && matches.is_empty() {
                continue;
            }
            let invariants = journey
                .invariants
                .iter()
                .filter_map(|id| {
                    registry.invariants.get(id).map(|inv| InvariantImpact {
                        id: id.clone(),
                        statement: inv.statement.clone(),
                        check: inv.check.clone(),
                    })
                })
                .collect();
            report.journeys.push(JourneyImpact {
                id: journey.id.clone(),
                name: journey.name.clone().unwrap_or_else(|| journey.id.clone()),
                status: journey.status.clone(),
                kind: journey.kind.clone(),
                main: registry.main_journeys.contains(&journey.id),
                steps: journey.steps.clone(),
                share_pct: journey
                    .traffic
                    .as_ref()
                    .and_then(|t| t.share_pct)
                    .filter(|n| n.is_finite()),
                basis: journey.traffic.as_ref().map(|t| t.basis.clone()),
                entry: journey.entry.clone(),
                env_status: journey.env_status.clone(),
                invariants,
                fixtures: journey.fixtures.clone(),
                // GH #1344: a planned spec is not a file a reviewer can open.
                spec: journey
                    .spec
                    .clone()
                    .filter(|_| journey.spec_status.as_deref() != Some("planned")),
                known_failure: journey.known_failure.clone(),
                matches,
                evidence_required: evidence_required(journey, report.safety.as_ref()),
            });
        }
        let seeded = registry.journeys.iter().filter(|j| j.seeded).count();
        if seeded > 0 {
            report.warnings.push(format!(
                "Registry has {seeded} seeded (unreviewed) journeys."
            ));
        }
    } else {
        report.warnings.push(
            "No journey registry: impact is by CODEMAP area only. Run cas qa journeys --seed."
                .into(),
        );
    }
    let surfaces: Vec<&str> = registry
        .map(|r| r.effective_surfaces(qa))
        .unwrap_or_else(|| {
            qa.user_facing_paths
                .iter()
                .chain(&qa.api_paths)
                .map(String::as_str)
                .collect()
        });
    let mut areas: BTreeMap<String, Area> = BTreeMap::new();
    for file in remaining {
        if owned.contains(file) {
            continue;
        }
        let label = labels
            .iter()
            .filter(|label| contains_path(&label.prefix, file))
            .max_by_key(|label| label.prefix.len())
            .cloned();
        if registry.is_none() {
            let label = label.clone().unwrap_or(CodemapLabel {
                prefix: String::new(),
                summary: "Unmapped files".into(),
            });
            areas
                .entry(label.prefix.clone())
                .or_insert_with(|| Area {
                    prefix: label.prefix,
                    summary: label.summary,
                    files: vec![],
                })
                .files
                .push(file.into());
        }
        report.unowned.push(Unowned {
            file: file.into(),
            surface: !crate::qa_pass::is_non_surface_path(file)
                && matches_path(surfaces.iter().copied(), file),
            codemap: label,
        });
    }
    if registry.is_none() {
        report.areas = areas.into_values().collect();
        report.areas.sort_by(|a, b| {
            b.files
                .len()
                .cmp(&a.files.len())
                .then_with(|| a.prefix.cmp(&b.prefix))
        });
    }
    sort_journeys(&mut report.journeys);
    report
}

fn sort_journeys(journeys: &mut [JourneyImpact]) {
    let rank = |status: &str| match status {
        "live" => 0,
        "dark" => 1,
        "dead" => 2,
        _ => 3,
    };
    journeys.sort_by(|a, b| {
        rank(&a.status)
            .cmp(&rank(&b.status))
            .then_with(|| match (a.share_pct, b.share_pct) {
                (Some(a), Some(b)) => b.total_cmp(&a),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            })
            .then_with(|| a.id.cmp(&b.id))
    });
}

fn evidence_required(
    journey: &crate::qa_registry::Journey,
    safety: Option<&crate::qa_registry::Safety>,
) -> String {
    let evidence = walk_evidence(journey, safety);
    match (journey.spec_status.as_deref(), &journey.spec) {
        (Some("planned"), Some(spec)) if journey.status != "dead" => {
            format!("{evidence}; spec {spec} is planned, not written: no automated coverage yet")
        }
        _ => evidence,
    }
}

fn walk_evidence(
    journey: &crate::qa_registry::Journey,
    safety: Option<&crate::qa_registry::Safety>,
) -> String {
    let entry = journey
        .entry
        .as_ref()
        .map(|e| e.url.as_str())
        .unwrap_or("<entry not declared>");
    let invariants = if journey.invariants.is_empty() {
        "<no invariants declared>".into()
    } else {
        journey.invariants.join(", ")
    };
    let fixtures = if journey.fixtures.is_empty() {
        "none declared".into()
    } else {
        journey.fixtures.join(", ")
    };
    match (journey.status.as_str(), safety) {
        ("dark", _) => "prove it stays unreachable".into(),
        ("dead", _) => "none (NOT A ROUTE)".into(),
        (_, Some(safety)) if safety.fixture_only() => format!(
            "walk {entry} against stubs; prove zero non-loopback requests; check {invariants} on the stubbed responses; fixtures: {fixtures}"
        ),
        (_, Some(safety)) if safety.mode == "production-read-back" => format!(
            "walk {entry} on production with a fresh persona; read back {invariants} from the system of record without writing; fixtures: {fixtures}"
        ),
        _ => format!(
            "walk {entry} on staging with a fresh persona; read back {invariants} from the system of record; fixtures: {fixtures}"
        ),
    }
}

fn contains_path(prefix: &str, file: &str) -> bool {
    file == prefix
        || file
            .strip_prefix(prefix)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

/// Read the literal path entries in both common CODEMAP bullet formats.
pub fn codemap_labels(text: &str) -> Vec<CodemapLabel> {
    let mut labels = BTreeMap::new();
    for line in text.lines() {
        let Some((paths, summary)) = line.split_once(" — ").or_else(|| line.split_once(" - "))
        else {
            continue;
        };
        let quoted: Vec<&str> = paths
            .split('`')
            .enumerate()
            .filter_map(|(i, part)| (i % 2 == 1).then_some(part))
            .collect();
        let paths = if quoted.is_empty() {
            vec![paths.trim().trim_start_matches(['-', '*']).trim()]
        } else {
            quoted
        };
        for path in paths {
            let prefix = path.trim_start_matches("./").trim_end_matches('/');
            if prefix.is_empty() || prefix.contains(['*', '?']) || prefix.contains(' ') {
                continue;
            }
            labels.insert(prefix.to_owned(), summary.trim().to_owned());
        }
    }
    labels
        .into_iter()
        .map(|(prefix, summary)| CodemapLabel { prefix, summary })
        .collect()
}

/// Predict journeys from paths named in the task, shared by task create, show,
/// start and ledger init.
pub fn predicted(repo: &Path, qa: &QaConfig, task: &cas_types::Task) -> Result<Impact> {
    cached_prediction(repo, qa, task, |scope, tracked| {
        predict_uncached(repo, qa, scope, tracked)
    })
}

/// Bounds the predictions a long-lived server keeps.
const PREDICTION_CACHE_ENTRIES: usize = 32;

#[derive(PartialEq, Eq)]
struct PredictionKey {
    repo: std::path::PathBuf,
    /// The task's scope text and work target, and the QA config.
    identity: String,
    /// HEAD, index, refs and the QA metadata files the prediction reads.
    stamps: Vec<cas_types::fs_stamp::Stamp>,
}

struct Prediction {
    key: PredictionKey,
    /// The working tree the legacy selector reads; see `io::tree_stamps`.
    tree: Vec<(std::path::PathBuf, cas_types::fs_stamp::Stamp)>,
    impact: Impact,
}

static PREDICTIONS: std::sync::Mutex<Vec<Prediction>> = std::sync::Mutex::new(Vec::new());

/// cas-3a2b: task show and start each recomputed the prediction, 13-18 s with
/// the legacy Python selector. A hit needs the same repository, task scope,
/// work target and QA config, and unchanged, settled inputs and working tree;
/// an input written in the last two seconds skips the cache. Delivered impact
/// never comes from here: it is `analyze` at an exact committed head.
fn cached_prediction(
    repo: &Path,
    qa: &QaConfig,
    task: &cas_types::Task,
    compute: impl FnOnce(&str, &[&str]) -> Result<Impact>,
) -> Result<Impact> {
    use cas_types::fs_stamp::settled;
    let scope = scope_text(task);
    // Stamp before computing, so an input written during the compute misses next time.
    let key = io::prediction_inputs(repo, &qa.registry.path)
        .and_then(|inputs| {
            inputs
                .iter()
                .map(|path| settled(path))
                .collect::<Option<Vec<_>>>()
        })
        .map(|stamps| PredictionKey {
            repo: repo.to_path_buf(),
            // The target is identity, not a path the scope names.
            identity: format!("{scope}\0{:?}\0{qa:?}", task.deliverables.work_target),
            stamps,
        });
    let lock = || {
        PREDICTIONS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    if let Some(key) = &key {
        let mut cache = lock();
        if let Some(index) = cache.iter().position(|seen| {
            seen.key == *key
                && seen
                    .tree
                    .iter()
                    .all(|(path, stamp)| settled(path) == Some(*stamp))
        }) {
            let entry = cache.remove(index);
            let impact = entry.impact.clone();
            cache.push(entry);
            return Ok(impact);
        }
    }
    let tracked = io::git(repo, &["ls-files", "-z", "--cached", "--full-name"])?;
    let tracked: Vec<&str> = tracked
        .split('\0')
        .filter(|file| !file.is_empty())
        .collect();
    let tree = key
        .as_ref()
        .and_then(|_| io::tree_stamps(repo, tracked.as_slice()));
    let impact = compute(scope.as_str(), tracked.as_slice())?;
    if let (Some(key), Some(tree)) = (key, tree) {
        let mut cache = lock();
        cache.retain(|seen| seen.key != key);
        if cache.len() >= PREDICTION_CACHE_ENTRIES {
            cache.remove(0);
        }
        cache.push(Prediction {
            key,
            tree,
            impact: impact.clone(),
        });
    }
    Ok(impact)
}

/// The text a task's paths are read from: title, description, design and
/// proof targets.
pub fn scope_text(task: &cas_types::Task) -> String {
    format!(
        "{}\n{}\n{}\n{}",
        task.title,
        task.description,
        task.design,
        task.proof_targets.join("\n")
    )
}

/// The words of `scope` written like a path, without quoting or a `:line`.
pub fn named_paths(scope: &str) -> std::collections::BTreeSet<&str> {
    scope
        .split_whitespace()
        .map(|word| {
            let path =
                word.trim_matches(|c: char| matches!(c, '`' | '\'' | '"' | '(' | ')' | ',' | ';'));
            path.split(':')
                .next()
                .unwrap_or(path)
                .trim_start_matches("./")
        })
        .filter(|path| path.contains('/') || path.contains('.'))
        .collect()
}

fn predict_uncached(repo: &Path, qa: &QaConfig, scope: &str, tracked: &[&str]) -> Result<Impact> {
    let named = named_paths(scope);
    let mut paths = std::collections::BTreeSet::new();
    for path in named {
        // Compile each named filter once, not once per tracked file.
        let directory = format!("{}/", path.trim_end_matches('/'));
        let matches = crate::qa_registry::path_matcher(path);
        paths.extend(
            tracked
                .iter()
                .filter(|file| **file == path || file.starts_with(&directory) || matches(**file))
                .map(|file| (*file).to_owned()),
        );
    }
    let changes: Vec<_> = paths.into_iter().map(Change::modified).collect();
    analyze(repo, qa, &changes, None, None)
}

#[cfg(test)]
#[path = "qa_impact_tests.rs"]
mod tests;
