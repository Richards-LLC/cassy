//! Marker syntax is independent of cas-playwright-tests coverage/optional-lane policy.
//! QA evidence at close (cas-0cd5): the implementer's cas-qa-craft bundle
//! must exist, be fresh, and prove a passing run before a user-facing
//! delivery can park or close. Also refuses deliveries that add Playwright /
//! JS skip markers (`test.fixme`, `.skip`, `.only`) without a stated reason.
//!
//! This module holds only validation. `close_ops` decides *when* it runs;
//! `qa_pass` decides *whether* a delivery is user-facing.
//!
//! Design: `docs/qa/evidence-close-gate.md`. Bundle contract: cas-c3b8 v1
//! (`cas-qa-craft` `references/evidence-bundle.md`).

use std::io::Read;
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;

use serde::Deserialize;

pub use crate::config::meta::values::{is_local_origin, url_origin};
pub(crate) use cas_core::secrets::first_secret;

#[path = "qa_journeys.rs"]
pub mod journeys;

#[path = "qa_deployed_origins.rs"]
pub mod deployed_origins;

mod visual_qa;
pub use visual_qa::*;

/// Note token that cites the implementer's bundle manifest.
pub const BUNDLE_CITATION: &str = "qa-bundle:";
/// Independent-review evidence, never a producer close-gate citation.
pub const REVIEW_BUNDLE_CITATION: &str = "qa-review-bundle:";
/// Same-line (or preceding-line) escape for a deliberate skip marker.
pub const ALLOW_SKIP: &str = "cas-allow-skip:";
/// Where the contract's worked example and producing commands live.
pub const CONTRACT_REFERENCE: &str = "cas-qa-craft references/evidence-bundle.md";

const RUBRIC: [&str; 5] = [
    "distinctiveness",
    "fit",
    "hierarchy",
    "craft",
    "accessibility",
];
const FLOOR_DIMENSIONS: [&str; 3] = ["distinctiveness", "fit", "hierarchy"];
const FLOOR: u8 = 4;
const A11Y_MODES: [&str; 3] = ["forced-colors", "reduced-motion", "contrast-more"];
const POLISH_RENDERS: [&str; 4] = [
    "-light-desktop.png",
    "-light-phone.png",
    "-dark-desktop.png",
    "-dark-phone.png",
];

/// Everything the validator needs, resolved by the caller.
#[derive(Debug, Clone)]
pub struct EvidenceContext<'a> {
    pub task_id: &'a str,
    /// `<artifacts_root>/<project-key>/<task-id>`.
    pub task_artifacts_dir: &'a Path,
    /// Repository holding the delivered head (for committer time/ancestry).
    pub repo: &'a Path,
    /// Full SHA of the delivered commit.
    pub delivered_head: &'a str,
    /// The task's notes, where the `qa-bundle:` citation lives.
    pub notes: &'a str,
    /// cas-a6ab: `qa.deployed_origins`, the remote deployments whose
    /// authenticated runs may stand in for a local build when local auth is
    /// impossible. Empty means local builds only.
    pub deployed_origins: &'a [String],
    /// Capture is configured (including invalid configuration); unavailable remains an escape.
    pub capture_configured: bool,
    /// Configured registry and this delivery's attributed files, for rebind coverage.
    pub rebind_scope: Option<(&'a crate::config::QaConfig, &'a [String])>,
}

/// Why evidence is refused. `problem` completes "its QA evidence bundle is …";
/// `command` is the exact next step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceRefusal {
    pub problem: String,
    pub command: String,
}

impl EvidenceRefusal {
    fn new(problem: impl Into<String>, command: impl Into<String>) -> Self {
        Self {
            problem: problem.into(),
            command: command.into(),
        }
    }
}

/// A bundle that passed every check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleReceipt {
    pub manifest: PathBuf,
    pub head_sha: String,
    pub passed_expects: usize,
    /// Verified documentation-only changes from the bundle to the delivery.
    pub rebound_paths: Option<Vec<String>>,
    /// Nonblocking capture setup guidance for projects without qa.capture.
    pub advisories: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct Manifest {
    schema: u32,
    task_id: String,
    #[serde(default)]
    producer: String,
    head_sha: String,
    #[serde(default)]
    executed_head_sha: String,
    created_at: String,
    #[serde(default)]
    visual_change: bool,
    #[serde(default)]
    visual_qa_status: String,
    #[serde(default)]
    pairs_status: String,
    #[serde(default)]
    pairs_reason: String,
    files: ManifestFiles,
    #[serde(default)]
    critique_score: std::collections::BTreeMap<String, i64>,
    /// cas-a6ab: present when the run was made against a deployed origin
    /// because local auth is impossible.
    #[serde(default)]
    deployed: Option<DeployedEvidence>,
}

/// cas-a6ab (GH #1023 finding 4): the provenance of a run against a deployed
/// origin instead of a local build. gabber-studio's staging backend rejects a
/// localhost origin on `/auth/session` (CORS), so an authenticated page has
/// no local real-build run. A deployed run counts only when it names the
/// reason, a configured origin, and proof that the deployment served the
/// delivered commit.
#[derive(Debug, Deserialize)]
struct DeployedEvidence {
    /// `scheme://host[:port]` of the deployment the run checked.
    #[serde(default)]
    origin: String,
    /// Why a local build could not be used (for example the backend's CORS
    /// rejecting a localhost origin on its session endpoint).
    #[serde(default)]
    reason: String,
    /// The commit the deployment serves.
    #[serde(default)]
    deployed_sha: String,
    /// Bundle-relative file recording what the deployment reported about
    /// itself (a version endpoint response, deployment metadata), naming
    /// `deployed_sha`.
    #[serde(default)]
    deployment_proof: String,
}

/// Shortest recorded reason accepted for a deployed-origin run.
const DEPLOYED_REASON_MIN_CHARS: usize = 20;
/// The visual-QA refusal for an undeclared remote run.
const REMOTE_RUN_PROBLEM: &str = "which is not a local build of the delivered commit";

#[derive(Debug, Deserialize, Default)]
struct ManifestFiles {
    trace: Option<String>,
    trace_actions: Option<String>,
    receipt: Option<String>,
    aria_yaml: Option<String>,
    aria_json: Option<String>,
    #[serde(default)]
    cells: Vec<String>,
    pairs: Option<String>,
    #[serde(default)]
    a11y: Vec<String>,
    #[serde(default)]
    polish_screenshots: Vec<String>,
    visual_qa: Option<String>,
    visual_qa_json: Option<String>,
    visual_qa_stdout: Option<String>,
    /// cas-e371: with `visual_qa_status: "scoped"`, the strict run of the
    /// base build over the same pages, so findings already there are told
    /// apart from findings the delivery introduced.
    visual_qa_baseline_json: Option<String>,
    critique: Option<String>,
}

/// Stable cell identity lives on the row; capture metadata belongs to each
/// side, where later execution-state and independence checks can extend it.
#[derive(Debug, Deserialize)]
struct EvidenceCell {
    id: String,
    before: Option<CellCapture>,
    after: Option<CellCapture>,
}

#[derive(Debug, Deserialize)]
struct CellCapture {
    png: String,
    jpg: String,
    sha256: String,
    // Schema 1 predates JPG seals; schema 2 requires both image digests.
    jpg_sha256: Option<String>,
}

#[derive(Debug, Deserialize)]
struct EvidencePairs {
    schema: u32,
    task_id: String,
    head_sha: String,
    #[serde(default)]
    pairs: Vec<EvidenceCell>,
    #[serde(default)]
    unpaired: Vec<EvidenceCell>,
    #[serde(default)]
    findings: Vec<serde_json::Value>,
}

#[derive(Default)]
struct PairFiles {
    current: Vec<(String, PathBuf)>,
    baseline: Vec<(String, PathBuf)>,
}

fn validate_pairs(
    ctx: &EvidenceContext<'_>,
    bundle_dir: &Path,
    relative: &str,
    head: &str,
    status: &str,
) -> Result<PairFiles, EvidenceRefusal> {
    let repair = "capture AFTER evidence for every BEFORE cell, retain baseline-only cells in unpaired[], and regenerate files.pairs; only a recorded exact-tip qa_waive or supervisor_override can waive coverage";
    let refuse = |problem: String| EvidenceRefusal::new(problem, repair);
    // Journey bundles share task-level qa/pairs; keep containment at the
    // task root, while side captures remain inside the pairs directory.
    let candidate = bundle_dir.join(relative);
    let path = resolve_inside_task_dir(ctx, &candidate.to_string_lossy())?;
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| refuse(format!("unreadable files.pairs: {e}")))?;
    let pairs: EvidencePairs =
        serde_json::from_str(&raw).map_err(|e| refuse(format!("malformed files.pairs: {e}")))?;
    if !matches!(pairs.schema, 1 | 2) {
        return Err(EvidenceRefusal::new(
            format!("unsupported files.pairs schema {}", pairs.schema),
            "use a reader supporting this schema or migrate with explicit provenance; preserve the original capture bytes and manifest",
        ));
    }
    if pairs.task_id != ctx.task_id || pairs.head_sha != head {
        return Err(refuse(
            "files.pairs must match bundle task_id/head_sha".into(),
        ));
    }
    for cell in &pairs.pairs {
        if cell.before.is_none() || cell.after.is_none() {
            return Err(refuse(format!(
                "files.pairs paired cell {} needs both BEFORE and AFTER captures",
                cell.id
            )));
        }
    }
    for cell in &pairs.unpaired {
        if cell.before.is_some() == cell.after.is_some() {
            return Err(refuse(format!(
                "files.pairs unpaired cell {} needs exactly one capture side",
                cell.id
            )));
        }
    }
    let consistent = match status {
        "complete" => {
            !pairs.pairs.is_empty() && pairs.unpaired.is_empty() && pairs.findings.is_empty()
        }
        "partial" => {
            (!pairs.pairs.is_empty() || !pairs.unpaired.is_empty())
                && (!pairs.unpaired.is_empty() || !pairs.findings.is_empty())
        }
        "unavailable" => pairs.pairs.is_empty(),
        _ => false,
    };
    if !consistent {
        return Err(refuse(
            "pairs_status disagrees with files.pairs pairs[]/unpaired[]/findings[]".into(),
        ));
    }
    let mut before = std::collections::BTreeMap::new();
    let mut after = std::collections::BTreeMap::new();
    for cell in pairs.pairs.iter().chain(&pairs.unpaired) {
        if cell.id.trim().is_empty() || cell.id != cell.id.trim() {
            return Err(refuse("files.pairs has a blank or padded cell id".into()));
        }
        if cell.before.is_none() && cell.after.is_none() {
            return Err(refuse(format!(
                "files.pairs cell {} has no capture",
                cell.id
            )));
        }
        for (phase, capture, cells) in [
            ("BEFORE", &cell.before, &mut before),
            ("AFTER", &cell.after, &mut after),
        ] {
            if let Some(capture) = capture {
                if cells.insert(cell.id.as_str(), capture).is_some() {
                    return Err(refuse(format!(
                        "files.pairs repeats {phase} cell {}",
                        cell.id
                    )));
                }
            }
        }
    }
    let missing: Vec<_> = before
        .keys()
        .filter(|id| !after.contains_key(*id))
        .copied()
        .collect();
    if !missing.is_empty() {
        return Err(refuse(format!(
            "AFTER evidence is missing BEFORE cell(s): {}",
            missing.join(", ")
        )));
    }
    let dir = path.parent().expect("resolved bundle file has a directory");
    let mut files = PairFiles::default();
    for (phase, cells, listed) in [
        ("before", &before, &mut files.baseline),
        ("after", &after, &mut files.current),
    ] {
        for (id, capture) in cells {
            let key = format!("pairs.{phase}[{id}]");
            for (kind, relative, expected) in [
                ("png", &capture.png, Some(capture.sha256.as_str())),
                ("jpg", &capture.jpg, capture.jpg_sha256.as_deref()),
            ] {
                let key = format!("{key}.{kind}");
                let file = resolve_bundle_file(dir, &key, relative)?;
                if !std::fs::metadata(&file).is_ok_and(|meta| meta.is_file() && meta.len() > 0) {
                    return Err(refuse(format!("files.{key} must name a nonempty capture")));
                }
                // Historical schema 1 authenticated the PNG only. Keep its
                // original evidence intact and verify any JPG seal it supplies.
                if let Some(expected) = expected {
                    if expected.len() != 64
                        || crate::deliverable::pairs::digest(&file).ok().as_deref() != Some(expected)
                    {
                        return Err(refuse(format!(
                            "files.{key} bytes do not match their SHA-256"
                        )));
                    }
                } else if pairs.schema != 1 {
                    return Err(refuse(format!(
                        "files.{key} requires a SHA-256 in pairs schema {}",
                        pairs.schema
                    )));
                }
                listed.push((key, file));
            }
        }
    }
    files.current.push(("pairs".into(), path));
    Ok(files)
}

