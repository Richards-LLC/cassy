//! Assemble and render a release report from the repository's release evidence.
//!
//! The report source is deliberately assembled in Rust while the visual
//! surface remains owned by the portable `cas-release-report` builtin.  This
//! keeps source acquisition testable and lets projects replace the renderer
//! through their installed skill without embedding project-specific HTML in
//! the CLI.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use chrono::{DateTime, Utc};
use clap::Args;
use serde::Serialize;

use crate::bounded_process::BoundedCommandError;
use crate::cli::Cli;
use crate::config::Config;
use crate::deliverable::Audience;
use crate::deliverable::asset::{Asset, Workspace};
use crate::deliverable::finalize::{self, Budget, FinalizeRequest, Paper};
pub(crate) use crate::fs_stamp::{eastern, eastern_time};
use crate::store::find_cas_root_from;
use crate::ui::components::Formatter;
use crate::ui::theme::ActiveTheme;

mod collect;
mod render;
#[cfg(test)]
mod tests;

use collect::{
    acquire_sources, area_counts, fetch_release_pr, release_artifacts_root, standalone_latency_receipt,
};
use render::{assemble_markdown, render_html, render_human_output, report_link_hrefs};

const RENDER_TIMEOUT: Duration = Duration::from_secs(45);
const RENDER_SCRIPT: &str = "skills/cas-release-report/scripts/render.py";
const RENDER_TEMPLATE: &str = "skills/cas-release-report/references/template.html";

/// Generate a release-report Markdown source and its standalone render.
#[derive(Args, Debug, Clone)]
pub struct ReleaseReportArgs {
    /// Release version or tag (for example, 3.20.0 or v3.20.0)
    pub version: String,

    /// Directory receiving <version>.md, <version>.html, and (with --pdf) <version>.pdf
    #[arg(long, default_value = "docs/release-reports")]
    pub out: PathBuf,

    /// Render a PDF with Playwright after rendering the HTML
    #[arg(long)]
    pub pdf: bool,

    /// Re-fetch sources and replace the Markdown source, including a manual source
    #[arg(long)]
    pub refresh_sources: bool,

    /// A standalone `release-latency.receipt` from
    /// `scripts/release-latency-receipt.sh <tag> --run-dir <dir>`; its run
    /// directory is read alongside `<[factory] artifacts_root>/release`
    #[arg(long, value_name = "PATH")]
    pub latency_receipt: Option<PathBuf>,

    /// Who reads the report: customer needs the project's `brand-guide/` or
    /// `DESIGN.md` and refuses internal vocabulary
    #[arg(long, value_enum, default_value_t = Audience::Internal)]
    pub audience: Audience,

