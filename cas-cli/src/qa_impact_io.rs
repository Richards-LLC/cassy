//! Read-only snapshots and Git/legacy selector boundary for the pure impact engine.
use super::*;
use crate::qa_registry::Registry;
use anyhow::{Context, anyhow, ensure};
use crate::bounded_process::Command;

const LEGACY_SELECTOR_PATH: &str = "scripts/journeys-for-diff.py";

/// Proven catalog/registry drift, distinct from unavailable snapshot inputs.
#[derive(Debug, thiserror::Error)]
#[error(
    "legacy selector returned journey {journey} missing from {registry}; align the catalog and registry"
)]
pub(crate) struct CatalogDrift {
    journey: String,
    registry: String,
}

pub(crate) fn git(repo: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .context("start git for QA impact")?;
    ensure!(
        out.status.success(),
        "git {} failed: {}",
        args.first().unwrap_or(&""),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    String::from_utf8(out.stdout).context("Git paths/output must be UTF-8")
}

pub(crate) fn resolve_ref(repo: &Path, reference: &str) -> Result<String> {
    Ok(git(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{reference}^{{commit}}"),
        ],
    )?
    .trim()
    .to_owned())
}

pub(crate) fn changes_for_diff(repo: &Path, base: &str, head: Option<&str>) -> Result<Vec<Change>> {
    let mut args = vec!["diff", "--name-status", "-z", "-M", base];
    if let Some(head) = head {
        args.push(head);
    }
    args.push("--");
    let text = git(repo, &args)?;
    let mut parts = text.split('\0').filter(|part| !part.is_empty());
    let mut changes = Vec::new();
    while let Some(status) = parts.next() {
        let first = parts
            .next()
            .ok_or_else(|| anyhow!("incomplete git name-status row"))?;
        let (old_file, file) = if status.starts_with(['R', 'C']) {
            (
                Some(first.into()),
                parts
                    .next()
                    .ok_or_else(|| anyhow!("incomplete git rename row"))?,
            )
        } else {
            (None, first)
        };
        changes.push(Change {
            status: status.into(),
            file: file.into(),
            old_file,
        });
    }
    Ok(changes)
}

pub(crate) fn untracked(repo: &Path) -> Result<Vec<Change>> {
    Ok(
        git(repo, &["ls-files", "-z", "--others", "--exclude-standard"])?
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(|path| Change {
                status: "A".into(),
                file: path.into(),
                old_file: None,
            })
            .collect(),
    )
}

/// The prediction cache key's files: Git HEAD, the index and local refs, the
/// registry and its bug families, CODEMAP, the overview, and the legacy catalog
/// and selector. Unstaged source edits and remote-tracking refs (the CODEMAP
/// staleness count) refresh with the next change to one of these. Read without
/// starting Git; `None` when `repo` is not a repository root.
pub(crate) fn prediction_inputs(repo: &Path, registry: &str) -> Option<Vec<std::path::PathBuf>> {
    let dot_git = repo.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else {
        let link = std::fs::read_to_string(&dot_git).ok()?;
        repo.join(link.strip_prefix("gitdir:")?.trim())
    };
    let common = std::fs::read_to_string(git_dir.join("commondir"))
        .map_or_else(|_| git_dir.clone(), |dir| git_dir.join(dir.trim()));
    let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let registry = repo.join(registry);
    let families = registry.parent()?.join("bug-families");
    let mut inputs = vec![
        git_dir.join("HEAD"),
        git_dir.join("index"),
        common.join("packed-refs"),
        common.join("reftable/tables.list"),
    ];
    if let Some(reference) = head.strip_prefix("ref:") {
        inputs.push(common.join(reference.trim()));
    }
    if let Ok(entries) = std::fs::read_dir(&families) {
        let mut entries: Vec<_> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .collect();
        entries.sort();
        inputs.extend(entries);
    }
    inputs.extend([registry, families]);
    inputs.extend(
        [
            ".claude/CODEMAP.md",
            "docs/PRODUCT_OVERVIEW.md",
            "docs/qa/journeys.md",
            LEGACY_SELECTOR_PATH,
        ]
        .map(|path| repo.join(path)),
    );
    Some(inputs)
}