/// Shared by normal bundle validation and the cited-bundle probe used by batch close.
fn pair_declaration(
    ctx: &EvidenceContext<'_>,
    visual_change: bool,
    has_pairs: bool,
    status: &str,
    reason: &str,
) -> Result<Vec<String>, EvidenceRefusal> {
    let mut advisories = Vec::new();
    let capture_command = format!("cas deliverable capture --task {} --side both", ctx.task_id);
    let unavailable = status == "unavailable"
        && !reason.trim().is_empty()
        && !reason.chars().any(char::is_control);
    if has_pairs && status == "unavailable" && !unavailable {
        return Err(EvidenceRefusal::new(
            "pairs_status unavailable needs a one-line reason in pairs_reason",
            format!(
                "run {capture_command}, or record pairs_status=unavailable with a reasoned pairs_reason"
            ),
        ));
    }
    if visual_change && !has_pairs && !unavailable {
        if ctx.capture_configured {
            return Err(EvidenceRefusal::new(
                "missing files.pairs for visual_change with qa.capture configured",
                format!(
                    "run {capture_command} and cite files.pairs, or record pairs_status=unavailable with a one-line pairs_reason"
                ),
            ));
        }
        advisories.push(format!("Before/after pairs advisory: qa.capture is not configured; configure it and run {capture_command}, or record pairs_status=unavailable with pairs_reason."));
    }
    Ok(advisories)
}

/// Probe optional citations for declared comparisons, including deferred proof.
/// Unreadable/non-manifest citations are advisory here; full Bundle validation
/// handles them strictly. Returns whether pairs were declared. Only the caller
/// authenticates and records explicit waivers of declared-pairs failures.
pub(crate) fn validate_cited_pair_coverage(
    ctx: &EvidenceContext<'_>,
) -> Result<bool, EvidenceRefusal> {
    let Some(cited) = cited_bundle_path(ctx.notes) else {
        return Ok(false);
    };
    let Ok(path) = resolve_inside_task_dir(ctx, &cited) else {
        return Ok(false);
    };
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Ok(false);
    };
    let Ok(manifest) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Ok(false);
    };
    let relative = manifest
        .pointer("/files/pairs")
        .filter(|value| !value.is_null());
    pair_declaration(
        ctx,
        manifest
            .get("visual_change")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        relative.is_some(),
        manifest
            .get("pairs_status")
            .and_then(|v| v.as_str())
            .unwrap_or(""),
        manifest
            .get("pairs_reason")
            .and_then(|v| v.as_str())
            .unwrap_or(""),
    )?;
    let Some(relative) = relative else {
        return Ok(false);
    };
    let relative = relative.as_str().ok_or_else(|| missing_key("pairs"))?;
    let head = manifest
        .get("head_sha")
        .and_then(|value| value.as_str())
        .ok_or_else(|| EvidenceRefusal::new("bundle head_sha is missing", cite_command(ctx)))?;
    validate_pairs(
        ctx,
        path.parent().expect("manifest directory"),
        relative,
        head,
        manifest
            .get("pairs_status")
            .and_then(|value| value.as_str())
            .unwrap_or(""),
    )
    .map(|_| true)
}

/// System-added producer citations need a fresh timeline block so an earlier
/// outcome's quoted hints cannot consume a restored bundle's actual citation.
pub(crate) fn bundle_citation_note(path: impl std::fmt::Display) -> String {
    format!("[{}] 🧪 PLATFORM_PROOF {BUNDLE_CITATION} {path}",
        chrono::Utc::now().format("%Y-%m-%d %H:%M"))
}

// Keep historical multiline hints with their timestamped system outcome.
fn is_system_outcome_note(note: &str) -> bool {
    let Some((_, body)) = note.lines().next().and_then(|line| line.split_once("] ")) else {
        return false;
    };
    let Some(body) = body.strip_prefix("📝 PROGRESS ") else {
        return false;
    };
    ["BATCH_CLOSE_OUTCOME ", "POST_COMMIT_OUTCOME:", "CLOSE_OUTCOME:"]
        .iter().any(|marker| body.starts_with(marker))
}

/// Newest `qa-bundle: <path>` citation in the notes that is the
/// implementer's own. New independent rounds use `qa-review-bundle:`.
/// Older rounds used this marker too, with a same-line independent-round
/// suffix or an `/independent-qa/` path; neither shadows producer evidence,
/// including when the reviewer kept its bundle under a separate task root.
pub fn cited_bundle_path(notes: &str) -> Option<String> {
    cas_store::task_note_markers::note_blocks(notes)
        .into_iter()
        .filter(|note| !is_system_outcome_note(note))
        .flat_map(|notes| notes.match_indices(BUNDLE_CITATION).filter_map(move |(index, token)| {
            // Proof records carry quoted audit fields, not producer citations.
            // A review summary mentioning qa-bundle must not shadow the note.
            let line_start = notes[..index].rfind('\n').map_or(0, |offset| offset + 1);
            if cas_store::task_note_markers::is_reserved_line(&notes[line_start..]) {
                return None;
            }
            let rest = &notes[index + token.len()..];
            let line = rest.lines().next()?;
            if line.contains("(independent QA round ") {
                return None;
            }
            rest.split_whitespace()
                .next()
                .map(|raw| {
                    // Sentence punctuation may sit outside or inside quoting:
                    // "`/p/bundle.json`." and "(/p/bundle.json)." both cite /p/bundle.json.
                    raw.trim_start_matches(|ch: char| "(),[]{}<>\"'`;*".contains(ch))
                        .trim_end_matches(|ch: char| "(),[]{}<>\"'`;*.".contains(ch))
                        .to_string()
                })
                .filter(|path| !path.is_empty() && !path.contains("/independent-qa/"))
        }))
        .last()
}

pub(crate) fn expand_home(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => dirs::home_dir()
            .map(|home| home.join(rest))
            .unwrap_or_else(|| PathBuf::from(path)),
        None => PathBuf::from(path),
    }
}

fn cite_command(ctx: &EvidenceContext<'_>) -> String {
    format!(
        "produce the bundle under {dir}/qa/ ({CONTRACT_REFERENCE}), then `task action=notes id={task} note_type=platform_proof notes=\"{BUNDLE_CITATION} {dir}/qa/bundle.json\"`",
        dir = ctx.task_artifacts_dir.display(),
        task = ctx.task_id,
    )
}

fn git(repo: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Committer time (unix seconds) of a commit.
pub fn committer_time(repo: &Path, commit: &str) -> Option<i64> {
    git(repo, &["show", "-s", "--format=%ct", commit])?
        .parse()
        .ok()
}

fn is_full_sha(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn mtime_secs(path: &Path) -> Option<i64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_secs() as i64)
}