    /// Explicit brand-guide directory (e.g. private artifact suite) used ahead of `<root>/brand-guide`
    #[arg(long)]
    pub brand_guide: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
struct ReportResult {
    version: String,
    tag: String,
    project: String,
    source_path: String,
    html_path: String,
    pdf_path: Option<String>,
    source_written: bool,
    html_written: bool,
    pdf_written: bool,
    issue_count: usize,
    asset_count: usize,
    change_count: usize,
    change_areas: Vec<AreaCount>,
    warnings: Vec<String>,
    retrieved_at: String,
    github_repo: Option<String>,
    release_published_at: Option<String>,
    green_to_published_seconds: Option<i64>,
    /// Which brand source `cas deliverable brand` resolved (design-md-css, …).
    brand_source: String,
    /// `path@revision` of the target repo's `brand-guide/README.md`, if present.
    guide: Option<String>,
    /// `path@revision` of the DESIGN.md the report wears.
    design: Option<String>,
}

#[derive(Debug, Clone)]
struct ChangelogSection {
    heading: String,
    date: Option<String>,
    body: String,
    entries: Vec<ChangelogEntry>,
}

#[derive(Debug, Clone)]
struct ChangelogEntry {
    category: String,
    text: String,
}

#[derive(Debug, Clone, Serialize)]
struct GithubIssue {
    number: u64,
    title: String,
    url: String,
    state: String,
    closed_at: Option<String>,
    labels: Vec<String>,
    body: Option<String>,
    theme: String,
}

#[derive(Debug, Clone, Serialize)]
struct ReleaseAsset {
    name: String,
    size: Option<u64>,
    url: Option<String>,
    digest: Option<String>,
    content_type: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct ReleaseMetadata {
    name: Option<String>,
    url: Option<String>,
    body: Option<String>,
    published_at: Option<String>,
    is_draft: Option<bool>,
    assets: Vec<ReleaseAsset>,
}

#[derive(Debug, Clone, Default)]
struct ReleaseEvidence {
    interventions: Option<u64>,
    tag_published_at: Option<String>,
    publication_latency_seconds: Option<i64>,
    publication_start_kind: Option<String>,
    publication_budget_seconds: Option<i64>,
    green_at: Option<String>,
    green_to_published_seconds: Option<i64>,
    main_to_published_seconds: Option<i64>,
    receipt_reference: Option<ReceiptReference>,
    /// cas-a629: the whole wall clock and what cost it.
    request_to_published_seconds: Option<i64>,
    request_source: Option<String>,
    cut_to_published_seconds: Option<i64>,
    blocker_count: Option<u64>,
    /// (stage, seconds, resolved); empty with `blocker_count` set means the
    /// run predates priced blockers.
    blocker_costs: Vec<(String, i64, bool)>,
    /// cas-9734: rescues that repeated an already-learned lesson.
    lesson_recurrence: Option<String>,
    /// cas-2bef: each completed train stage, its versioned budget, the stages
    /// over budget (None when the receipt predates budgets), and earlier
    /// releases' stage times, oldest first.
    stage_seconds: Vec<(String, i64)>,
    stage_budgets: Vec<(String, i64)>,
    budget_breaches: Option<Vec<String>>,
    stage_trend: Vec<(String, Vec<(String, i64)>)>,
    /// (tasks, median seconds, worst task, worst seconds) from park to main.
    commit_to_main: Option<(u64, i64, String, i64)>,
    /// cas-692a: a latency receipt was read, so its absent fields are its own.
    latency_receipt_read: bool,
}

#[derive(Debug, Clone)]
enum ReceiptReference {
    /// A receipt under the artifacts root: how that root is named to the
    /// reader, and the receipt's path relative to it.
    ArtifactsRootRelative { root_label: String, path: String },
    StandaloneInput,
}

#[derive(Debug, Clone)]
struct AcquiredSources {
    project: String,
    changes: Vec<ShippedChange>,
    release_pr: Option<ReleasePr>,
    closure_window: Option<ClosureWindow>,
    issues_still_open: Vec<u64>,
    issues_closed_outside: Vec<u64>,
    changelog: Option<ChangelogSection>,
    changelog_path: Option<PathBuf>,
    release_notes: Option<(PathBuf, String)>,
    release_note_articles: Vec<ReleaseNoteArticle>,
    release_note_user_punch: Option<String>,
    release: Option<ReleaseMetadata>,
    issues: Vec<GithubIssue>,
    assets: Vec<ReleaseAsset>,
    release_evidence: ReleaseEvidence,
    github_repo: Option<String>,
    issue_count: usize,
    warnings: Vec<String>,
    retrieved_at: String,
}

#[derive(Debug, Clone)]
struct ReleaseNoteArticle {
    title: String,
    was: String,
    now: String,
    user_facing: bool,
    group: Option<String>,
}

/// One shipped change from a CHANGELOG section, as page one counts it.
#[derive(Debug, Clone, Serialize)]
struct ShippedChange {
    kind: String,
    title: String,
    area: String,
}

/// Changes per area, in the fixed area order; areas without a change are
/// left out so page one never shows a zero row.
#[derive(Debug, Clone, Serialize)]
struct AreaCount {
    area: String,
    changes: usize,
    titles: Vec<String>,
}

/// The merged release PR for a version, and the issues it references.
#[derive(Debug, Clone)]
struct ReleasePr {
    number: u64,
    head_ref: Option<String>,
    url: Option<String>,
    created_at: Option<DateTime<Utc>>,
    merged_at: DateTime<Utc>,
    referenced: BTreeSet<u64>,
}

/// The span in which a closed issue belongs to this release.
#[derive(Debug, Clone)]
struct ClosureWindow {
    opened: Option<DateTime<Utc>>,
    closes: DateTime<Utc>,
}

/// Execute `cas release report`.
pub fn execute(args: &ReleaseReportArgs, cli: &Cli) -> anyhow::Result<()> {
    let version = normalize_version(&args.version)?;
    let tag = format!("v{version}");
    let project_root = std::env::current_dir().context("could not determine project root")?;
    // A git worktree has its own checkout path but shares the project's .cas
    // directory with the main checkout. Resolve that root once and use it for
    // all project-scoped configuration reads below.
    let config_root = find_cas_root_from(&project_root).ok();
    let project_config = config_root
        .as_deref()
        .and_then(|root| Config::load(root).ok())
        .unwrap_or_default();
    let project = project_name(&project_config, &project_root);
    let out_dir = if args.out.is_absolute() {
        args.out.clone()
    } else {
        project_root.join(&args.out)
    };
    fs::create_dir_all(&out_dir)
        .with_context(|| format!("could not create report directory {}", out_dir.display()))?;

    let source_path = out_dir.join(format!("{tag}.md"));
    let html_path = out_dir.join(format!("{tag}.html"));
    let pdf_path = out_dir.join(format!("{tag}.pdf"));

    let (source, mut acquired, source_written) = if source_path.is_file() && !args.refresh_sources {
        let source = fs::read_to_string(&source_path)
            .with_context(|| format!("could not read existing source {}", source_path.display()))?;
        let acquired = AcquiredSources::from_existing(&source_path, &source, &tag, project.clone());
        (source, acquired, false)
    } else {
        let latency_receipt = args
            .latency_receipt
            .as_deref()
            .map(|path| standalone_latency_receipt(&project_root, path, &tag))
            .transpose()?;
        let acquired = acquire_sources(
            &project_root,
            &version,
            &tag,
            &project_config,
            project,
            latency_receipt.as_deref(),
        )?;
        let source = assemble_markdown(&project_root, &version, &tag, &acquired);
        write_text(&source_path, &source)?;
        (source, acquired, true)
    };

    let renderer = Workspace::materialize(&[
        Asset::builtin(RENDER_SCRIPT, "scripts/render.py")?,
        Asset::builtin(RENDER_TEMPLATE, "references/template.html")?,
    ])?;
    let relative = |path: &Path| {
        path.strip_prefix(&project_root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/")
    };
    let default_branch = crate::worktree::GitOperations::new(project_root.clone())
        .default_branch()
        .unwrap_or_else(|_| "main".to_string());
    let links = report_link_hrefs(
        project_config.issue_repo_registry_for_project(&project_root).project.as_deref(),
        &default_branch,
        &relative(&source_path),
        &relative(&pdf_path),
    );
    let draft = renderer.path(&format!("{tag}.html"));
    render_html(
        &renderer.path("scripts/render.py"),
        &source_path,
        &draft,
        &project_root,
        RENDER_TIMEOUT,
        links,
    )?;
    // The renderer's draft becomes the report through the deliverables core:
    // brand fill, inline budget, audience hygiene, then A4 and Letter checked.
    let pdf_dir = renderer.path("pdf");
    let finalized = finalize::finalize(&FinalizeRequest {
        draft: draft.clone(),
        out: html_path.clone(),
        audience: args.audience,
        root: project_root.clone(),
        surface: None,
        brand_guide: args.brand_guide.clone(),
        tokens: None,
        allow: Vec::new(),
        budget: Budget::for_audience(args.audience),
        papers: if args.pdf { vec![Paper::A4, Paper::Letter] } else { Vec::new() },
        pdf_dir: Some(pdf_dir.clone()),
        check_dir: None,
        author: None,
    })?;
    for warning in &finalized.warnings {
        eprintln!("release report: {warning}");
    }
    if !finalized.findings.is_empty() {
        let reasons: Vec<String> = finalized
            .findings
            .iter()
            .map(|finding| format!("{} ({})", finding.message, finding.code))
            .collect();
        bail!("release report refused by `cas deliverable finalize`: {}", reasons.join("; "));
    }
    let mut pdf_written = false;
    if args.pdf {
        let a4 = pdf_dir.join(format!("{tag}-A4.pdf"));
        fs::copy(&a4, &pdf_path)
            .with_context(|| format!("could not copy PDF to {}", pdf_path.display()))?;
        pdf_written = true;
    }

    if !source_written {
        // An existing source is authoritative.  Its current issue/theme data
        // is intentionally not guessed from a second source fetch.
        acquired.issue_count = count_issues_in_source(&source);
        acquired.assets = Vec::new();
    }

    let result = ReportResult {
        version: version.clone(),
        tag,
        project: acquired.project.clone(),
        source_path: display_path(&source_path, &project_root),
        html_path: display_path(&html_path, &project_root),
        pdf_path: args.pdf.then(|| display_path(&pdf_path, &project_root)),
        source_written,
        html_written: true,
        pdf_written,
        issue_count: acquired.issue_count,
        asset_count: acquired.assets.len(),
        change_count: if source_written {
            acquired.changes.len()
        } else {
            count_changes_in_source(&source)
        },
        change_areas: area_counts(&acquired.changes),
        warnings: acquired.warnings.clone(),
        retrieved_at: acquired.retrieved_at.clone(),
        github_repo: acquired.github_repo.clone(),
        release_published_at: acquired
            .release
            .as_ref()
            .and_then(|release| release.published_at.clone())
            .or(acquired.release_evidence.tag_published_at.clone()),
        green_to_published_seconds: acquired.release_evidence.green_to_published_seconds,
        brand_source: finalized.brand_source.clone().unwrap_or_default(),
        guide: finalized.guide.clone(),
        design: finalized.design.clone(),
    };

    if cli.json {
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        let stdout = io::stdout();
        let mut output = stdout.lock();
        let mut fmt = Formatter::stdout(&mut output, ActiveTheme::default());
        render_human_output(&mut fmt, &result)?;
        fmt.flush()?;
    }

    Ok(())
}

/// Recognize generated report PDFs, including custom output directories with
/// their generated Markdown companion. Strict front matter is required to
/// confer a released epic's identity; a malformed generated report can only
/// retain focused release context. A filename alone cannot confer either.
fn report_pdf_version(path: &Path, require_closed_frontmatter: bool) -> Option<String> {
    let path = fs::canonicalize(path).ok()?;
    if path.extension()?.to_str()? != "pdf" {
        return None;
    }
    let version = normalize_version(path.file_stem()?.to_str()?.strip_prefix('v')?).ok()?;
    let report_directory = path.parent()?.file_name()?.to_str()? == "release-reports";
    let generated_source = || fs::read_to_string(path.with_extension("md")).ok().is_some_and(|source| {
        let mut lines = source.lines().peekable();
        let title = if require_closed_frontmatter {
            if lines.peek() == Some(&"---") {
                lines.next();
                if !lines.by_ref().any(|line| line == "---") {
                    return false;
                }
            }
            lines.find(|line| !line.trim().is_empty())
        } else {
            lines.find(|line| line.starts_with("# "))
        };
        title.is_some_and(|title| title.starts_with("# ") && title.ends_with(&format!(" v{version}")))
            && source.contains("\n## Evidence and scope\n")
    });
    (report_directory || generated_source()).then_some(version)
}

/// File uploads of one release use its PR's durable epic lane in place of
/// session focus. Missing/ambiguous evidence preserves the ordinary gate;
/// callers can explicitly name --epic. Mixed attachments never borrow a PDF's
/// release identity for an unrelated deliverable.
pub(crate) fn publication_epic_for_reports(cas_root: &Path, files: &[PathBuf]) -> Option<String> {
    // No focus means no context to replace and no GitHub lookup.
    let focused = crate::ui::factory::preferred_epic_id_from_session_metadata()?;
    if !files.iter().any(|path| report_pdf_version(path, false).is_some()) {
        return None;
    }
    // Only recognizable release reports retain this fallback. Ordinary support
    // files stay unbound; ambiguous/mixed reports cannot escape verification.
    let released = (|| {
        let first = report_pdf_version(files.first()?, true)?;
        if files.iter().skip(1).any(|path| report_pdf_version(path, true).as_deref() != Some(&first)) {
            return None;
        }
        let project = cas_root.parent()?;
        let config = Config::load(cas_root).ok()?;
        let repo = config.issue_repo_registry_for_project(project).project?;
        let branch = fetch_release_pr(project, &repo, &first).ok()??.head_ref?;
        let store = crate::store::open_task_store(cas_root).ok()?;
        let mut epics = store.list(None).ok()?.into_iter().filter(|task| {
            task.task_type == cas_types::TaskType::Epic
                && task.effective_epic_branch() == Some(branch.as_str())
        });
        let epic = epics.next()?;
        epics.next().is_none().then_some(epic.id)
    })();
    released.or(Some(focused))
}

/// cas-9734: `<run-dir>/lesson-recurrence.json`, written by release-learning.py.
#[derive(Debug, Clone, serde::Deserialize)]
pub(crate) struct LessonRecurrence {
    pub version: String,
    pub rescues: u64,
    pub recurrences: u64,
    pub rate: f64,
    pub classes: Vec<String>,
}

impl LessonRecurrence {
    /// `2 of 4 rescues (50%) repeated a learned lesson: scratch-base, version-literals`
    pub(crate) fn summary(&self) -> String {
        let mut summary = format!(
            "{} of {} rescue{} ({:.0}%) repeated a learned lesson",
            self.recurrences,
            self.rescues,
            if self.rescues == 1 { "" } else { "s" },
            self.rate * 100.0
        );
        if !self.classes.is_empty() {
            summary.push_str(&format!(": {}", self.classes.join(", ")));
        }
        summary
    }
}

/// Every recorded release run's lesson recurrence, newest version first.
pub(crate) fn lesson_recurrences(config: &Config) -> Vec<LessonRecurrence> {
    let (artifacts_root, _) = release_artifacts_root(config);
    let mut runs: Vec<LessonRecurrence> = fs::read_dir(artifacts_root.join("release"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|run| fs::read_to_string(run.path().join("lesson-recurrence.json")).ok())
        .filter_map(|json| serde_json::from_str(&json).ok())
        .collect();
    let key = |run: &LessonRecurrence| -> Vec<u64> {
        run.version.split('.').map(|part| part.parse().unwrap_or(0)).collect()
    };
    runs.sort_by_key(|run| std::cmp::Reverse(key(run)));
    runs
}

fn parse_utc(value: Option<&str>) -> Option<DateTime<Utc>> {
    value
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value.with_timezone(&Utc))
}

fn normalize_version(value: &str) -> anyhow::Result<String> {
    let value = value.trim().trim_start_matches('v');
    if value.is_empty()
        || value.len() > 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b'+'))
        || !value
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_digit())
    {
        bail!(
            "invalid release version `{}`; use a safe version such as 3.20.0",
            value
        );
    }
    Ok(value.to_string())
}