/// The working tree a prediction read: every directory holding a tracked file
/// and each non-directory entry in it. The legacy selector follows imports
/// through working-tree source, so an unstaged edit, or a file added beside
/// tracked ones, must miss. Untracked subdirectories are not walked. `None`
/// while an entry is unsettled or unreadable.
pub(crate) fn tree_stamps(
    repo: &Path,
    tracked: &[&str],
) -> Option<Vec<(std::path::PathBuf, cas_types::fs_stamp::Stamp)>> {
    let mut directories = std::collections::BTreeSet::new();
    for file in tracked {
        let mut path = Path::new(*file);
        while let Some(parent) = path.parent() {
            if !directories.insert(parent) {
                break;
            }
            path = parent;
        }
    }
    let mut paths = Vec::new();
    for directory in directories {
        let directory = repo.join(directory);
        // A deleted directory keeps its missing stamp until it returns.
        if let Ok(entries) = std::fs::read_dir(&directory) {
            for entry in entries {
                let entry = entry.ok()?;
                if !entry.file_type().ok()?.is_dir() {
                    paths.push(entry.path());
                }
            }
        }
        paths.push(directory);
    }
    paths
        .into_iter()
        .map(|path| cas_types::fs_stamp::settled(&path).map(|stamp| (path, stamp)))
        .collect()
}

struct Snapshot<'a> {
    root: &'a Path,
    head: Option<String>,
    paths: Vec<String>,
}
impl<'a> Snapshot<'a> {
    fn new(root: &'a Path, head: Option<&str>) -> Result<Self> {
        let head = head.map(|head| resolve_ref(root, head)).transpose()?;
        let text = match &head {
            Some(head) => git(root, &["ls-tree", "-rz", "--name-only", head])?,
            None => git(root, &["ls-files", "-z", "--cached", "--full-name"])?,
        };
        Ok(Self {
            root,
            head,
            paths: text
                .split('\0')
                .filter(|p| !p.is_empty())
                .map(str::to_owned)
                .collect(),
        })
    }
    fn read(&self, path: &str) -> Result<Option<String>> {
        if let Some(head) = &self.head {
            if !self.paths.iter().any(|p| p == path) {
                return Ok(None);
            }
            return git(self.root, &["show", &format!("{head}:{path}")]).map(Some);
        }
        match std::fs::read_to_string(self.root.join(path)) {
            Ok(text) => Ok(Some(text)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).with_context(|| format!("read {path}")),
        }
    }

    fn registry(&self, path: &str) -> Result<Option<Registry>> {
        if self.head.is_none() {
            // Include new family files in working-tree previews, just like new
            // registry content; committed snapshots use only their own inventory.
            if !self.root.join(path).try_exists()? {
                return Ok(None);
            }
            return crate::qa_registry::load(&self.root.join(path)).map(Some);
        }
        crate::qa_registry::load_with(path, &self.paths, |path| self.read(path))
    }
}