/// Validate the cited cas-c3b8 bundle for the delivered head.
pub fn validate_bundle(ctx: &EvidenceContext<'_>) -> Result<BundleReceipt, EvidenceRefusal> {
    let cited = cited_bundle_path(ctx.notes).ok_or_else(|| {
        EvidenceRefusal::new(
            format!("not cited (no `{BUNDLE_CITATION}` note)"),
            format!(
                "{}. {}",
                cite_command(ctx),
                deployed_origins::setup_hint(ctx.deployed_origins)
            ),
        )
    })?;
    let manifest_path = resolve_inside_task_dir(ctx, &cited)?;
    let bundle_dir = manifest_path
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| {
            EvidenceRefusal::new(
                format!("cited at {cited}, which has no directory"),
                cite_command(ctx),
            )
        })?;

    let raw = std::fs::read_to_string(&manifest_path).map_err(|error| {
        EvidenceRefusal::new(
            format!("unreadable at {} ({error})", manifest_path.display()),
            cite_command(ctx),
        )
    })?;
    let manifest: Manifest = serde_json::from_str(&raw).map_err(|error| {
        EvidenceRefusal::new(
            format!(
                "malformed: {} does not parse as a v1 manifest ({error})",
                manifest_path.display()
            ),
            format!("rewrite bundle.json to the v1 shape in {CONTRACT_REFERENCE}"),
        )
    })?;
    if manifest.schema != 1 {
        return Err(EvidenceRefusal::new(
            format!("schema {} (only schema 1 is understood)", manifest.schema),
            format!("regenerate bundle.json per {CONTRACT_REFERENCE}"),
        ));
    }
    if manifest.task_id != ctx.task_id {
        return Err(EvidenceRefusal::new(
            format!(
                "for task {} (bundle.json task_id), not {}",
                manifest.task_id, ctx.task_id
            ),
            cite_command(ctx),
        ));
    }
    if !matches!(manifest.producer.as_str(), "cas-qa-craft" | "journey") {
        return Err(EvidenceRefusal::new(
            format!(
                "from producer {:?}; the implementer's close needs a cas-qa-craft or journey bundle",
                manifest.producer
            ),
            cite_command(ctx),
        ));
    }
    // The contract lets a `journey` bundle skip polish because the release
    // journey evaluation scores it. Supervisor decision (cas-0cd5): that
    // exception does not reach a delivery close; a delivery still needs its
    // own polish proof.
    if manifest.producer == "journey"
        && !matches!(manifest.visual_qa_status.as_str(), "pass" | "scoped")
    {
        return Err(EvidenceRefusal::new(
            format!(
                "a journey bundle without polish proof (visual_qa_status {:?}); the journey polish exception covers the release evaluation, not a delivery close",
                manifest.visual_qa_status
            ),
            format!(
                "add the polish keys to {} or cite a cas-qa-craft bundle: {}",
                manifest_path.display(),
                producing_command("visual_qa_stdout", &bundle_dir)
            ),
        ));
    }

    // cas-a6ab: a deployed-origin run names its reason and a configured
    // origin up front; its commit binding and proof are checked below.
    let deployed_origin = match manifest.deployed.as_ref() {
        Some(deployed) => Some(check_deployed_declaration(ctx, deployed, &manifest_path)?),
        None => None,
    };

    // 2. Required files.
    let files = &manifest.files;
    let singles: [(&str, &Option<String>); 8] = [
        ("trace", &files.trace),
        ("trace_actions", &files.trace_actions),
        ("aria_yaml", &files.aria_yaml),
        ("aria_json", &files.aria_json),
        ("visual_qa", &files.visual_qa),
        ("visual_qa_json", &files.visual_qa_json),
        ("visual_qa_stdout", &files.visual_qa_stdout),
        ("critique", &files.critique),
    ];
    let mut listed: Vec<(String, PathBuf)> = Vec::new();
    for (key, value) in singles {
        let Some(relative) = value.as_deref().filter(|value| !value.trim().is_empty()) else {
            return Err(missing_key(key));
        };
        listed.push((
            key.to_string(),
            resolve_bundle_file(&bundle_dir, key, relative)?,
        ));
    }
    // Use the same visual classification as the media-mode captures below.
    // Optional recordings still undergo containment, content and freshness checks.
    match files
        .receipt
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        Some(relative) => listed.push((
            "receipt".to_string(),
            resolve_bundle_file(&bundle_dir, "receipt", relative)?,
        )),
        None if manifest.visual_change => {
            return Err(EvidenceRefusal::new(
                "incomplete: bundle.json lists no files.receipt for a visual change (visual_change is true)",
                producing_command("receipt", &bundle_dir),
            ));
        }
        None => {}
    }
    if files.cells.is_empty() {
        return Err(missing_key("cells"));
    }
    for (index, relative) in files.cells.iter().enumerate() {
        listed.push((
            format!("cells[{index}]"),
            resolve_bundle_file(&bundle_dir, "cells", relative)?,
        ));
    }
    let advisories = pair_declaration(
        ctx,
        manifest.visual_change,
        files.pairs.is_some(),
        &manifest.pairs_status,
        &manifest.pairs_reason,
    )?;
    let pair_files = files
        .pairs
        .as_deref()
        .map(|relative| {
            validate_pairs(
                ctx,
                &bundle_dir,
                relative,
                &manifest.head_sha,
                &manifest.pairs_status,
            )
        })
        .transpose()?
        .unwrap_or_default();
    listed.extend(pair_files.current);
    for suffix in POLISH_RENDERS {
        if !files
            .polish_screenshots
            .iter()
            .any(|path| path.ends_with(suffix))
        {
            return Err(EvidenceRefusal::new(
                format!("missing the polish render `*{suffix}` in files.polish_screenshots"),
                producing_command("polish_screenshots", &bundle_dir),
            ));
        }
    }
    for (index, relative) in files.polish_screenshots.iter().enumerate() {
        listed.push((
            format!("polish_screenshots[{index}]"),
            resolve_bundle_file(&bundle_dir, "polish_screenshots", relative)?,
        ));
    }
    if manifest.visual_change {
        for mode in A11Y_MODES {
            if !files.a11y.iter().any(|path| path.contains(mode)) {
                return Err(EvidenceRefusal::new(
                    format!("missing the `{mode}` capture in files.a11y (visual_change is true)"),
                    producing_command("a11y", &bundle_dir),
                ));
            }
        }
    }
    for (index, relative) in files.a11y.iter().enumerate() {
        listed.push((
            format!("a11y[{index}]"),
            resolve_bundle_file(&bundle_dir, "a11y", relative)?,
        ));
    }
    if let Some(deployed) = manifest.deployed.as_ref() {
        listed.push((
            "deployed.deployment_proof".to_string(),
            resolve_bundle_file(
                &bundle_dir,
                "deployed.deployment_proof",
                deployed.deployment_proof.trim(),
            )?,
        ));
    }
    for (key, path) in &listed {
        let key_root = key.split('[').next().unwrap_or(key);
        match std::fs::metadata(path) {
            Ok(meta) if meta.is_file() && meta.len() > 0 => {}
            Ok(meta) if meta.is_file() => {
                return Err(EvidenceRefusal::new(
                    format!("incomplete: files.{key} ({}) is empty", path.display()),
                    producing_command(key_root, &bundle_dir),
                ));
            }
            _ => {
                return Err(EvidenceRefusal::new(
                    format!(
                        "incomplete: files.{key} ({}) does not exist",
                        path.display()
                    ),
                    producing_command(key_root, &bundle_dir),
                ));
            }
        }
    }

    // 3. Staleness against the delivered head.
    let rerun = format!(
        "re-run the cas-qa-craft worked example against {} and rewrite {}",
        short(ctx.delivered_head),
        manifest_path.display()
    );
    if !is_full_sha(&manifest.head_sha) {
        return Err(EvidenceRefusal::new(
            format!(
                "unbound: head_sha {:?} is not a full 40-hex commit",
                manifest.head_sha
            ),
            rerun,
        ));
    }
    let delivered_time = committer_time(ctx.repo, ctx.delivered_head).ok_or_else(|| {
        EvidenceRefusal::new(
            format!(
                "uncheckable: the delivered head {} is not readable in {}",
                short(ctx.delivered_head),
                ctx.repo.display()
            ),
            "push the delivery commit, then retry close".to_string(),
        )
    })?;
    let head_covers_delivery = manifest.head_sha == ctx.delivered_head
        || git(
            ctx.repo,
            &[
                "merge-base",
                "--is-ancestor",
                ctx.delivered_head,
                &manifest.head_sha,
            ],
        )
        .is_some();
    // Reuse the existing product/QA-input proof, never a second path classifier.
    // Keep the cited manifest immutable: close records this rebind in task notes.
    let rebound_paths = if !head_covers_delivery
        && journeys::doc_only_rebind(ctx.repo, &manifest.head_sha, ctx.delivered_head)
    {
        Some(checked_rebind_paths(
            ctx,
            &manifest.head_sha,
            ctx.delivered_head,
            &rerun,
        )?)
    } else {
        None
    };
    if !head_covers_delivery && rebound_paths.is_none() {
        return Err(EvidenceRefusal::new(
            format!(
                "stale: it was recorded for {} but the delivery is {} (a commit landed after the bundle, or the bundle is for another build)",
                short(&manifest.head_sha),
                short(ctx.delivered_head)
            ),
            rerun,
        ));
    }
    // Freshness remains bound to the executed build, including manifests that
    // already carry an explicit documentation-only rebind.
    let delivered_time = if !manifest.executed_head_sha.is_empty() {
        if !journeys::doc_only_rebind(ctx.repo, &manifest.executed_head_sha, &manifest.head_sha) {
            return Err(EvidenceRefusal::new(
                "QA evidence rebind changed product or journey inputs",
                rerun,
            ));
        }
        checked_rebind_paths(ctx, &manifest.executed_head_sha, &manifest.head_sha, &rerun)?;
        committer_time(ctx.repo, &manifest.executed_head_sha).ok_or_else(|| {
            EvidenceRefusal::new("executed QA revision is unreadable", rerun.clone())
        })?
    } else if rebound_paths.is_some() {
        committer_time(ctx.repo, &manifest.head_sha).ok_or_else(|| {
            EvidenceRefusal::new("recorded QA revision is unreadable", rerun.clone())
        })?
    } else {
        delivered_time
    };
    if let Some(deployed) = manifest.deployed.as_ref() {
        let deployed_ctx = EvidenceContext {
            delivered_head: if rebound_paths.is_some() {
                &manifest.head_sha
            } else {
                ctx.delivered_head
            },
            ..*ctx
        };
        check_deployed_binding(&deployed_ctx, deployed, &listed, &rerun)?;
    }
    let created = chrono::DateTime::parse_from_rfc3339(manifest.created_at.trim())
        .map(|time| time.timestamp())
        .map_err(|_| {
            EvidenceRefusal::new(
                format!(
                    "unbound: created_at {:?} is not RFC 3339",
                    manifest.created_at
                ),
                rerun.clone(),
            )
        })?;
    if created < delivered_time {
        return Err(EvidenceRefusal::new(
            format!(
                "stale: created_at {} is older than the delivered commit {}",
                manifest.created_at,
                short(ctx.delivered_head)
            ),
            rerun,
        ));
    }
    for (key, path) in &listed {
        if mtime_secs(path).is_some_and(|mtime| mtime < delivered_time) {
            return Err(EvidenceRefusal::new(
                format!(
                    "stale: files.{key} ({}) predates the delivered commit {}",
                    path.display(),
                    short(ctx.delivered_head)
                ),
                format!(
                    "{rerun}; when only documentation or ledger files changed since the run, set executed_head_sha in bundle.json to the commit that was run"
                ),
            ));
        }
    }

    // 4. Trace proves a passing assertion and no failing one.
    let path_of = |key: &str| {
        listed
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, path)| path.clone())
    };
    let trace_path = path_of("trace").unwrap_or_default();
    let summary = trace_expect_summary(&trace_path).map_err(|error| {
        EvidenceRefusal::new(
            format!("unusable: files.trace {error}"),
            producing_command("trace", &bundle_dir),
        )
    })?;
    if summary.failed > 0 {
        return Err(EvidenceRefusal::new(
            format!(
                "a failing run: files.trace records {} failed Expect step(s) — evidence must come from a passing run",
                summary.failed
            ),
            format!(
                "fix the failure, then {}",
                producing_command("trace", &bundle_dir)
            ),
        ));
    }
    if summary.passed == 0 {
        return Err(EvidenceRefusal::new(
            "assertion-free: files.trace contains no passing Expect step",
            producing_command("trace", &bundle_dir),
        ));
    }
    let actions =
        std::fs::read_to_string(path_of("trace_actions").unwrap_or_default()).unwrap_or_default();
    if !actions.lines().any(|line| line.contains("Expect \"")) {
        return Err(EvidenceRefusal::new(
            "incomplete: files.trace_actions lists no `Expect \"` step",
            producing_command("trace_actions", &bundle_dir),
        ));
    }

    // 5. Polish run passed, or (cas-e371, GH #1023 finding 1) introduced no
    // finding the base build did not already have. A narrow delivery on a
    // page with an older visual backlog is judged on what it changed; the
    // backlog is the base run's, and the page's follow-up work.
    let visual_qa_json = path_of("visual_qa_json").unwrap_or_default();
    let delivered_label = format!("the delivered commit {}", short(ctx.delivered_head));
    let run_command = || {
        producing_command("visual_qa_json", &bundle_dir).replace(
            "<url>",
            "<a local URL serving a build of the delivered commit>",
        )
    };
    match manifest.visual_qa_status.as_str() {
        // Markdown and stdout are retained as evidence, but their presentation
        // varies by script and source count. The JSON run report is the verdict
        // authority (GH #1017/#1025); no hand-written PASS markers are needed.
        "pass" => check_visual_qa_run_at(
            &visual_qa_json,
            delivered_time,
            &delivered_label,
            deployed_origin.as_deref(),
        )
        .map_err(|problem| {
            // cas-f426: a remote run without a declaration learns the
            // deployed-origin route instead of only "run it locally".
            let command = if deployed_origin.is_none() && problem.contains(REMOTE_RUN_PROBLEM) {
                format!(
                    "{}; {}",
                    run_command(),
                    deployed_origins::setup_hint(ctx.deployed_origins)
                )
            } else {
                run_command()
            };
            EvidenceRefusal::new(problem, command)
        })?,
        "scoped" => {
            let Some(relative) = files
                .visual_qa_baseline_json
                .as_deref()
                .filter(|value| !value.trim().is_empty())
            else {
                return Err(missing_key("visual_qa_baseline_json"));
            };
            let baseline = resolve_bundle_file(&bundle_dir, "visual_qa_baseline_json", relative)?;
            check_visual_qa_scoped_at(
                &visual_qa_json,
                &baseline,
                delivered_time,
                &delivered_label,
                deployed_origin.as_deref(),
            )
            .map_err(|problem| {
                EvidenceRefusal::new(
                    problem,
                    producing_command("visual_qa_baseline_json", &bundle_dir),
                )
            })?;
        }
        other => {
            return Err(EvidenceRefusal::new(
                format!(
                    "missing polish proof: visual_qa_status is {other:?} (\"pass\", or \"scoped\" with a base-build run, closes without a supervisor override)"
                ),
                format!(
                    "{}; if the script is unavailable, ask the supervisor with a blocker=true message for a supervisor_override",
                    producing_command("visual_qa_stdout", &bundle_dir)
                ),
            ));
        }
    }

    // cas-a6ab: an authenticated run must not carry its credentials.
    if manifest.deployed.is_some() {
        let mut scanned = listed.clone();
        scanned.extend(pair_files.baseline);
        check_no_secrets(&bundle_dir, &scanned)?;
    }

    // 6. Critique floor.
    for dimension in RUBRIC {
        match manifest.critique_score.get(dimension) {
            Some(score) if (0..=5).contains(score) => {}
            _ => {
                return Err(EvidenceRefusal::new(
                    format!("missing the critique score for `{dimension}` (0–5)"),
                    producing_command("critique", &bundle_dir),
                ));
            }
        }
    }
    let below: Vec<String> = RUBRIC
        .iter()
        .filter_map(|dimension| {
            let score = manifest.critique_score[*dimension];
            let floor = if FLOOR_DIMENSIONS.contains(dimension) {
                FLOOR as i64
            } else {
                1
            };
            (score < floor).then(|| format!("{dimension}={score} (floor {floor})"))
        })
        .collect();
    if !below.is_empty() {
        return Err(EvidenceRefusal::new(
            format!("below the polish floor: {}", below.join(", ")),
            "improve the surface, re-score it with the cas-ui-craft rubric, and rewrite critique.md and critique_score".to_string(),
        ));
    }

    Ok(BundleReceipt {
        manifest: manifest_path,
        head_sha: manifest.head_sha,
        passed_expects: summary.passed,
        rebound_paths,
        advisories,
    })
}