fn project_name(config: &Config, root: &Path) -> String {
    config
        .project
        .as_ref()
        .and_then(|project| project.canonical_id.as_deref())
        .filter(|name| !name.trim().is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| {
            root.file_name()
                .and_then(|name| name.to_str())
                .filter(|name| !name.is_empty())
                .unwrap_or("Project")
                .to_string()
        })
}

fn display_path(path: &Path, root: &Path) -> String {
    path.strip_prefix(root)
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| path.display().to_string())
}

fn write_text(path: &Path, content: &str) -> anyhow::Result<()> {
    fs::write(path, content).with_context(|| format!("could not write {}", path.display()))
}

fn count_issues_in_source(source: &str) -> usize {
    source
        .lines()
        .skip_while(|line| !line.starts_with("## Fixes ledger"))
        .skip(1)
        .take_while(|line| !line.starts_with("## "))
        .filter(|line| line.starts_with("| [#") || line.starts_with("| #"))
        .count()
}

/// The change map's Total in an existing source; 0 for a v1 issue map.
fn count_changes_in_source(source: &str) -> usize {
    let map = source
        .lines()
        .skip_while(|line| !line.starts_with("## Change map"))
        .take_while(|line| !line.starts_with("## Release at a glance"))
        .collect::<Vec<_>>();
    if !map.iter().any(|line| line.starts_with("| Area | Changes |")) {
        return 0;
    }
    map.iter()
        .find_map(|line| line.strip_prefix("| Total | "))
        .and_then(|rest| rest.split('|').next())
        .and_then(|count| count.trim().parse().ok())
        .unwrap_or(0)
}

fn clean_markdown_text(text: &str) -> String {
    text.replace("\r", "")
        .replace('|', "&#124;")
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with("<!--") && !line.starts_with("-->") && !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn heading_from_entry(text: &str) -> String {
    let text = text.trim_start_matches(['*', '[']);
    let text = text.split_once(':').map(|(head, _)| head).unwrap_or(text);
    let text = text.split_once(" — ").map(|(head, _)| head).unwrap_or(text);
    let mut heading = text.trim().trim_end_matches('*').trim_end().to_string();
    if heading.len() > 100 {
        let mut end = 97;
        while !heading.is_char_boundary(end) {
            end -= 1;
        }
        heading.truncate(end);
        heading.push_str("...");
    }
    if heading.is_empty() {
        "Release change".to_string()
    } else {
        heading
    }
}

fn command_output_detail(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    stderr
        .lines()
        .chain(stdout.lines())
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().take(500).collect())
        .unwrap_or_else(|| output.status.to_string())
}

fn bounded_error(command: &str, error: BoundedCommandError) -> String {
    match error {
        BoundedCommandError::TimedOut => format!("{command} timed out"),
        BoundedCommandError::Io => format!("{command} is unavailable or could not be executed"),
    }
}