pub(super) fn analyze(
    repo: &Path,
    qa: &QaConfig,
    changes: &[Change],
    base: Option<&str>,
    head: Option<&str>,
) -> Result<Impact> {
    let tree = Snapshot::new(repo, head)?;
    let before = base
        .map(|base| Snapshot::new(repo, Some(base)))
        .transpose()?;
    let registry = tree.registry(&qa.registry.path)?;
    let previous = before
        .as_ref()
        .and_then(|tree| tree.registry(&qa.registry.path).ok().flatten());
    let codemap = tree.read(".claude/CODEMAP.md")?;
    let overview_present = tree.read("docs/PRODUCT_OVERVIEW.md")?.is_some();
    let needs_legacy_selector = registry.is_none()
        || registry.as_ref().is_some_and(|registry| {
            registry.selection == crate::qa_registry::Selection::LegacyCatalog
        });
    let selector_present = needs_legacy_selector
        && tree.paths.iter().any(|path| path == LEGACY_SELECTOR_PATH)
        && tree.read(LEGACY_SELECTOR_PATH)?.is_some();
    let selected = if let Some(registry) = registry
        .as_ref()
        .filter(|r| r.selection == crate::qa_registry::Selection::LegacyCatalog)
    {
        ensure!(
            tree.read("docs/qa/journeys.md")?.is_some(),
            "legacy_catalog selection requires docs/qa/journeys.md"
        );
        ensure!(
            selector_present,
            "legacy_catalog selection requires committed {LEGACY_SELECTOR_PATH}; commit that selector or set selection: globs in {}",
            qa.registry.path
        );
        let paths = changes
            .iter()
            .flat_map(|c| std::iter::once(c.file.clone()).chain(c.old_file.clone()))
            .filter(|path| {
                journey_input(path)
                    && !crate::qa_registry::matches_path(registry.ignore.iter().map(String::as_str), path)
            })
            .collect::<Vec<_>>();
        let ids = catalog_ids(&tree, &paths, base)?;
        for id in &ids {
            if !registry.journeys.iter().any(|j| j.id == *id) {
                return Err(CatalogDrift {
                    journey: id.clone(),
                    registry: qa.registry.path.clone(),
                }
                .into());
            }
        }
        Some(ids.into_iter().collect::<std::collections::BTreeSet<_>>())
    } else {
        None
    };
    let mut report = impact_for_selected_changes(
        registry.as_ref(),
        qa,
        changes,
        codemap.as_deref().unwrap_or(""),
        selected.as_ref(),
    );
    if let Some(registry) = &registry {
        let validation = registry.validate(&tree.paths);
        report.registry.valid = validation.problems.is_empty();
        report.registry.debt_count = validation.debt.len();
        if let (Some(previous), Some(before)) = (&previous, &before) {
            let old = previous.validate(&before.paths);
            report.registry.errors_from_diff = validation
                .problems
                .iter()
                .filter(|p| !old.problems.contains(p))
                .cloned()
                .collect();
        } else if changes
            .iter()
            .any(|c| crate::qa_registry::is_registry_input(&qa.registry.path, &c.file))
        {
            report.registry.errors_from_diff = validation.problems.clone();
        }
        let mut family_files = std::collections::BTreeSet::new();
        let mut family_problems = 0;
        for problem in &validation.problems {
            if let Some(file) = registry.problem_family_file(problem) {
                // The working-tree loader reads absolute paths; name the repo-relative file.
                let file = Path::new(file)
                    .strip_prefix(repo)
                    .unwrap_or(Path::new(file));
                family_files.insert(file.display().to_string());
                family_problems += 1;
            }
        }
        let journey_problems = validation.problems.len() - family_problems;
        if journey_problems > 0 {
            report.warnings.push(format!(
                "Journey registry has {journey_problems} validation problem(s). Run cas qa journeys --check."
            ));
        }
        if family_problems > 0 {
            let shown = family_files
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            let more = match family_files.len().saturating_sub(3) {
                0 => String::new(),
                more => format!(" and {more} more"),
            };
            report.warnings.push(format!(
                "Bug family files have {family_problems} validation problem(s): {shown}{more}. Run cas qa journeys --check."
            ));
        }
    } else if let Some(catalog) = tree.read("docs/qa/journeys.md")? {
        report
            .warnings
            .retain(|w| !w.starts_with("No journey registry:"));
        if selector_present {
            let paths: Vec<String> = changes
                .iter()
                .flat_map(|c| std::iter::once(c.file.clone()).chain(c.old_file.clone()))
                .collect();
            let ids = legacy_ids(&tree, &paths)?;
            report.source = "legacy_catalog".into();
            report.areas.clear();
            report.warnings.push("No journey registry: using the legacy catalog; invariants, traffic and per-file ownership are unavailable. Run cas qa journeys --seed.".into());
            let metadata = legacy_metadata(&catalog);
            for id in ids {
                let journey = metadata
                    .iter()
                    .find(|j| j.id == id)
                    .ok_or_else(|| anyhow!("legacy selector returned unknown journey {id}"))?;
                report.journeys.push(JourneyImpact {
                    id,
                    name: journey.name.clone().unwrap_or_else(|| journey.id.clone()),
                    status: "live".into(),
                    kind: None,
                    main: false,
                    steps: vec![],
                    share_pct: None,
                    basis: None,
                    entry: journey.entry.clone(),
                    env_status: BTreeMap::new(),
                    invariants: vec![],
                    fixtures: vec![],
                    spec: journey.spec.clone(),
                    known_failure: None,
                    matches: vec![],
                    evidence_required: evidence_required(journey, None),
                });
            }
            sort_journeys(&mut report.journeys);
        } else {
            report.warnings.push(format!(
                "Legacy catalog has no committed {LEGACY_SELECTOR_PATH}: impact is by CODEMAP area only. Commit that selector or run cas qa journeys --seed."
            ));
        }
    }
    let mut warnings = Vec::new();
    if !overview_present {
        warnings.push("PRODUCT_OVERVIEW.md is missing: journeys have no product context. Run the project-overview skill.".into());
    }
    if codemap.is_none() {
        warnings.push(
            "CODEMAP.md is missing: unowned files have no area label. Run the codemap skill."
                .into(),
        );
    } else {
        // GH #1340: the freshness source `cas codemap status` and
        // `cas qa journeys --status` use: committed history after the CODEMAP
        // commit on the measured ref, so neither that commit's own files nor
        // untracked checkout debris count as drift.
        use crate::hooks::handlers::handlers_events::{codemap, docs_freshness::Measurement};
        let measurement = match &tree.head {
            Some(head) => Measurement {
                root: repo.to_path_buf(),
                store: repo.join(".cas"),
                reference: head.clone(),
            },
            // A linked worktree's shared store names its task's integration ref.
            None => Measurement::at(
                repo,
                &crate::store::detect::find_cas_root_ignoring_env(repo)
                    .unwrap_or_else(|_| repo.join(".cas")),
            ),
        };
        let count = codemap::evaluate_codemap_at(&measurement)
            .and_then(|evaluation| evaluation.structural_change_count());
        if let (Some(count @ 1..), Some(last)) =
            (count, measurement.last_commit(".claude/CODEMAP.md"))
        {
            warnings.push(format!("CODEMAP is stale ({count} structural changes since {last}): unowned files may be mislabelled."));
        }
    }
    warnings.append(&mut report.warnings);
    report.warnings = warnings;
    report.upkeep = upkeep(changes, &report, registry.as_ref());
    Ok(report)
}