/// Registry metadata may change without changing what this delivery must prove.
/// Compare committed selections through the same engine used by close and QA.
fn checked_rebind_paths(
    ctx: &EvidenceContext<'_>,
    from: &str,
    to: &str,
    rerun: &str,
) -> Result<Vec<String>, EvidenceRefusal> {
    use std::collections::{BTreeMap, BTreeSet};
    let unreadable =
        |error| EvidenceRefusal::new(format!("uncheckable QA evidence rebind: {error}"), rerun);
    // This follows the path proof. A failed Git read is not a stale-build verdict.
    let diff = crate::qa_impact::io::git(ctx.repo, &["diff", "--name-only", from, to, "--"])
        .map_err(|error| unreadable(error.to_string()))?;
    let paths: Vec<String> = diff.lines().map(str::to_owned).collect();
    let registry = ctx
        .rebind_scope
        .map(|(qa, _)| qa.registry.path.as_str())
        .unwrap_or(crate::qa_registry::DEFAULT_PATH);
    if !paths.iter().any(|path| path == registry) {
        return Ok(paths);
    }
    let (qa, files) = ctx.rebind_scope.ok_or_else(|| {
        unreadable("registry changed but the delivery's QA scope is unavailable".into())
    })?;
    let changes: Vec<_> = files
        .iter()
        .map(crate::qa_impact::Change::modified)
        .collect();
    let selected = |head| {
        crate::qa_impact::analyze(ctx.repo, qa, &changes, None, Some(head))
            .map(|impact| {
                let safety = impact.safety;
                let journeys = impact
                    .journeys
                    .into_iter()
                    .map(|journey| {
                        let invariants = journey
                            .invariants
                            .into_iter()
                            .map(|invariant| (invariant.id, (invariant.statement, invariant.check)))
                            .collect::<BTreeMap<_, _>>();
                        (
                            journey.id,
                            (
                                journey.status,
                                journey.kind,
                                journey.evidence_required,
                                invariants,
                            ),
                        )
                    })
                    .collect::<BTreeMap<_, _>>();
                (journeys, safety)
            })
            .map_err(|error| unreadable(error.to_string()))
    };
    let (before, before_safety) = selected(from)?;
    let (after, after_safety) = selected(to)?;
    let safety_changed = before_safety != after_safety;
    let changed: BTreeSet<_> = before
        .keys()
        .chain(after.keys())
        .filter(|id| before.get(*id) != after.get(*id))
        .collect();
    let mut affected = changed.clone();
    if safety_changed {
        affected.extend(before.keys());
        affected.extend(after.keys());
    }
    if !affected.is_empty() || safety_changed {
        let mut invariants = BTreeSet::new();
        for id in &affected {
            let old = before.get(*id).map(|(_, _, _, invariants)| invariants);
            let new = after.get(*id).map(|(_, _, _, invariants)| invariants);
            for key in old
                .into_iter()
                .flat_map(|m| m.keys())
                .chain(new.into_iter().flat_map(|m| m.keys()))
            {
                if old.and_then(|m| m.get(key)) != new.and_then(|m| m.get(key)) {
                    invariants.insert(key.as_str());
                }
            }
        }
        return Err(EvidenceRefusal::new(
            format!(
                "registry coverage changed: journeys [{}]; invariants [{}]; safety policy {}",
                affected
                    .iter()
                    .map(|id| id.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                invariants.into_iter().collect::<Vec<_>>().join(", "),
                if safety_changed {
                    "changed"
                } else {
                    "unchanged"
                },
            ),
            rerun,
        ));
    }
    Ok(paths)
}

/// cas-a6ab: the declaration half of a deployed-origin run: a recorded
/// reason, and an origin that is remote and configured for this project.
/// Returns the normalised origin.
fn check_deployed_declaration(
    ctx: &EvidenceContext<'_>,
    deployed: &DeployedEvidence,
    manifest_path: &Path,
) -> Result<String, EvidenceRefusal> {
    let fix = format!(
        "record deployed.origin, deployed.reason, deployed.deployed_sha and deployed.deployment_proof in {} ({CONTRACT_REFERENCE})",
        manifest_path.display()
    );
    if deployed.reason.trim().chars().count() < DEPLOYED_REASON_MIN_CHARS {
        return Err(EvidenceRefusal::new(
            "a deployed-origin run without its reason: deployed.reason must say why a local build could not be used (for example the backend's CORS rejecting localhost on its session endpoint)",
            fix,
        ));
    }
    let Some(origin) = url_origin(&deployed.origin) else {
        return Err(EvidenceRefusal::new(
            format!(
                "a deployed-origin run whose deployed.origin {:?} is not an http(s) origin",
                deployed.origin
            ),
            fix,
        ));
    };
    if is_local_origin(&origin) {
        return Err(EvidenceRefusal::new(
            format!(
                "a deployed-origin run that names a local origin ({origin}); a local build needs no deployed declaration"
            ),
            "remove `deployed` from bundle.json".to_string(),
        ));
    }
    if !deployed_origins::allows(ctx.deployed_origins, &origin) {
        let allowed: Vec<String> = ctx
            .deployed_origins
            .iter()
            .filter_map(|configured| deployed_origins::normalize(configured).ok())
            .collect();
        let mut added = allowed.clone();
        added.push(origin.clone());
        return Err(EvidenceRefusal::new(
            format!(
                "from the wrong origin: {origin} is not a configured deployed origin (qa.deployed_origins: {})",
                if allowed.is_empty() {
                    "none".to_string()
                } else {
                    allowed.join(", ")
                }
            ),
            format!(
                "run against a configured deployment, or have a supervisor add it in this project: `cas config set qa.deployed_origins {}` (per-deployment hosts take a pattern such as {})",
                added.join(","),
                deployed_origins::VERCEL_PATTERN_EXAMPLE
            ),
        ));
    }
    Ok(origin)
}

/// cas-a6ab: the binding half of a deployed-origin run: the deployment
/// served the delivered commit (or a descendant of it), and the recorded
/// proof says so.
fn check_deployed_binding(
    ctx: &EvidenceContext<'_>,
    deployed: &DeployedEvidence,
    listed: &[(String, PathBuf)],
    rerun: &str,
) -> Result<(), EvidenceRefusal> {
    let sha = deployed.deployed_sha.trim();
    if !is_full_sha(sha) {
        return Err(EvidenceRefusal::new(
            format!("unbound: deployed.deployed_sha {sha:?} is not a full 40-hex commit"),
            rerun.to_string(),
        ));
    }
    let covers = sha == ctx.delivered_head
        || git(
            ctx.repo,
            &["merge-base", "--is-ancestor", ctx.delivered_head, sha],
        )
        .is_some();
    if !covers {
        return Err(EvidenceRefusal::new(
            format!(
                "stale: the deployment served {} but the delivery is {} (deploy the delivered commit, then re-run against it)",
                short(sha),
                short(ctx.delivered_head)
            ),
            rerun.to_string(),
        ));
    }
    let proof = listed
        .iter()
        .find(|(key, _)| key == "deployed.deployment_proof")
        .map(|(_, path)| path.clone())
        .unwrap_or_default();
    let recorded = std::fs::read_to_string(&proof).unwrap_or_default();
    if !recorded.contains(sha) {
        return Err(EvidenceRefusal::new(
            format!(
                "unproven: deployed.deployment_proof ({}) does not name the deployed commit {}",
                proof.display(),
                short(sha)
            ),
            "record what the deployment reports about itself (its version endpoint or deployment metadata, naming the full commit) into the proof file".to_string(),
        ));
    }
    Ok(())
}

/// Largest single text or trace entry the secret scan reads.
const SECRET_SCAN_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// cas-a6ab: an authenticated deployed run must not carry credentials into
/// the bundle. Scans every listed text artifact, and every text entry of the
/// trace (Playwright records request headers there), naming the file and
/// the kind of secret, never its value. A saved storage-state file anywhere
/// in the bundle is refused by name.
fn check_no_secrets(
    bundle_dir: &Path,
    listed: &[(String, PathBuf)],
) -> Result<(), EvidenceRefusal> {
    let scrub = if listed.iter().any(|(key, _)| key == "trace") {
        format!("; {}", producing_command("trace", bundle_dir))
    } else {
        String::new()
    };
    let fix = format!(
        "re-record without credentials: saved storage-state files and real cookie/authorization values of 8 or more characters are refused; redact each entire value to exactly REDACTED, [REDACTED], <redacted>, ***, or empty before listing the trace; JWT, bearer and API tokens remain refused{scrub}"
    );
    if let Ok(entries) = std::fs::read_dir(bundle_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name.contains("storage-state") || name.contains("storagestate") {
                return Err(EvidenceRefusal::new(
                    format!(
                        "carrying credentials: {} is a saved browser storage state",
                        entry.path().display()
                    ),
                    fix,
                ));
            }
        }
    }
    for (key, path) in listed {
        let found = if key == "trace" {
            scan_trace_for_secrets(path)
        } else {
            scan_text_file_for_secrets(path)
        };
        if let Some((kind, place)) = found {
            return Err(EvidenceRefusal::new(
                format!(
                    "carrying credentials: files.{key} ({}{place}) contains {kind}",
                    path.display()
                ),
                fix,
            ));
        }
    }
    Ok(())
}

