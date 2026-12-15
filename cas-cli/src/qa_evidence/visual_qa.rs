//! Visual-QA report checks: a strict run's pass and provenance, the batch
//! sweep and journey captures, and the scoped comparison of a delivered
//! build's findings with its base build's.

use super::*;

/// The report a visual-QA script writes (`visual-qa.json`). A bundle's
/// `visual_qa_status` is only a claim; this is the run's own record.
#[derive(Debug, Deserialize)]
struct VisualQaRun {
    /// Every unsuppressed finding, as visual-qa.mjs records it (type, rule,
    /// semantic/text geometry or legacy selector, url, scheme, viewport). A scoped comparison
    /// needs it; the pass check does not.
    #[serde(default)]
    findings: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    status: String,
    #[serde(default, rename = "generatedAt")]
    generated_at: String,
    #[serde(default)]
    urls: Vec<String>,
    #[serde(default)]
    input: String,
    #[serde(default, rename = "totalIssues")]
    total_issues: Option<usize>,
    #[serde(default, rename = "validRenders")]
    valid_renders: Option<usize>,
    #[serde(default)]
    renders: Vec<VisualQaRender>,
    #[serde(default)]
    screenshots: Vec<VisualQaScreenshot>,
    #[serde(default)]
    build: Option<VisualQaBuild>,
    #[serde(default, rename = "observedAssets")]
    observed_assets: Option<VisualQaAssets>,
    /// Older canonical reports omit this field, so only an explicit `false`
    /// is refused there. A single-source report must record `true`.
    #[serde(default)]
    strict: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct VisualQaScreenshot {
    path: String,
    #[serde(default)]
    url: String,
    state: Option<String>,
    #[serde(default)]
    sha256: String,
    #[serde(default, rename = "templateBuild")]
    template_build: Option<serde_json::Value>,
    #[serde(default)]
    scheme: Option<String>,
    /// The runner's `{name, width, height}`; read leniently, since only the matrix check needs it.
    #[serde(default)]
    viewport: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct VisualQaBuild {
    revision: String,
    sha256: String,
    assets: VisualQaAssets,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct VisualQaAssets {
    index: String,
    main: String,
}

fn is_sha256(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn check_template_builds(run: &VisualQaRun, report: &Path, revision: &str, repo: &Path, registry_path: &str) -> Result<(), String> {
    if run.screenshots.iter().any(|shot| shot.template_build.is_some()) {
        let route = |url: &str| url::Url::parse(url).map(|url| url.path().to_owned())
            .unwrap_or_else(|_| url.split(['?', '#']).next().unwrap_or(url).to_owned());
        let templates = git(repo, &["show", &format!("{revision}:{registry_path}")])
            .and_then(|text| crate::qa_registry::parse(&text).ok())
            .map(|registry| registry.journeys.into_iter()
                .filter(|journey| journey.status == "live" && matches!(journey.kind.as_deref(), Some("email" | "notification")))
                .filter_map(|journey| journey.entry.map(|entry| route(&entry.url)))
                .collect::<Vec<_>>()).unwrap_or_default();
        for shot in &run.screenshots {
            let Some(binding) = &shot.template_build else { continue };
            let path = route(&shot.url);
            if !templates.contains(&path) || binding.get("path").and_then(|value| value.as_str()) != Some(path.as_str()) {
                return Err(format!("BATCH_TEMPLATE_SCOPE_MISMATCH {}: {}", report.display(), shot.url));
            }
        }
    }
    Ok(())
}

pub(crate) fn check_batch_template_scope(dir: &Path, revision: &str, repo: &Path, registry_path: &str) -> Result<(), String> {
    let Ok(dir) = dir.canonicalize() else { return Ok(()) };
    let Ok(report) = resolve_bundle_file(&dir, "visual_qa_json", BATCH_VISUAL_REPORT) else { return Ok(()) };
    let Ok(run) = read_visual_qa_run(&report, "Batch template scope") else { return Ok(()) };
    check_template_builds(&run, &report, revision, repo, registry_path)
}

fn check_visual_build(run: &VisualQaRun, report: &Path, revision: &str, repo: &Path, registry_path: &str) -> Result<(), String> {
    if run.strict != Some(true) {
        return Err(format!("{} was not recorded with --strict", report.display()));
    }
    check_template_builds(run, report, revision, repo, registry_path)?;
    if run.build.is_none() && !run.screenshots.is_empty()
        && run.screenshots.iter().all(|shot| shot.template_build.is_some()) {
        return Ok(());
    }
    if !run.build.as_ref().is_some_and(|build| {
        build.revision == revision
            && is_sha256(&build.sha256)
            && is_sha256(&build.assets.index)
            && is_sha256(&build.assets.main)
            && run.observed_assets.as_ref() == Some(&build.assets)
    }) {
        return Err(format!("{} does not bind the browser's entry assets to the receipt for {revision}", report.display()));
    }
    Ok(())
}

pub(crate) struct BatchVisualCapture {
    pub path: PathBuf,
    pub cell: String,
    pub sha256: String,
    /// The journey state the frame shows; `None` for a page at rest.
    pub state: Option<String>,
    pub scheme: String,
    pub viewport: Option<(u64, u64)>,
}

/// A batch walk's sweep: the reports that passed, its frames, and where it ran.
pub(crate) struct BatchSweep {
    pub reports: Vec<PathBuf>,
    pub captures: Vec<BatchVisualCapture>,
    /// The origins the runner opened and the build it read from them. Two sweeps of one
    /// served candidate carry equal values.
    pub served: String,
    pub template_only: bool,
}

/// Where a batch walk's sweep report sits, relative to its ledger.
pub(crate) const BATCH_VISUAL_REPORT: &str = "visual-qa/visual-qa.json";
/// The sweep flags that record what `check_visual_build` requires of that report.
pub(crate) const BATCH_SWEEP_FLAGS: &str = "--strict --require-build";
/// The agreed batch matrix: the runner is invoked with these viewports and schemes, and
/// `missing_frame` requires a frame at each.
pub(crate) const BATCH_SWEEP_VIEWPORTS: [(u64, u64); 3] = [(320, 568), (390, 844), (1440, 900)];
pub(crate) const BATCH_SWEEP_SCHEMES: [&str; 2] = ["light", "dark"];

/// The matrix as the walk fields state it, `320x568,390x844,1440x900/light,dark`.
pub(crate) fn batch_matrix() -> String {
    let viewports: Vec<String> = BATCH_SWEEP_VIEWPORTS.iter().map(|(width, height)| format!("{width}x{height}")).collect();
    format!("{}/{}", viewports.join(","), BATCH_SWEEP_SCHEMES.join(","))
}

/// The journey state a walk names for step `step` of a registry journey.
pub(crate) fn walk_state(step: usize) -> String {
    format!("step-{step}")
}

/// The first frame of the matrix that `captures` lack or hold unreadable, for each of `states`.
pub(crate) fn missing_frame(captures: &[BatchVisualCapture], states: &[Option<String>]) -> Option<String> {
    states.iter().find_map(|state| {
        BATCH_SWEEP_VIEWPORTS.iter().find_map(|&(width, height)| BATCH_SWEEP_SCHEMES.iter().find_map(|scheme| {
            let seen = captures.iter().any(|shot| {
                shot.state == *state
                    && shot.scheme == *scheme
                    && shot.viewport == Some((width, height))
                    && crate::qa_ledger::capture_matches(&shot.path, &shot.sha256)
            });
            (!seen).then(|| format!("{}{width}x{height} {scheme}", state.as_ref().map_or_else(String::new, |name| format!("[{name}] "))))
        }))
    })
}

pub(crate) fn batch_visual_evidence(
    dir: &Path,
    not_before: i64,
    head: &str,
    base: Option<&str>,
    repo: &Path,
    registry_path: &str,
) -> Result<BatchSweep, String> {
    let dir = dir.canonicalize().map_err(|error| error.to_string())?;
    let report = resolve_bundle_file(&dir, "visual_qa_json", BATCH_VISUAL_REPORT)
        .map_err(|refusal| refusal.problem)?;
    let claim = "Batch visual QA";
    let run = read_visual_qa_run(&report, claim)?;
    check_visual_build(&run, &report, head, repo, registry_path)?;
    let targets = check_run_provenance(&run, &report, claim, Some((not_before, head)), None)?;
    let mut reports = vec![report.clone()];
    if let Err(pass_error) = check_passing_visual_qa(&run, &report, claim) {
        let base = base.ok_or("cannot measure the scoped visual baseline commit")?;
        let baseline = resolve_bundle_file(&dir, "visual_qa_baseline_json", "visual-qa-baseline/visual-qa.json")
            .map_err(|_| pass_error)?;
        if baseline == report {
            return Err("the scoped baseline must be a separate run of the base build".into());
        }
        let base_run = read_visual_qa_run(&baseline, claim)?;
        check_visual_build(&base_run, &baseline, base, repo, registry_path)?;
        let base_targets = check_run_provenance(&base_run, &baseline, claim, None, None)?;
        compare_visual_qa_runs(&run, &base_run, &report, &baseline, &targets, &base_targets, claim)?;
        reports.push(baseline);
    }
    let sweep_dir = report.parent().ok_or("visual report has no parent directory")?;
    let origins: std::collections::BTreeSet<String> = targets.iter().filter_map(|target| url_origin(target)).collect();
    let served = format!("{origins:?} {:?}", run.build);
    let template_only = !run.screenshots.is_empty() && run.screenshots.iter().all(|shot| shot.template_build.is_some());
    let captures = run.screenshots.into_iter().filter_map(|shot| {
        let page = url::Url::parse(&shot.url).ok()?;
        let origin = url_origin(&shot.url)?;
        if !is_sha256(&shot.sha256) || !targets.iter().any(|target| url_origin(target).as_deref() == Some(origin.as_str())) {
            return None;
        }
        let mut cell = visual_qa_page(page.as_str());
        if let Some(fragment) = page.fragment() {
            cell.push('#');
            cell.push_str(fragment);
        }
        if let Some(state) = &shot.state {
            cell = format!("{cell} [{state}]");
        }
        let path = resolve_bundle_file(sweep_dir, "visual screenshot", &shot.path).ok()?;
        let size = |key: &str| shot.viewport.get(key).and_then(serde_json::Value::as_u64);
        Some(BatchVisualCapture {
            path,
            cell,
            sha256: shot.sha256,
            state: shot.state,
            scheme: shot.scheme.unwrap_or_default(),
            viewport: size("width").zip(size("height")),
        })
    }).collect();
    Ok(BatchSweep { reports, captures, served, template_only })
}

/// The defect this delivery's own strict sweep of `head` recorded, unless a scoped baseline
/// shows it predates the delivery. Missing, stale or unreadable evidence is no failure:
/// under `qa.visual_gate=release` the release walk owns it.
pub(crate) fn batch_visual_failure(
    dir: &Path,
    head: &str,
    base: Option<&str>,
    repo: &Path,
    registry_path: &str,
) -> Option<String> {
    let claim = "Batch visual QA";
    let dir = dir.canonicalize().ok()?;
    let report = resolve_bundle_file(&dir, "visual_qa_json", BATCH_VISUAL_REPORT).ok()?;
    let run = read_visual_qa_run(&report, claim).ok()?;
    check_visual_build(&run, &report, head, repo, registry_path).ok()?;
    let targets = check_run_provenance(&run, &report, claim, None, None).ok()?;
    let failure = check_passing_visual_qa(&run, &report, claim).err()?;
    let predates = base.is_some_and(|base| {
        (|| {
            let baseline = resolve_bundle_file(&dir, "visual_qa_baseline_json", "visual-qa-baseline/visual-qa.json").ok()
                .filter(|baseline| *baseline != report)?;
            let base_run = read_visual_qa_run(&baseline, claim).ok()?;
            check_visual_build(&base_run, &baseline, base, repo, registry_path).ok()?;
            let base_targets = check_run_provenance(&base_run, &baseline, claim, None, None).ok()?;
            compare_visual_qa_runs(&run, &base_run, &report, &baseline, &targets, &base_targets, claim).ok()
        })().is_some()
    });
    (!predates).then_some(failure)
}

/// Native Playwright results are evidence only for production walk journeys.
pub(crate) const BATCH_JOURNEY_REPORT: &str = "journey-receipt.json";

#[derive(Deserialize)]
struct BatchJourneyRun {
    schema: u32,
    producer: String,
    head_sha: String,
    created_at: String,
    suite_exit: i32,
    errors: Vec<serde_json::Value>,
    selection_ids: Vec<String>,
    results: Vec<BatchJourneyResult>,
    build: BatchJourneyBuild,
    captures: Vec<BatchJourneyCapture>,
}

#[derive(Deserialize)]
struct BatchJourneyBuild {
    source_sha: String,
    dist_sha256: String,
}

#[derive(Deserialize)]
struct BatchJourneyResult {
    id: String,
    status: String,
    passed: u64,
    failed: u64,
    skipped: u64,
}

#[derive(Deserialize)]
struct BatchJourneyCapture {
    journey: String,
    status: String,
    source_sha: String,
    dist_sha256: String,
    #[serde(rename = "generatedAt")]
    generated_at: String,
    #[serde(rename = "observedAssets")]
    observed_assets: VisualQaAssets,
    #[serde(flatten)]
    shot: VisualQaScreenshot,
}

pub(crate) fn batch_journey_captures(dir: &Path, not_before: i64, head: &str) -> Result<Vec<(String, BatchVisualCapture)>, String> {
    if !dir.join(BATCH_JOURNEY_REPORT).try_exists().map_err(|error| error.to_string())? { return Ok(Vec::new()); }
    let report = resolve_bundle_file(dir, "journey receipt", BATCH_JOURNEY_REPORT).map_err(|error| error.problem)?;
    let refused = |problem: &str| format!("{}: {problem}", report.display());
    let value: serde_json::Value = serde_json::from_slice(&std::fs::read(&report).map_err(|error| error.to_string())?)
        .map_err(|error| refused(&format!("invalid journey-eval receipt: {error}")))?;
    // Older journey receipts carry no image evidence and do not change sweep admission.
    if value.get("captures").is_none_or(|captures| captures.as_array().is_some_and(Vec::is_empty)) { return Ok(Vec::new()); }
    let run: BatchJourneyRun = serde_json::from_value(value)
        .map_err(|error| refused(&format!("invalid journey-eval receipt: {error}")))?;
    let fresh = |time: &str| chrono::DateTime::parse_from_rfc3339(time).is_ok_and(|time| time.timestamp() >= not_before);
    if run.schema != 1 || run.producer != "journey-eval" || run.head_sha != head || run.build.source_sha != head
        || !is_sha256(&run.build.dist_sha256) {
        return Err(refused("journey build does not match the candidate"));
    }
    if !fresh(&run.created_at) { return Err(refused("stale journey run: recorded before the candidate commit")); }
    if run.suite_exit != 0 || !run.errors.is_empty() || run.results.is_empty()
        || run.selection_ids.len() != run.results.len()
        || run.results.iter().enumerate().any(|(index, result)| result.id != run.selection_ids[index]
            || result.status != "PASS" || result.passed == 0 || result.failed != 0 || result.skipped != 0) {
        return Err(refused("journey tests did not all pass"));
    }
    // Only Walk::validate calls this after validating its strict resting sweep.
    // Worker close evidence never reads the native receipt.
    let sweep_report = resolve_bundle_file(dir, "visual_qa_json", BATCH_VISUAL_REPORT).map_err(|error| error.problem)?;
    let sweep = read_visual_qa_run(&sweep_report, "Production walk")?;
    let build = sweep.build.ok_or_else(|| refused("journey captures need the candidate entry-asset binding"))?;
    let mut captures = Vec::new();
    for capture in run.captures {
        if capture.status != "PASS" || !run.results.iter().any(|result| result.id == capture.journey) {
            return Err(refused("capture has no passing native journey result"));
        }
        if capture.source_sha != head || capture.dist_sha256 != run.build.dist_sha256 || capture.observed_assets != build.assets {
            return Err(refused("journey browser assets do not match the candidate build"));
        }
        if !fresh(&capture.generated_at) { return Err(refused("stale journey capture: recorded before the candidate commit")); }
        let shot = capture.shot;
        if !is_local_origin(&shot.url) { return Err(refused("journey capture did not run against a local candidate")); }
        let page = url::Url::parse(&shot.url).map_err(|_| refused("journey capture has no page URL"))?;
        let mut cell = visual_qa_page(page.as_str());
        if let Some(fragment) = page.fragment() { cell.push('#'); cell.push_str(fragment); }
        let state = shot.state.as_ref().filter(|state| !state.is_empty()).ok_or_else(|| refused("journey capture has no stage"))?;
        cell = format!("{cell} [{state}]");
        let path = resolve_bundle_file(dir, "journey screenshot", &shot.path).map_err(|error| error.problem)?;
        if !is_sha256(&shot.sha256) || !crate::qa_ledger::capture_matches(&path, &shot.sha256) {
            return Err(refused("journey screenshot hash mismatch or unreadable image"));
        }
        let size = |key: &str| shot.viewport.get(key).and_then(serde_json::Value::as_u64);
        captures.push((capture.journey, BatchVisualCapture {
            path, cell, sha256: shot.sha256,
            state: shot.state, scheme: shot.scheme.unwrap_or_default(), viewport: size("width").zip(size("height")),
        }));
    }
    Ok(captures)
}

#[derive(Debug, Deserialize)]
struct VisualQaRender {
    #[serde(default)]
    valid: bool,
    /// GH #1166: a project visual-qa.mjs records each render's unsuppressed
    /// findings here (already annotated with viewport and scheme) instead of
    /// a top-level `findings` list.
    #[serde(default)]
    issues: Option<Vec<serde_json::Value>>,
}

impl VisualQaRun {
    /// The findings a scoped comparison pairs. The canonical report's
    /// top-level `findings` list wins. Otherwise a per-render report
    /// (`renders[].issues`, GH #1166) is flattened, each issue given the
    /// report's page (`input`) when it names none. `None` when the report
    /// carries neither shape.
    fn comparable_findings(&self) -> Option<Vec<serde_json::Value>> {
        if let Some(findings) = &self.findings {
            return Some(findings.clone());
        }
        if self.renders.is_empty() || self.renders.iter().any(|render| render.issues.is_none()) {
            return None;
        }
        let page = self.input.trim();
        Some(
            self.renders
                .iter()
                .flat_map(|render| render.issues.iter().flatten())
                .map(|issue| {
                    let mut issue = issue.clone();
                    if let Some(object) = issue.as_object_mut()
                        && !page.is_empty()
                        && object
                            .get("url")
                            .and_then(serde_json::Value::as_str)
                            .is_none_or(str::is_empty)
                    {
                        object.insert("url".into(), serde_json::Value::String(page.to_string()));
                    }
                    issue
                })
                .collect(),
        )
    }
}

/// cas-a6a3 (GH #1007): a claimed visual-QA pass counts only when the strict
/// run's own report exists, says PASS, was generated no earlier than
/// `not_before` (unix seconds; the delivered commit, or the QA round's
/// opening), and ran against local builds only. The field report behind this:
/// a bundle claimed `visual_qa_status: pass` while its ledger said the script
/// was unavailable, and a later strict run pointed at the production URL.
/// Returns the reason the claim is refused.
pub fn check_visual_qa_run(
    report: &Path,
    not_before: i64,
    not_before_label: &str,
) -> Result<(), String> {
    check_visual_qa_run_at(report, not_before, not_before_label, None)
}

/// [`check_visual_qa_run`], also accepting targets on `deployed_origin`
/// (cas-a6ab) when the bundle's deployed-origin declaration was validated.
pub fn check_visual_qa_run_at(
    report: &Path,
    not_before: i64,
    not_before_label: &str,
    deployed_origin: Option<&str>,
) -> Result<(), String> {
    let claim = "claims a visual-QA pass, but";
    let run = read_visual_qa_run(report, claim)?;
    check_passing_visual_qa(&run, report, claim)?;
    check_run_provenance(&run, report, claim, Some((not_before, not_before_label)), deployed_origin)?;
    Ok(())
}

fn check_passing_visual_qa(run: &VisualQaRun, report: &Path, claim: &str) -> Result<(), String> {
    let legacy_single_source = run.status.is_empty() && run.total_issues.is_some();
    if legacy_single_source {
        if run.total_issues != Some(0)
            || run.renders.is_empty()
            || run.valid_renders != Some(run.renders.len())
            || run.renders.iter().any(|render| !render.valid)
            || run.strict != Some(true)
        {
            return Err(format!(
                "{claim} {} records totalIssues={:?}, validRenders={:?}/{}, strict={:?}; a single-source pass needs zero issues and every render valid under --strict",
                report.display(),
                run.total_issues,
                run.valid_renders,
                run.renders.len(),
                run.strict
            ));
        }
    } else if run.status != "PASS" || run.total_issues.is_some_and(|issues| issues > 0) {
        return Err(format!(
            "{claim} {} records status {:?} and totalIssues {:?}, not a passing run",
            report.display(),
            run.status,
            run.total_issues
        ));
    }
    Ok(())
}

fn read_visual_qa_run(report: &Path, claim: &str) -> Result<VisualQaRun, String> {
    let raw = std::fs::read_to_string(report).map_err(|_| {
        format!(
            "{claim} the strict run's own report {} is missing or unreadable",
            report.display()
        )
    })?;
    serde_json::from_str(&raw).map_err(|error| {
        format!(
            "{claim} {} is not the JSON report visual-qa.mjs writes ({error})",
            report.display()
        )
    })
}

/// The run was strict, (when `fresh` is given) generated no earlier than
/// that time, and checked local builds only. Returns the targets it checked.
fn check_run_provenance(
    run: &VisualQaRun,
    report: &Path,
    claim: &str,
    fresh: Option<(i64, &str)>,
    deployed_origin: Option<&str>,
) -> Result<Vec<String>, String> {
    if run.status == "REFUSED" {
        return Err(format!("{claim} {} refused the browser run", report.display()));
    }
    if run.strict == Some(false) {
        return Err(format!(
            "{claim} {} records a run without --strict",
            report.display()
        ));
    }
    if let Some((not_before, not_before_label)) = fresh {
        let generated = chrono::DateTime::parse_from_rfc3339(run.generated_at.trim())
            .map(|time| time.timestamp())
            .map_err(|_| {
                format!(
                    "{claim} {} records no valid generatedAt ({:?}), so nothing shows when the run happened",
                    report.display(),
                    run.generated_at
                )
            })?;
        if generated < not_before {
            return Err(format!(
                "{claim} {} was generated at {}, before {not_before_label}: that run did not check this build",
                report.display(),
                run.generated_at.trim()
            ));
        }
    }
    let targets: Vec<String> = if !run.urls.is_empty() {
        run.urls.clone()
    } else if !run.input.trim().is_empty() {
        vec![run.input.trim().to_string()]
    } else {
        Vec::new()
    };
    if targets.is_empty() {
        return Err(format!(
            "{claim} {} names no URL it checked",
            report.display()
        ));
    }
    if let Some(remote) = targets.iter().find(|target| {
        !is_local_origin(target)
            && !deployed_origin.is_some_and(|origin| url_origin(target).as_deref() == Some(origin))
    }) {
        return Err(format!(
            "{claim} {} ran against {remote}, {REMOTE_RUN_PROBLEM} (a production or remote origin shows what is deployed there, not this commit)",
            report.display()
        ));
    }
    Ok(targets)
}

/// The page a visual-QA target names, without the origin: the delivered and
/// the base build are served on different local ports.
fn visual_qa_page(target: &str) -> String {
    match url::Url::parse(target.trim()) {
        Ok(parsed) if parsed.scheme() != "file" => {
            let mut page = parsed.path().to_string();
            if let Some(query) = parsed.query() {
                page.push('?');
                page.push_str(query);
            }
            page
        }
        _ => target.trim().to_string(),
    }
}

/// Placeholder a per-render random id fragment is compared as.
const RANDOM_ID_PLACEHOLDER: &str = "<uuid>";

/// cas-7c15 (GH #1078): `text` with every UUID-shaped fragment
/// (8-4-4-4-12 hex digits, either case) replaced by [`RANDOM_ID_PLACEHOLDER`].
/// Frameworks mint such ids per render (Quasar's `#f_<uuid>` focus inputs),
/// so the same element carries a different id in the delivered and the base
/// run. A fragment glued to further hex digits is not UUID-shaped and stays.
pub(super) fn normalize_random_ids(text: &str) -> String {
    const GROUPS: [usize; 5] = [8, 4, 4, 4, 12];
    const LEN: usize = 36;
    let bytes = text.as_bytes();
    let is_uuid_at = |start: usize| {
        if start + LEN > bytes.len() {
            return false;
        }
        let mut at = start;
        for (index, group) in GROUPS.iter().enumerate() {
            if index > 0 {
                if bytes[at] != b'-' {
                    return false;
                }
                at += 1;
            }
            if !bytes[at..at + group].iter().all(u8::is_ascii_hexdigit) {
                return false;
            }
            at += group;
        }
        let before_ok = start == 0 || !bytes[start - 1].is_ascii_hexdigit();
        let after_ok = at == bytes.len() || !bytes[at].is_ascii_hexdigit();
        before_ok && after_ok
    };
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut index = 0;
    while index < bytes.len() {
        if is_uuid_at(index) {
            out.push_str(&text[copied..index]);
            out.push_str(RANDOM_ID_PLACEHOLDER);
            index += LEN;
            copied = index;
        } else {
            index += 1;
        }
    }
    out.push_str(&text[copied..]);
    out
}

/// Finding context is independent of DOM class names. Rule/reason and render
/// state stay separate so a new defect on a renamed element is still added.
fn visual_qa_finding_text(finding: &serde_json::Value, field: &str) -> String {
    finding
        .get(field)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn visual_qa_finding_context(finding: &serde_json::Value) -> String {
    serde_json::json!([
        visual_qa_finding_text(finding, "type"),
        visual_qa_finding_text(finding, "rule"),
        visual_qa_finding_text(finding, "reason"),
        visual_qa_page(&visual_qa_finding_text(finding, "url")),
        visual_qa_finding_text(finding, "scheme"),
        visual_qa_finding_text(finding, "state"),
        finding.get("viewport")
    ])
    .to_string()
}

fn visual_qa_finding_path(finding: &serde_json::Value, field: &str) -> String {
    // Whitespace inside quoted CSS attribute values is significant.
    normalize_random_ids(
        finding
            .get(field)
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default(),
    )
}

pub(super) fn visual_qa_selector(finding: &serde_json::Value) -> String {
    let selector = visual_qa_finding_path(finding, "selector");
    if selector.is_empty() {
        visual_qa_finding_path(finding, "elementPath")
    } else {
        selector
    }
}

/// Newer producers may report textBounds or box. Historical canonical clipping
/// reports carry textSample plus ancestorBox (the text's clipping rectangle).
/// Never use an incomplete/non-finite/negative box as identity evidence.
fn visual_qa_finding_bounds(finding: &serde_json::Value, field: &str) -> Option<[f64; 4]> {
    let bounds = finding.get(field)?;
    let coordinates = ["x", "y", "width", "height"]
        .map(|field| bounds.get(field).and_then(serde_json::Value::as_f64));
    let [Some(x), Some(y), Some(width), Some(height)] = coordinates else {
        return None;
    };
    let bounds = [x, y, width, height];
    (bounds.iter().all(|value| value.is_finite()) && width > 0.0 && height > 0.0).then_some(bounds)
}

/// Half a CSS pixel allows subpixel report rounding (cas-a286: 34.48 vs 34.50),
/// below the canonical inspector's 1px BOX_TOLERANCE. It is not a defect waiver:
/// text, rule, viewport and scheme must agree as well.
const VISUAL_QA_IDENTITY_BOUNDS_TOLERANCE: f64 = 0.5;

fn visual_qa_same_bounds(left: [f64; 4], right: [f64; 4]) -> bool {
    left.into_iter()
        .zip(right)
        .all(|(left, right)| (left - right).abs() <= VISUAL_QA_IDENTITY_BOUNDS_TOLERANCE)
}

/// Compare the same kind of rectangle across report versions. A new textBounds
/// field must not be compared to an old clipping ancestor's different box.
fn visual_qa_common_bounds(left: &serde_json::Value, right: &serde_json::Value) -> Option<bool> {
    visual_qa_bounds_pair(left, right).map(|(left, right)| visual_qa_same_bounds(left, right))
}

fn visual_qa_bounds_pair(
    left: &serde_json::Value,
    right: &serde_json::Value,
) -> Option<([f64; 4], [f64; 4])> {
    ["textBounds", "box", "ancestorBox"]
        .into_iter()
        .find_map(|field| {
            Some((
                visual_qa_finding_bounds(left, field)?,
                visual_qa_finding_bounds(right, field)?,
            ))
        })
}

/// Measured defect details the producer records. A translated finding must
/// carry identical values, so a moved element whose defect changed is new.
const VISUAL_QA_TRANSLATION_METRICS: [&str; 5] = [
    "ratio",
    "threshold",
    "foreground",
    "background",
    "largeText",
];

/// GH #1321: an element's identity across builds. An inserted sibling shifts
/// every later `:nth-of-type(n)`, so prefer the element's own `#id` or
/// `data-testid`, then its DOM path without sibling positions. Tag and class
/// names stay, so a renamed element is still a different one.
fn visual_qa_stable_identity(finding: &serde_json::Value) -> String {
    let selector = visual_qa_selector(finding);
    let own = selector.rsplit('>').next().unwrap_or_default().trim();
    if own.starts_with('#') || own.contains("[data-testid=") {
        return own.to_string();
    }
    let mut stable = String::with_capacity(selector.len());
    let mut rest = selector.as_str();
    while let Some(start) = [":nth-of-type(", ":nth-child("]
        .iter()
        .filter_map(|pseudo| rest.find(pseudo))
        .min()
    {
        stable.push_str(&rest[..start]);
        rest = &rest[start..];
        rest = rest.find(')').map_or("", |end| &rest[end + 1..]);
    }
    stable.push_str(rest);
    stable
}

/// cas-5488 (GH #1152): content inserted above an element moves it without
/// changing it. Pair a pure translation only when the stable element
/// identity, box size and measured defect all agree; a renamed or resized
/// element still needs the strict position match above.
fn visual_qa_translated_element(left: &serde_json::Value, right: &serde_json::Value) -> bool {
    let identity = visual_qa_stable_identity(left);
    if identity.is_empty() || identity != visual_qa_stable_identity(right) {
        return false;
    }
    let Some((left_bounds, right_bounds)) = visual_qa_bounds_pair(left, right) else {
        return false;
    };
    let same_size = [2, 3].into_iter().all(|index| {
        (left_bounds[index] - right_bounds[index]).abs() <= VISUAL_QA_IDENTITY_BOUNDS_TOLERANCE
    });
    same_size
        && VISUAL_QA_TRANSLATION_METRICS
            .iter()
            .all(|field| left.get(field) == right.get(field))
}

fn visual_qa_same_element(left: &serde_json::Value, right: &serde_json::Value) -> bool {
    let semantic = |finding: &serde_json::Value| {
        let role = visual_qa_finding_text(finding, "role");
        let name = visual_qa_finding_text(finding, "accessibleName");
        (!role.is_empty() && !name.is_empty()).then_some((role, name))
    };
    if let (Some(left_id), Some(right_id)) = (semantic(left), semantic(right)) {
        if left_id != right_id {
            return false;
        }
        return visual_qa_common_bounds(left, right).unwrap_or(true)
            || visual_qa_translated_element(left, right);
    }
    let left_text = visual_qa_finding_text(left, "textSample");
    let right_text = visual_qa_finding_text(right, "textSample");
    if !left_text.is_empty() && !right_text.is_empty() {
        if left_text != right_text {
            return false;
        }
        if let Some(same_bounds) = visual_qa_common_bounds(left, right) {
            return same_bounds || visual_qa_translated_element(left, right);
        }
    }
    // Older minimal reports do not identify text or accessible elements. Retain
    // exact selectors (including UUID normalization) only for that fallback;
    // never erase classes or let this override a stable identity mismatch.
    let selector = visual_qa_selector(left);
    !selector.is_empty() && selector == visual_qa_selector(right)
}

fn visual_qa_findings_match(left: &serde_json::Value, right: &serde_json::Value) -> bool {
    visual_qa_finding_context(left) == visual_qa_finding_context(right)
        && visual_qa_same_element(left, right)
        // Overlap findings must identify the same second element too. Legacy
        // reports have its selector, not enough evidence to pair its rename.
        && visual_qa_finding_path(left, "otherElementPath")
            == visual_qa_finding_path(right, "otherElementPath")
        && visual_qa_finding_text(left, "otherTextSample")
            == visual_qa_finding_text(right, "otherTextSample")
}

/// Reserve each baseline finding once. Geometry tolerance may produce multiple
/// candidates, so an augmenting path avoids a greedy/order-dependent refusal.
fn pair_visual_qa_findings(
    tip: &[serde_json::Value],
    baseline: &[serde_json::Value],
) -> Vec<usize> {
    let candidates: Vec<Vec<usize>> = tip
        .iter()
        .map(|finding| {
            baseline
                .iter()
                .enumerate()
                .filter_map(|(index, base)| {
                    visual_qa_findings_match(finding, base).then_some(index)
                })
                .collect()
        })
        .collect();
    fn assign(
        index: usize,
        candidates: &[Vec<usize>],
        owners: &mut [Option<usize>],
        visited: &mut [bool],
    ) -> bool {
        for &base in &candidates[index] {
            if visited[base] {
                continue;
            }
            visited[base] = true;
            let previous = owners[base];
            let paired = match previous {
                None => true,
                Some(previous) => assign(previous, candidates, owners, visited),
            };
            if paired {
                owners[base] = Some(index);
                return true;
            }
        }
        false
    }
    let mut owners = vec![None; baseline.len()];
    let mut introduced = Vec::new();
    for index in 0..tip.len() {
        if !assign(
            index,
            &candidates,
            &mut owners,
            &mut vec![false; baseline.len()],
        ) {
            introduced.push(index);
        }
    }
    introduced
}

/// Selectors are retained in diagnostics so the reviewer can locate added
/// findings, but no longer govern pairing when stable identity is available.
fn visual_qa_finding_key(finding: &serde_json::Value) -> String {
    format!(
        "{} | {} | {}",
        visual_qa_finding_context(finding),
        visual_qa_selector(finding),
        visual_qa_finding_path(finding, "otherElementPath")
    )
}

/// A scoped visual-QA check that passed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedVisualQa {
    /// Findings of the delivered build, all of which the base build has.
    pub pre_existing: usize,
}

/// cas-e371 (GH #1023 finding 1): the close gate measures what a delivery
/// changed, not the page's whole visual backlog. `tip` is the strict run of
/// the delivered build (fresh, local), `baseline` the strict run of the base
/// build over the same pages (local). The check passes when every finding of
/// the delivered build also appears in the base run, so the delivery
/// introduced none; it fails naming the findings the base build does not
/// have. The pre-existing ones are the page's follow-up work.
pub fn check_visual_qa_scoped(
    tip: &Path,
    baseline: &Path,
    not_before: i64,
    not_before_label: &str,
) -> Result<ScopedVisualQa, String> {
    check_visual_qa_scoped_at(tip, baseline, not_before, not_before_label, None)
}

/// [`check_visual_qa_scoped`], also accepting targets on `deployed_origin`
/// (cas-a6ab). The base run stays local: it serves the base commit.
pub fn check_visual_qa_scoped_at(
    tip: &Path,
    baseline: &Path,
    not_before: i64,
    not_before_label: &str,
    deployed_origin: Option<&str>,
) -> Result<ScopedVisualQa, String> {
    let claim = "claims a scoped visual-QA result, but";
    let tip_run = read_visual_qa_run(tip, claim)?;
    let tip_targets = check_run_provenance(
        &tip_run,
        tip,
        claim,
        Some((not_before, not_before_label)),
        deployed_origin,
    )?;
    let base_run = read_visual_qa_run(baseline, claim)?;
    let base_targets = check_run_provenance(&base_run, baseline, claim, None, None)?;
    compare_visual_qa_runs(&tip_run, &base_run, tip, baseline, &tip_targets, &base_targets, claim)
}

fn compare_visual_qa_runs(
    tip_run: &VisualQaRun,
    base_run: &VisualQaRun,
    tip: &Path,
    baseline: &Path,
    tip_targets: &[String],
    base_targets: &[String],
    claim: &str,
) -> Result<ScopedVisualQa, String> {
    let (Some(tip_findings), Some(base_findings)) = (
        tip_run.comparable_findings(),
        base_run.comparable_findings(),
    ) else {
        return Err(format!(
            "{claim} {} and {} must both record their findings, as a top-level `findings` list (the builtin visual-qa.mjs) or per render as `renders[].issues` (a per-source project visual-qa.mjs), so the two runs can be compared",
            tip.display(),
            baseline.display()
        ));
    };
    let (tip_findings, base_findings) = (&tip_findings, &base_findings);
    let base_pages: std::collections::BTreeSet<String> = base_targets
        .iter()
        .map(|target| visual_qa_page(target))
        .collect();
    let missing: Vec<String> = tip_targets
        .iter()
        .map(|target| visual_qa_page(target))
        .filter(|page| !base_pages.contains(page))
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "{claim} the base run {} did not check {}; run it over the same pages as the delivered build",
            baseline.display(),
            missing.join(", ")
        ));
    }
    let introduced: Vec<String> = pair_visual_qa_findings(tip_findings, base_findings)
        .into_iter()
        .map(|index| visual_qa_finding_key(&tip_findings[index]))
        .collect();
    if !introduced.is_empty() {
        let shown: Vec<&str> = introduced.iter().take(5).map(String::as_str).collect();
        return Err(format!(
            "the delivery introduced {} visual-QA finding(s) the base build does not have ({}): {}{}",
            introduced.len(),
            tip.display(),
            shown.join("; "),
            if introduced.len() > shown.len() {
                "; …"
            } else {
                ""
            }
        ));
    }
    Ok(ScopedVisualQa {
        pre_existing: tip_findings.len(),
    })
}