// The registry engine launches no processes. Legacy compatibility deliberately
// reuses the project's existing Python selector at this one adapter boundary.
fn legacy_ids(tree: &Snapshot<'_>, paths: &[String]) -> Result<Vec<String>> {
    let surface: Vec<String> = paths
        .iter()
        .filter(|p| !crate::qa_pass::is_non_surface_path(p))
        .cloned()
        .collect();
    catalog_ids(tree, &surface, None)
}

fn catalog_ids(tree: &Snapshot<'_>, paths: &[String], base: Option<&str>) -> Result<Vec<String>> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    if let Some(head) = &tree.head {
        return crate::qa_evidence::journeys::journeys_for_paths_at_with_base(
            tree.root, head, paths, base,
        )
        .map_err(|e| anyhow!(e));
    }
    let mut command = Command::new("python3");
    command
        .arg(tree.root.join("scripts/journeys-for-diff.py"))
        .arg("--paths")
        .args(paths)
        .env("CAS_JOURNEYS_ROOT", tree.root)
        .env_remove("CAS_JOURNEYS_HEAD")
        .env_remove("CAS_JOURNEYS_BASE")
        .current_dir(tree.root);
    if let Some(base) = base {
        command.env("CAS_JOURNEYS_BASE", base);
    }
    let output = command.output().context("start legacy journey selector")?;
    ensure!(
        output.status.success(),
        "legacy journey selector failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).context("legacy selector must emit JSON")?;
    let rows = value["journeys"]
        .as_array()
        .ok_or_else(|| anyhow!("legacy selector JSON has no journeys array"))?;
    rows.iter()
        .map(|row| {
            row["id"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| anyhow!("legacy selector journey has no id"))
        })
        .collect()
}

fn legacy_metadata(text: &str) -> Vec<crate::qa_registry::Journey> {
    let mut journeys = Vec::new();
    for line in text.lines() {
        if let Some(heading) = line.strip_prefix("### ") {
            if let Some((id, name)) = heading.split_once(" · ") {
                journeys.push(crate::qa_registry::Journey {
                    id: id.trim().into(),
                    name: Some(name.trim().into()),
                    status: "live".into(),
                    ..Default::default()
                });
            }
        } else if let Some(journey) = journeys.last_mut() {
            let quoted = || line.split('`').nth(1).map(str::to_owned);
            if let Some(entry) = line.strip_prefix("- **Entry:** ") {
                journey.entry = Some(Entry {
                    url: quoted().unwrap_or_else(|| entry.into()),
                    trigger: "legacy catalog entry".into(),
                });
            } else if line.starts_with("- **Suite:** ") {
                journey.spec = quoted();
            }
        }
    }
    journeys
}

/// Registry upkeep facts for impact reports; the lane lint enforces them
/// (cas-4b33). CODEMAP and PRODUCT_OVERVIEW are regenerated at release prep.
fn upkeep(changes: &[Change], report: &Impact, registry: Option<&Registry>) -> Upkeep {
    let mut upkeep = Upkeep::default();
    if registry.is_some() {
        upkeep.registry.reasons.extend(
            report
                .registry
                .errors_from_diff
                .iter()
                .map(|p| format!("{}: {}", p.subject, p.message)),
        );
        for path in &report.unowned {
            if path.surface
                && changes
                    .iter()
                    .any(|c| c.file == path.file && c.status.starts_with(['A', 'R']))
            {
                upkeep
                    .registry
                    .reasons
                    .push(format!("unowned new surface {}", path.file));
            }
        }
    }
    upkeep.registry.reasons.sort();
    upkeep.registry.reasons.dedup();
    upkeep.registry.required = !upkeep.registry.reasons.is_empty();
    upkeep
}