fn scan_text_file_for_secrets(path: &Path) -> Option<(&'static str, String)> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > SECRET_SCAN_MAX_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    // Images and video are binary; only text can carry a copied header.
    let text = std::str::from_utf8(&bytes).ok()?;
    first_secret(text).map(|kind| (kind, String::new()))
}

fn scan_trace_for_secrets(path: &Path) -> Option<(&'static str, String)> {
    let file = std::fs::File::open(path).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;
    for index in 0..archive.len() {
        let Ok(mut entry) = archive.by_index(index) else {
            continue;
        };
        if entry.size() > SECRET_SCAN_MAX_BYTES {
            continue;
        }
        let name = entry.name().to_string();
        let mut bytes = Vec::new();
        if entry.read_to_end(&mut bytes).is_err() {
            continue;
        }
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        if let Some(kind) = first_secret(text) {
            return Some((kind, format!(" entry {name}")));
        }
    }
    None
}

fn missing_key(key: &str) -> EvidenceRefusal {
    EvidenceRefusal::new(
        format!("incomplete: bundle.json lists no files.{key}"),
        format!("produce `{key}` per {CONTRACT_REFERENCE} and list it in bundle.json"),
    )
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(8)]
}

/// The exact command that produces a bundle key (contract §2).
pub fn producing_command(key: &str, bundle_dir: &Path) -> String {
    let dir = bundle_dir.display();
    match key {
        "trace" => format!(
            "run the cas-qa-craft evidence spec under the Playwright test runner with trace {{ mode: 'on', snapshots: {{ dom, aria, screen }} }} and copy its test-results trace.zip into {dir}; for a signed-in run, scrub it first with node <skills-dir>/cas-ui-craft/scripts/visual-qa.mjs --scrub-trace <raw trace.zip> {dir}/trace.zip ({CONTRACT_REFERENCE})"
        ),
        "receipt" | "aria_yaml" | "aria_json" | "cells" | "a11y" => format!(
            "run the cas-qa-craft evidence spec with trace snapshots {{ dom, aria, screen }} and write {key} into {dir} ({CONTRACT_REFERENCE})"
        ),
        "trace_actions" => format!(
            "cd {dir} && npx playwright trace open trace.zip && npx playwright trace actions > trace-actions.txt; npx playwright trace close"
        ),
        "polish_screenshots" | "visual_qa" | "visual_qa_json" | "visual_qa_stdout" => format!(
            "node <skills-dir>/cas-ui-craft/scripts/visual-qa.mjs --strict --artifact-dir {dir}/visual-qa <url> > {dir}/visual-qa.stdout 2>&1"
        ),
        "visual_qa_baseline_json" => format!(
            "serve a build of the base commit (git merge-base <target> <head>) and run node <skills-dir>/cas-ui-craft/scripts/visual-qa.mjs --strict --artifact-dir {dir}/visual-qa-baseline <the same local pages>, then list visual-qa-baseline/visual-qa.json as files.visual_qa_baseline_json"
        ),
        "critique" => format!(
            "score what the delivery changed with the cas-ui-craft rubric into {dir}/critique.md and bundle.json critique_score"
        ),
        _ => format!("produce `{key}` per {CONTRACT_REFERENCE}"),
    }
}

fn resolve_inside_task_dir(
    ctx: &EvidenceContext<'_>,
    cited: &str,
) -> Result<PathBuf, EvidenceRefusal> {
    let candidate = expand_home(cited);
    let resolved = candidate.canonicalize().map_err(|_| {
        EvidenceRefusal::new(
            format!("missing: the cited {cited} does not exist"),
            cite_command(ctx),
        )
    })?;
    let root = ctx.task_artifacts_dir.canonicalize().map_err(|_| {
        EvidenceRefusal::new(
            format!(
                "missing: the task artifacts dir {} does not exist",
                ctx.task_artifacts_dir.display()
            ),
            cite_command(ctx),
        )
    })?;
    if !resolved.starts_with(&root) {
        return Err(EvidenceRefusal::new(
            format!(
                "outside the task: {cited} resolves to {} which is not under {}",
                resolved.display(),
                root.display()
            ),
            cite_command(ctx),
        ));
    }
    if resolved
        .strip_prefix(&root)
        .ok()
        .and_then(|relative| relative.components().next())
        .is_some_and(|first| first.as_os_str() == "independent-qa")
    {
        return Err(EvidenceRefusal::new(
            "an independent QA round's bundle; the implementer's own evidence belongs in qa/ or journeys/<id>/",
            cite_command(ctx),
        ));
    }
    Ok(resolved)
}

pub(crate) fn resolve_bundle_file(
    bundle_dir: &Path,
    key: &str,
    relative: &str,
) -> Result<PathBuf, EvidenceRefusal> {
    let candidate = bundle_dir.join(relative);
    match candidate.canonicalize() {
        Ok(resolved) if resolved.starts_with(bundle_dir) => Ok(resolved),
        Ok(resolved) => Err(EvidenceRefusal::new(
            format!(
                "escaping: files.{key} {relative} resolves outside the bundle to {}",
                resolved.display()
            ),
            format!("keep every listed file inside {}", bundle_dir.display()),
        )),
        Err(_) => Err(EvidenceRefusal::new(
            format!(
                "incomplete: files.{key} ({}) does not exist",
                candidate.display()
            ),
            producing_command(key, bundle_dir),
        )),
    }
}

/// Passed and failed `Expect` steps recorded in a Playwright trace.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExpectSummary {
    pub passed: usize,
    pub failed: usize,
}

/// Read `test.trace` from a Playwright trace zip and count final Expect steps.
/// Inner assertions retried by `expect.poll` or `toPass` are children of an
/// outer Expect step; only that outer step's outcome describes the test.
/// A top-level `error` event still counts as a failure.
pub fn trace_expect_summary(trace_zip: &Path) -> Result<ExpectSummary, String> {
    let file =
        std::fs::File::open(trace_zip).map_err(|error| format!("cannot be opened ({error})"))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|error| format!("is not a zip ({error})"))?;
    let mut body = String::new();
    archive
        .by_name("test.trace")
        .map_err(|_| {
            // cas-b10d: a library `context.tracing` zip records protocol calls,
            // not the test's outcome, so its assertions cannot be counted.
            "has no test.trace: record it with the Playwright test runner (trace: 'on'); a library context.tracing zip carries no test outcome".to_string()
        })?
        .read_to_string(&mut body)
        .map_err(|error| format!("test.trace is unreadable ({error})"))?;
    Ok(expect_summary_from_events(&body))
}

fn expect_summary_from_events(body: &str) -> ExpectSummary {
    // Playwright writes callId=stepId and parentId=the enclosing test step.
    // Collect the full graph before outcomes because a trace can interleave
    // child and parent `after` events, and a custom poll message can hide the
    // word "poll" in the outer title. An Expect ancestor identifies retries.
    let mut steps = std::collections::HashMap::new();
    for event in body
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
    {
        if event.get("type").and_then(|value| value.as_str()) != Some("before") {
            continue;
        }
        let Some(call) = event.get("callId").and_then(|value| value.as_str()) else {
            continue;
        };
        let title = event
            .get("title")
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        let expect = event.get("method").and_then(|value| value.as_str()) == Some("expect")
            || title.starts_with("Expect \"");
        let parent = event
            .get("parentId")
            .and_then(|value| value.as_str())
            .map(str::to_string);
        steps.insert(call.to_string(), (parent, expect));
    }
    let mut summary = ExpectSummary::default();
    for event in body
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
    {
        let kind = event
            .get("type")
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        let call = event
            .get("callId")
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        match kind {
            "after"
                if steps.get(call).is_some_and(|(_, expect)| *expect)
                    && !expect_has_expect_ancestor(call, &steps) =>
            {
                if event.get("error").is_some_and(|error| !error.is_null()) {
                    summary.failed += 1;
                } else {
                    summary.passed += 1;
                }
            }
            "error" => summary.failed += 1,
            _ => {}
        }
    }
    summary
}

fn expect_has_expect_ancestor(
    call: &str,
    steps: &std::collections::HashMap<String, (Option<String>, bool)>,
) -> bool {
    let mut seen = std::collections::HashSet::new();
    let mut parent = steps.get(call).and_then(|(parent, _)| parent.as_deref());
    while let Some(id) = parent {
        if !seen.insert(id) {
            break;
        }
        let Some((next, is_expect)) = steps.get(id) else {
            break;
        };
        if *is_expect {
            return true;
        }
        parent = next.as_deref();
    }
    false
}

/// Validate `<task>/LEDGER.md` for a demo-only (non-web) delivery: present,
/// non-empty and fresher than the delivered commit. A real-build PASS or a
/// deployed-verification deferral is required; the close handler authenticates
/// deferred owners and records their post-deploy obligations.
pub fn validate_ledger(ctx: &EvidenceContext<'_>) -> Result<PathBuf, EvidenceRefusal> {
    validate_ledger_receipt(ctx).map(|receipt| receipt.0)
}

/// API evidence has two files: the ledger is the HTTP transcript itself.
pub(crate) fn validate_api_evidence(ctx: &EvidenceContext<'_>) -> Result<PathBuf, EvidenceRefusal> {
    let fix = "capture request:, status: and body: per changed status/refusal in LEDGER.md against the named real build; record head_sha: and origin:, plus contracts.diff against vendored fixtures (cas-qa-craft references/evidence-bundle.md)";
    let refuse = |problem: &str| EvidenceRefusal::new(problem, fix);
    let root = ctx
        .task_artifacts_dir
        .canonicalize()
        .map_err(|_| refuse("missing API evidence directory"))?;
    let mut files = Vec::new();
    for name in ["LEDGER.md", "contracts.diff"] {
        let path = resolve_bundle_file(&root, name, name)?;
        if !path.is_file() {
            return Err(refuse(&format!("API evidence {name} is not a file")));
        }
        if committer_time(ctx.repo, ctx.delivered_head)
            .is_some_and(|at| mtime_secs(&path).is_none_or(|mtime| mtime < at))
        {
            return Err(refuse(&format!(
                "stale API evidence: {name} predates the delivered commit"
            )));
        }
        files.push((name.to_string(), path));
    }
    check_no_secrets(&root, &files)?;
    let ledger = &files[0].1;
    let body = std::fs::read_to_string(ledger).map_err(|_| refuse("unreadable HTTP transcript"))?;
    let field = |name: &str| {
        body.lines()
            .find_map(|line| line.strip_prefix(name))
            .map(str::trim)
    };
    if field("head_sha:") != Some(ctx.delivered_head) {
        return Err(refuse(
            "API transcript head_sha does not match the delivered commit",
        ));
    }
    let origin = field("origin:")
        .and_then(url_origin)
        .ok_or_else(|| refuse("API transcript has no HTTP origin"))?;
    if !is_local_origin(&origin) {
        if !deployed_origins::allows(ctx.deployed_origins, &origin) {
            return Err(EvidenceRefusal::new(
                "API origin is not in qa.deployed_origins",
                format!(
                    "{fix}; or have a supervisor add the deployment with `cas config set qa.deployed_origins <origin>[,<origin>]`"
                ),
            ));
        }
        let sha = field("deployed_sha:").unwrap_or_default();
        if !is_full_sha(sha)
            || (sha != ctx.delivered_head
                && git(
                    ctx.repo,
                    &["merge-base", "--is-ancestor", ctx.delivered_head, sha],
                )
                .is_none())
            || !field("deployment_proof:").is_some_and(|proof| proof.contains(sha))
        {
            return Err(refuse(
                "API deployment needs deployed_sha covering this commit and deployment_proof from its version endpoint, inline in LEDGER.md",
            ));
        }
    }
    let requests: Vec<_> = body
        .lines()
        .filter_map(|line| line.strip_prefix("request:"))
        .collect();
    let statuses: Vec<_> = body
        .lines()
        .filter_map(|line| line.strip_prefix("status:"))
        .collect();
    let bodies = body
        .lines()
        .filter(|line| line.starts_with("body:"))
        .count();
    if requests.is_empty()
        || statuses.len() != requests.len()
        || bodies != requests.len()
        || requests.iter().any(|request| {
            let mut parts = request.split_whitespace();
            !matches!(
                parts.next(),
                Some("GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS")
            ) || parts.next().and_then(url_origin).as_deref() != Some(origin.as_str())
        })
        || statuses.iter().any(|status| {
            !status
                .trim()
                .parse::<u16>()
                .is_ok_and(|code| (100..=599).contains(&code))
        })
    {
        return Err(refuse(
            "API transcript needs matching HTTP request, numeric status and body captures",
        ));
    }
    Ok(ledger.clone())
}

/// A deployed check deferred to a registered supervisor. This is not a PASS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeferredDeployedVerification {
    pub row_id: String,
    pub owner: String,
    pub ledger: PathBuf,
}

fn validate_ledger_receipt(
    ctx: &EvidenceContext<'_>,
) -> Result<(PathBuf, Vec<DeferredDeployedVerification>), EvidenceRefusal> {
    let ledger = ctx.task_artifacts_dir.join("LEDGER.md");
    let command = format!(
        "walk the demo_statement and write the evidence ledger to {} (cas-qa-craft references/evidence-ledger.md)",
        ledger.display()
    );
    let body = std::fs::read_to_string(&ledger).map_err(|_| {
        EvidenceRefusal::new(
            format!("missing: no ledger at {}", ledger.display()),
            command.clone(),
        )
    })?;
    if body.trim().is_empty() {
        return Err(EvidenceRefusal::new(
            format!("empty: {} has no rows", ledger.display()),
            command,
        ));
    }
    if let Some(delivered) = committer_time(ctx.repo, ctx.delivered_head)
        && mtime_secs(&ledger).is_some_and(|mtime| mtime < delivered)
    {
        return Err(EvidenceRefusal::new(
            format!(
                "stale: {} predates the delivered commit {}",
                ledger.display(),
                short(ctx.delivered_head)
            ),
            command,
        ));
    }
    let report = crate::qa_ledger::check(&ledger, 1);
    if !report.ok {
        return Err(EvidenceRefusal::new(
            report.refusal(),
            format!("cas qa ledger check {}", ledger.display()),
        ));
    }
    let has_pass = report
        .rows
        .iter()
        .any(|row| row.verdict == crate::qa_ledger::Verdict::Pass && row.label == "real-build");
    let deferred: Vec<_> = report
        .rows
        .iter()
        .filter_map(|row| {
            row.deferred_owner()
                .map(|owner| DeferredDeployedVerification {
                    row_id: row.id.clone(),
                    owner: owner.into(),
                    ledger: ledger.clone(),
                })
        })
        .collect();
    if !has_pass && deferred.is_empty() {
        return Err(EvidenceRefusal::new(
            format!(
                "unproven: {} has no row with verdict PASS and label real-build",
                ledger.display()
            ),
            command,
        ));
    }
    Ok((ledger, deferred))
}

/// First line of a passing cas-cli-craft `scripts/terminal-qa.mjs` report.
pub const TERMINAL_QA_PASS: &str = "terminal-qa: PASS";

/// Validate a terminal-qa receipt under `<task>/terminal-qa/`: some
/// `report.md` whose first line is a PASS receipt and which is at least as
/// fresh as the delivered commit.
pub fn validate_terminal_qa(ctx: &EvidenceContext<'_>) -> Result<PathBuf, EvidenceRefusal> {
    let root = ctx.task_artifacts_dir.join("terminal-qa");
    let command = format!(
        "node <skills-dir>/cas-cli-craft/scripts/terminal-qa.mjs --label <command> --out {}/<command> -- <command> (cas-cli-craft step 7)",
        root.display()
    );
    let delivered = committer_time(ctx.repo, ctx.delivered_head);
    let mut reports = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.file_name().is_some_and(|name| name == "report.md") {
                reports.push(path);
            }
        }
    }
    if reports.is_empty() {
        return Err(EvidenceRefusal::new(
            format!(
                "missing: the diff changes terminal rendering and {} holds no terminal-qa report.md",
                root.display()
            ),
            command,
        ));
    }
    reports.sort();
    let mut stale = None;
    for report in &reports {
        let first = std::fs::read_to_string(report)
            .unwrap_or_default()
            .lines()
            .next()
            .unwrap_or_default()
            .trim()
            .to_string();
        if !first.starts_with(TERMINAL_QA_PASS) {
            continue;
        }
        if delivered.is_some_and(|time| mtime_secs(report).is_some_and(|mtime| mtime < time)) {
            stale = Some(report.clone());
            continue;
        }
        return Ok(report.clone());
    }
    Err(EvidenceRefusal::new(
        match stale {
            Some(report) => format!(
                "stale: {} passed before the delivered commit {}",
                report.display(),
                short(ctx.delivered_head)
            ),
            None => format!(
                "failing: no report.md under {} starts with `{TERMINAL_QA_PASS}`",
                root.display()
            ),
        },
        command,
    ))
}

/// One skip marker the delivery adds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkipMarker {
    pub file: String,
    pub line: usize,
    pub marker: &'static str,
    /// `Some(reason)` when a `cas-allow-skip:` reason accompanies it.
    pub allowed: Option<String>,
}

const SKIP_MARKERS: [&str; 12] = [
    "test.describe.fixme(",
    "test.describe.skip(",
    "test.describe.only(",
    "test.fixme(",
    "test.skip(",
    "test.only(",
    "describe.skip(",
    "describe.only(",
    "it.skip(",
    "it.only(",
    "xdescribe(",
    "xit(",
];

/// Whether a path is a JS/TS test file whose skip markers the gate reads.
pub fn is_js_test_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let file = lower.rsplit('/').next().unwrap_or(&lower);
    let scripted = [".js", ".jsx", ".ts", ".tsx", ".mjs", ".cjs", ".mts", ".cts"]
        .iter()
        .any(|ext| file.ends_with(ext));
    let in_dir =
        |dir: &str| lower.starts_with(&format!("{dir}/")) || lower.contains(&format!("/{dir}/"));
    scripted
        && (file.contains(".spec.")
            || file.contains(".test.")
            || ["e2e", "tests", "test", "__tests__"]
                .iter()
                .any(|dir| in_dir(dir)))
}

fn marker_in(line: &str) -> Option<&'static str> {
    SKIP_MARKERS.iter().copied().find(|marker| {
        line.match_indices(marker).any(|(index, _)| {
            // `xit(` / `it.skip(` must not match inside `exit(` / `unit.skip(`.
            index == 0
                || !line[..index]
                    .chars()
                    .next_back()
                    .is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '$')
        })
    })
}

fn allow_reason(line: &str) -> Option<String> {
    let index = line.find(ALLOW_SKIP)?;
    let reason = line[index + ALLOW_SKIP.len()..]
        .trim()
        .trim_end_matches("*/")
        .trim();
    (!reason.is_empty()).then(|| reason.to_string())
}

/// Playwright's runtime skip states its reason as a string argument (GH #1877):
/// `test.skip("reason")` or `test.skip(condition, "reason")`. A declaration,
/// `test.skip("title", async () => …)`, and a bare or condition-only call
/// state none. `test.fixme` keeps requiring `cas-allow-skip`.
fn runtime_skip_reason(line: &str) -> Option<String> {
    let start = line.find("test.skip(")? + "test.skip(".len();
    let mut args = vec![String::new()];
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut chars = line[start..].chars();
    while let Some(ch) = chars.next() {
        let current = args.last_mut().expect("one argument");
        if let Some(open) = quote {
            current.push(ch);
            if ch == '\\' {
                current.extend(chars.next());
            } else if ch == open {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' | '`' => quote = Some(ch),
            '(' | '[' | '{' => depth += 1,
            ')' if depth == 0 => {
                let args: Vec<&str> = args.iter().map(|arg| arg.trim()).collect();
                let reason = match args.as_slice() {
                    [reason] => reason,
                    [condition, reason] if !string_literal(condition) => reason,
                    _ => return None,
                };
                return string_literal(reason)
                    .then(|| reason[1..reason.len() - 1].trim().to_string())
                    .filter(|reason| !reason.is_empty());
            }
            ')' | ']' | '}' => depth = depth.checked_sub(1)?,
            ',' if depth == 0 => {
                args.push(String::new());
                continue;
            }
            _ => {}
        }
        args.last_mut().expect("one argument").push(ch);
    }
    None
}

fn string_literal(text: &str) -> bool {
    let mut chars = text.chars();
    match (chars.next(), chars.next_back()) {
        (Some(open @ ('\'' | '"' | '`')), Some(close)) => open == close && text.len() > 2,
        _ => false,
    }
}

/// Markers whose count did not increase in the same named test. A marker
/// removed from another test cannot authorize a new skip here (GH #1877).
fn existing_skip_sites(diff: &str) -> std::collections::BTreeSet<(String, usize, &'static str)> {
    type Sites = std::collections::BTreeMap<(Vec<String>, &'static str), Vec<usize>>;
    fn sites(path: &str, source: &str) -> Option<Sites> {
        fn walk(node: tree_sitter::Node<'_>, source: &str, scope: &[String], sites: &mut Sites) {
            let mut owner = scope.to_vec();
            if node.kind() == "call_expression"
                && let Some(function) = node.child_by_field_name("function")
                && let Ok(function) = function.utf8_text(source.as_bytes())
            {
                if let Some(args) = node.child_by_field_name("arguments") {
                    let mut cursor = args.walk();
                    let arguments: Vec<_> = args.named_children(&mut cursor).collect();
                    if matches!(function.split('.').next(), Some("test" | "it" | "describe"))
                        && arguments.iter().any(|arg| matches!(arg.kind(), "arrow_function" | "function_expression"))
                        && let Some(title) = arguments.first()
                        && matches!(title.kind(), "string" | "template_string")
                        && let Ok(title) = title.utf8_text(source.as_bytes())
                    {
                        owner.push(title[1..title.len() - 1].to_string());
                    }
                }
                if !owner.is_empty()
                    && let Some(marker) = marker_in(&format!("{function}("))
                {
                    sites.entry((owner.clone(), marker)).or_default().push(node.start_position().row + 1);
                }
            }
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                walk(child, source, &owner, sites);
            }
        }
        let mut parser = tree_sitter::Parser::new();
        let language = if path.ends_with("tsx") || path.ends_with("jsx") {
            tree_sitter_typescript::LANGUAGE_TSX
        } else { tree_sitter_typescript::LANGUAGE_TYPESCRIPT };
        parser.set_language(&language.into()).ok()?;
        let tree = parser.parse(source, None)?;
        if tree.root_node().has_error() { return None; }
        let mut result = Sites::new();
        walk(tree.root_node(), source, &[], &mut result);
        Some(result)
    }
    let mut files = std::collections::BTreeMap::<String, (String, String)>::new();
    let mut current = None;
    let mut in_hunk = false;
    for line in diff.lines() {
        if line.starts_with("diff --git") { current = None; in_hunk = false; }
        else if let Some(path) = line.strip_prefix("+++ b/") { current = Some(path.to_string()); }
        else if line.starts_with("@@") { in_hunk = true; }
        else if in_hunk && let Some(path) = current.as_ref() {
            let (old, new) = files.entry(path.clone()).or_default();
            if let Some(body) = line.strip_prefix('-').or_else(|| line.strip_prefix(' ')) {
                old.push_str(body); old.push('\n');
            }
            if let Some(body) = line.strip_prefix('+').or_else(|| line.strip_prefix(' ')) {
                new.push_str(body); new.push('\n');
            }
        }
    }
    let mut unchanged = std::collections::BTreeSet::new();
    for (path, (old, new)) in files {
        let (Some(old), Some(new)) = (sites(&path, &old), sites(&path, &new)) else { continue };
        for (identity, lines) in new {
            if old.get(&identity).is_some_and(|prior| prior.len() >= lines.len()) {
                unchanged.extend(lines.into_iter().map(|line| (path.clone(), line, identity.1)));
            }
        }
    }
    unchanged
}

/// Skip markers on the added lines of a `git diff -U<n>` body. A marker is
/// allowed when its own line or the line directly above it (added or
/// context) carries `cas-allow-skip: <reason>`.
pub fn added_skip_markers(diff: &str) -> Vec<SkipMarker> {
    let existing = existing_skip_sites(diff);
    let mut markers = Vec::new();
    let mut file: Option<String> = None;
    let mut new_line = 0usize;
    let mut previous: Option<String> = None;
    for raw in diff.lines() {
        if let Some(path) = raw.strip_prefix("+++ ") {
            file = path
                .strip_prefix("b/")
                .map(str::to_string)
                .filter(|_| path != "/dev/null");
            previous = None;
            continue;
        }
        if raw.starts_with("--- ") || raw.starts_with("diff --git") {
            continue;
        }
        if let Some(header) = raw.strip_prefix("@@") {
            new_line = header
                .split_whitespace()
                .find_map(|part| part.strip_prefix('+'))
                .and_then(|range| range.split(',').next())
                .and_then(|start| start.parse().ok())
                .unwrap_or(0);
            previous = None;
            continue;
        }
        let Some(path) = file.as_deref() else {
            continue;
        };
        if let Some(added) = raw.strip_prefix('+') {
            if is_js_test_file(path)
                && let Some(marker) = marker_in(added)
            {
                markers.push(SkipMarker {
                    file: path.to_string(),
                    line: new_line,
                    marker,
                    allowed: allow_reason(added)
                        .or_else(|| previous.as_deref().and_then(allow_reason))
                        .or_else(|| (marker == "test.skip(").then(|| runtime_skip_reason(added)).flatten())
                        .or_else(|| existing.contains(&(path.to_string(), new_line, marker))
                            .then(|| "unchanged existing marker in this test".to_string())),
                });
            }
            previous = Some(added.to_string());
            new_line += 1;
        } else if let Some(context) = raw.strip_prefix(' ') {
            previous = Some(context.to_string());
            new_line += 1;
        } else if raw.starts_with('-') {
            // Removed lines do not advance the new-file counter.
        } else {
            previous = None;
        }
    }
    markers
}

/// Full-file context restricted to changed JS/TS tests, so skip counts retain
/// their owning test on both sides. `None` when Git fails.
pub fn delivery_test_diff(repo: &Path, from: &str, to: &str, paths: &[String]) -> Option<String> {
    let tests: Vec<&String> = paths.iter().filter(|path| is_js_test_file(path)).collect();
    if tests.is_empty() {
        return Some(String::new());
    }
    let mut args: Vec<String> = vec![
        "diff".into(),
        "--unified=2147483647".into(),
        "--no-color".into(),
        "--no-ext-diff".into(),
        from.into(),
        to.into(),
        "--".into(),
    ];
    args.extend(tests.into_iter().cloned());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = Command::new("git")
        .args(&refs)
        .current_dir(repo)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The commit range a delivery contributes: `merge-base(target, head)..head`
/// before it merges; after it merges, the first merge on the ancestry path
/// from `head` to `target` that brings `head` in through a merged parent
/// (`M^1..M`), skipping the lane's own target syncs. A merge on the target's first-parent
/// chain is the integration receipt itself and contributes `head^1..head`;
/// non-merge squash/FF receipts use the recorded delivery base when known,
/// otherwise their own parent (cas-420af). Later target merges cannot replace
/// their diff. `None` when Git cannot resolve a boundary.
pub fn delivery_range(
    repo: &Path,
    head: &str,
    target: &str,
    recorded_base: Option<&str>,
) -> Option<(String, String)> {
    let merged = git(repo, &["merge-base", "--is-ancestor", head, target]).is_some();
    if merged {
        // GH #1181 / cas-a173: any receipt on the target's first-parent
        // chain is already integrated, whether merged or squash/FF. A
        // worker-tip sync merge is not on that chain: retain the ancestry
        // search for its later integration merge to exclude incoming code.
        if receipt_on_first_parent(repo, head, target)? {
            let base = if git(repo, &["rev-parse", "--verify", &format!("{head}^2")]).is_none() {
                receipt_delivery_base(repo, head, recorded_base)?
            } else {
                format!("{head}^1")
            };
            return Some((base, head.to_string()));
        }
        let merges = git(
            repo,
            &[
                "rev-list",
                "--ancestry-path",
                "--merges",
                "--reverse",
                &format!("{head}..{target}"),
            ],
        )?;
        // cas-cca7: the integration merge brings `head` in through a merged
        // (non-first) parent. A merge with `head` on its first-parent side is
        // the lane syncing its target; its first-parent diff is incoming
        // target content, so measuring it charges other tasks' files here.
        let merge = merges
            .lines()
            .map(str::trim)
            .find(|merge| merge_brings_in(repo, merge, head))
            .or_else(|| merges.lines().next().map(str::trim))?
            .to_string();
        Some((format!("{merge}^1"), merge))
    } else {
        Some((git(repo, &["merge-base", target, head])?, head.to_string()))
    }
}

/// Bound the first-parent search to the receipt's parent, rather than walking
/// the target to its root. Unlike --boundary, this cannot mistake a merged
/// second parent for a first-parent receipt. Roots have no delivery boundary.
pub(crate) fn receipt_on_first_parent(repo: &Path, head: &str, target: &str) -> Option<bool> {
    let full_head = git(
        repo,
        &["rev-parse", "--verify", &format!("{head}^{{commit}}")],
    )?;
    let commits = git(
        repo,
        &["rev-list", "--first-parent", &format!("{head}^1..{target}")],
    )?;
    Some(commits.lines().any(|commit| commit == full_head))
}

/// A recorded base must resolve and precede the receipt. An unreadable supplied
/// boundary cannot silently narrow a multi-commit delivery to its last commit.
pub(crate) fn receipt_delivery_base(
    repo: &Path,
    head: &str,
    recorded_base: Option<&str>,
) -> Option<String> {
    let base = recorded_base
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{head}^1"));
    let full_base = git(
        repo,
        &["rev-parse", "--verify", &format!("{base}^{{commit}}")],
    )?;
    let full_head = git(
        repo,
        &["rev-parse", "--verify", &format!("{head}^{{commit}}")],
    )?;
    if full_base == full_head {
        return None;
    }
    git(
        repo,
        &["merge-base", "--is-ancestor", &full_base, &full_head],
    )?;
    Some(base)
}

/// Whether `head` reaches `merge` through one of its non-first parents.
fn merge_brings_in(repo: &Path, merge: &str, head: &str) -> bool {
    git(repo, &["rev-list", "--parents", "-n", "1", merge]).is_some_and(|line| {
        line.split_whitespace()
            .skip(2)
            .any(|parent| git(repo, &["merge-base", "--is-ancestor", head, parent]).is_some())
    })
}

/// Reviewable paths changed over a range; deletions and whitespace-only
/// changes cannot require a UI evidence bundle.
pub fn range_paths(repo: &Path, from: &str, to: &str) -> Option<Vec<String>> {
    content_paths(repo, from, to).ok()
}

/// Paths `from..to` adds, copies, modifies, renames or retypes beyond
/// whitespace (GH #1027/#1037).
///
/// cas-aa97: older Git (measured: Apple Git 2.50.1, which the capped test
/// runner resolves on macOS) ignores `-w` for `--name-only` and lists
/// whitespace-only edits. `--quiet` honours `-w` on every build, so each
/// listed path is confirmed with it.
pub(crate) fn content_paths(repo: &Path, from: &str, to: &str) -> Result<Vec<String>, String> {
    let listing = Command::new("git")
        .args([
            "diff",
            "-w",
            "--diff-filter=ACMRT",
            "--name-only",
            "-z",
            from,
            to,
            "--",
        ])
        .current_dir(repo)
        .output()
        .map_err(|error| format!("git diff failed to start: {error}"))?;
    if !listing.status.success() {
        return Err(format!(
            "git diff {from} {to} failed: {}",
            String::from_utf8_lossy(&listing.stderr).trim()
        ));
    }
    let mut paths = Vec::new();
    for path in String::from_utf8_lossy(&listing.stdout)
        .split('\0')
        .filter(|path| !path.is_empty())
    {
        let probe = Command::new("git")
            .args([
                "diff",
                "-w",
                "--quiet",
                "--diff-filter=ACMRT",
                from,
                to,
                "--",
            ])
            // `--name-only` paths are top-relative; so is this pathspec (cas-833c).
            .arg(format!(":(top,literal){path}"))
            .current_dir(repo)
            .status()
            .map_err(|error| format!("git diff failed to start: {error}"))?;
        match probe.code() {
            Some(0) => {}
            Some(1) => paths.push(path.to_string()),
            _ => {
                return Err(format!(
                    "git diff -w --quiet {from} {to} -- {path} failed: {probe}"
                ));
            }
        }
    }
    Ok(paths)
}

/// What the implementer must show for a user-facing delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceTier {
    /// Not user-facing: no evidence required.
    None,
    /// Web surface touched: the cas-c3b8 bundle.
    Bundle,
    /// demo_statement only, no web surface in the diff: the evidence ledger
    /// with a real-build PASS row, plus a cas-cli-craft terminal-qa PASS
    /// receipt when the diff changes command output. Interactive TUI/PTY
    /// surfaces can use the ledger alone, as classified by the close gate.
    Ledger { terminal_qa: bool },
}

/// Result of the close gate when it does not reject.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GatePass {
    /// Decision-note lines to append at close (allowed skips, receipts).
    pub notes: Vec<String>,
    /// The close handler must authenticate each owner before accepting these.
    pub deferred_deployed: Vec<DeferredDeployedVerification>,
}

/// Run the evidence and skip-marker checks and render the rejection text.
/// `reasons` explain why the delivery is user-facing (empty for `None`).
pub fn run_close_gate(
    ctx: &EvidenceContext<'_>,
    tier: EvidenceTier,
    reasons: &[String],
    skip_markers: &[SkipMarker],
) -> Result<GatePass, String> {
    run_close_gate_with_write_dir(ctx, tier, reasons, skip_markers, ctx.task_artifacts_dir)
}

/// Read historical evidence from `ctx`, but direct replacement evidence to
/// the current project namespace. The problem retains the historical path.
// gate-audit[forward]: G-53 Computes the close QA evidence rejection; accepting close producer tags the result.
pub fn run_close_gate_with_write_dir(
    ctx: &EvidenceContext<'_>,
    tier: EvidenceTier,
    reasons: &[String],
    skip_markers: &[SkipMarker],
    write_dir: &Path,
) -> Result<GatePass, String> {
    let mut pass = GatePass::default();
    let blocked: Vec<&SkipMarker> = skip_markers
        .iter()
        .filter(|marker| marker.allowed.is_none())
        .collect();
    if !blocked.is_empty() {
        let list = blocked
            .iter()
            .map(|marker| {
                format!(
                    "{}:{} `{}`",
                    marker.file,
                    marker.line,
                    marker.marker.trim_end_matches('(')
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "TASK CLOSE REJECTED: {task} adds test skip/focus markers without a stated reason: {list}. \
             A fixme or skip turns a failing check into a green run, and `.only` silently drops every other test. \
             Remove the marker and fix the test or the product. If the skip is deliberate (for example a real browser limitation), \
             put `// {ALLOW_SKIP} <reason>` on the marker's line or the line above it, then retry close.",
            task = ctx.task_id,
        ));
    }
    for marker in skip_markers {
        if let Some(reason) = marker.allowed.as_deref() {
            pass.notes.push(format!(
                "Allowed skip marker {}:{} `{}` — {reason}",
                marker.file,
                marker.line,
                marker.marker.trim_end_matches('(')
            ));
        }
    }
    let why = reasons.join("; ");
    let reject = |refusal: EvidenceRefusal, what: &str| {
        let mut command = refusal.command.replace(
            ctx.task_artifacts_dir.to_string_lossy().as_ref(),
            write_dir.to_string_lossy().as_ref(),
        );
        // Generic repair hints (for example malformed manifests) do not name
        // a path. Historical evidence is read-only to factory workers, so
        // make the writable replacement and its citation explicit as well.
        if ctx.task_artifacts_dir != write_dir
            && !command.contains(write_dir.to_string_lossy().as_ref())
        {
            let write_ctx = EvidenceContext {
                task_artifacts_dir: write_dir,
                ..*ctx
            };
            command.push_str(&format!("; {}", cite_command(&write_ctx)));
        }
        format!(
            "TASK CLOSE REJECTED: {task} is user-facing ({why}) and its {what} is {problem}. \
             Next: {command}. Then retry close. Contract: {CONTRACT_REFERENCE}.",
            task = ctx.task_id,
            problem = refusal.problem,
            command = command,
        )
    };
    if tier != EvidenceTier::None && reasons.iter().any(|reason| reason.starts_with("api:")) {
        let transcript =
            validate_api_evidence(ctx).map_err(|refusal| reject(refusal, "API evidence"))?;
        pass.notes.push(format!(
            "API HTTP transcript and contract diff accepted: {}.",
            transcript.display()
        ));
    }
    match tier {
        EvidenceTier::None => {}
        EvidenceTier::Bundle => {
            let receipt =
                validate_bundle(ctx).map_err(|refusal| reject(refusal, "QA evidence bundle"))?;
            pass.notes.push(format!(
                "QA evidence bundle accepted: {} (head {}, {} passing Expect step(s)).",
                receipt.manifest.display(),
                short(&receipt.head_sha),
                receipt.passed_expects
            ));
            pass.notes.extend(receipt.advisories);
            if let Some(paths) = receipt.rebound_paths {
                pass.notes.push(format!(
                    "QA evidence rebind: {} -> {}; product inputs and selected QA coverage unchanged; changed paths: {}.",
                    receipt.head_sha, ctx.delivered_head, paths.join(", ")
                ));
            }
        }
        EvidenceTier::Ledger { terminal_qa } => {
            let (ledger, deferred) = validate_ledger_receipt(ctx)
                .map_err(|refusal| reject(refusal, "QA evidence ledger"))?;
            pass.deferred_deployed = deferred;
            pass.notes.push(format!(
                "QA evidence ledger accepted: {}.",
                ledger.display()
            ));
            if terminal_qa {
                let report = validate_terminal_qa(ctx)
                    .map_err(|refusal| reject(refusal, "terminal-qa receipt"))?;
                pass.notes.push(format!(
                    "terminal-qa receipt accepted: {}.",
                    report.display()
                ));
            }
        }
    }
    Ok(pass)
}

#[cfg(test)]
#[path = "qa_evidence_tests.rs"]
mod tests;
