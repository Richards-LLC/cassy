//! Marker syntax is independent of cas-playwright-tests coverage/optional-lane policy.
//! QA evidence close gate (cas-0cd5).
//!
//! Runs on every delivery close, immediately before the factory merge gate.
//! A user-facing delivery can then neither park for merge (and so never gets
//! an independent reviewer spawned, cas-619f) nor finish its post-merge
//! re-close without valid implementer evidence for the delivered head. The
//! batch mode requires visual evidence at park and defers the journey walk to the staging receipt. The
//! same check refuses any delivery that adds test skip/focus markers without
//! a `cas-allow-skip:` reason.
//!
//! Eligibility is `qa_pass::user_facing_reasons`, shared with cas-619f.
//! Validation lives in `crate::qa_evidence`. Design:
//! `docs/qa/evidence-close-gate.md`.

use std::path::{Path, PathBuf};
use crate::bounded_process::Command;

use crate::tools::core::imports::*;
use crate::qa_evidence::{
    EvidenceContext, EvidenceTier, SkipMarker, added_skip_markers, delivery_range,
    delivery_test_diff, range_paths, run_close_gate_with_write_dir,
};
use crate::qa_pass::{
    catalog_journeys_for, first_user_facing_path, is_non_surface_path, user_facing_reasons,
};

use super::close_ops::resolve_branch_sha;

pub fn delivered_head(
    task: &Task,
    repo: &Path,
    _target_branch: &str,
    commit_receipt: Option<&str>,
) -> Option<String> {
    let rev = |spec: &str| resolve_branch_sha(repo, &format!("{spec}^{{commit}}"));
    if let Some(receipt) = commit_receipt
        .map(str::trim)
        .filter(|receipt| !receipt.is_empty())
        .and_then(rev)
    {
        return Some(receipt);
    }
    let branch = task
        .assignee
        .as_deref()
        .map(|assignee| super::close_ops::close_measured_factory_branch(repo, task, assignee))
        .or_else(|| super::close_ops::task_delivery_branch(repo, task));
    if let Some(tip) = branch.as_deref()
        .and_then(|branch| super::close_ops::delivery_branch_tip(repo, task, branch))
    {
        return Some(tip);
    }
    task.deliverables
        .factory_branch_anchor
        .as_deref()
        .and_then(rev)
        .or_else(|| rev("HEAD"))
}

pub(crate) fn evidence_tier(reasons: &[String], terminal_render: bool, owes_visual: bool) -> EvidenceTier {
    if owes_visual {
        EvidenceTier::Bundle
    } else if reasons.is_empty() {
        EvidenceTier::None
    } else {
        EvidenceTier::Ledger {
            terminal_qa: terminal_render,
        }
    }
}

/// A command's stdout capture cannot exercise a factory mouse event or PTY
/// resize. Those surfaces keep the real-build ledger requirement. Examine
/// every path so an interactive change cannot hide a command-output change.
fn requires_terminal_qa(paths: &[String], qa: &crate::config::QaConfig) -> bool {
    if qa.terminal_render_paths.is_empty() {
        return false;
    }
    // Older generated configs stored filename guesses such as *render*.
    // Those match PDF/HTML renderers and server logs too (GH #1212). Upgrade
    // only the two known complete default lists; custom paths are declarations
    // of terminal surfaces and retain their configured meaning.
    let old_defaults = [
        "**/ui/**",
        "**/tui/**",
        "**/*render*",
        "**/*output*",
        "**/*theme*",
        "**/*progress*",
    ];
    let old_default_list = old_defaults
        .iter()
        .all(|glob| qa.terminal_render_paths.iter().any(|path| path == glob))
        && qa
            .terminal_render_paths
            .iter()
            .all(|path| path == "**/cli/**" || old_defaults.contains(&path.as_str()));
    let render_paths = if old_default_list {
        std::borrow::Cow::Owned(crate::config::default_terminal_render_paths())
    } else {
        std::borrow::Cow::Borrowed(&qa.terminal_render_paths)
    };
    let required_output = [
        "**/cli/**".to_string(),
        "**/cas-mux/src/render.rs".to_string(),
        "**/cas-mux/src/pane/style.rs".to_string(),
        "**/cas-mux/src/pane/snapshot.rs".to_string(),
    ];
    paths
        .iter()
        .filter(|path| !is_non_surface_path(path))
        .any(|path| {
            let one = std::slice::from_ref(path);
            // Existing config files can retain the older default output globs,
            // without **/cli/**. A blanket cas-mux interaction glob likewise
            // must not hide dedicated drawing/styles behind an input exemption.
            // pane/mod.rs is mixed input/geometry code: its live interaction
            // still needs the real-build ledger rather than a stdout capture.
            first_user_facing_path(one, &required_output).is_some()
                || (first_user_facing_path(one, &render_paths).is_some()
                    && first_user_facing_path(one, &qa.terminal_interaction_paths).is_none())
        })
}

/// Run the gate. `Ok(notes)` carries decision-note lines to record on close;
/// `Err(message)` is the complete rejection text.
#[cfg(any(test, feature = "test-support"))]
pub fn qa_evidence_close_gate(
    cas_root: &Path,
    task: &Task,
    repo: &Path,
    target_branch: &str,
    commit_receipt: Option<&str>,
) -> Result<Vec<String>, String> {
    qa_evidence_close_gate_for_paths(
        cas_root,
        task,
        repo,
        target_branch,
        commit_receipt,
        None,
        None,
    ).map(|pass| pass.notes)
}

fn task_qa_artifacts_dir(cas_root: &Path, base: &Path, task: &Task) -> PathBuf {
    let [scoped, legacy] = crate::config::factory_task_artifact_dirs(cas_root, base, &task.id);
    let cited = crate::qa_evidence::cited_bundle_path(&task.notes);
    // Project evidence wins even over a historical citation. A flat task id
    // alone cannot identify its project; legacy evidence requires an explicit
    // task citation rather than an implicit same-id lookup.
    let legacy_cited = cited.as_deref().is_some_and(|path| {
        let path = crate::qa_evidence::expand_home(path);
        path.starts_with(&legacy) && std::fs::symlink_metadata(path).is_ok()
    });
    let scoped_evidence = scoped.join("LEDGER.md").exists()
        || scoped.join(crate::tools::core::task::repeat_review::FLOW_FILE_NAME).exists()
        || scoped.join("qa").exists()
        || scoped.join("terminal-qa").exists();
    if !scoped_evidence && legacy_cited
        && crate::config::canonical_factory_task_artifact_dir(base, &legacy).is_some()
    {
        legacy
    } else {
        scoped
    }
}

/// The task's resolved evidence directory, as the close gate reads it.
pub fn task_evidence_dir(cas_root: &Path, task: &Task) -> Result<PathBuf, String> {
    let config = crate::config::Config::load(cas_root).map_err(|e| e.to_string())?;
    let paths = crate::config::resolved_factory_artifact_paths(
        cas_root,
        config.factory().artifacts_root.as_deref(),
    );
    Ok(task_qa_artifacts_dir(cas_root, &paths.base, task))
}

pub fn check_batch_visual_evidence(
    cas_root: &Path,
    task: &Task,
    dir: &Path,
    repo: &Path,
    head: &str,
    base: Option<&str>,
) -> Result<Vec<PathBuf>, String> {
    let not_before = crate::qa_evidence::committer_time(repo, head)
        .ok_or_else(|| format!("cannot measure the delivered commit time for {head}"))?;
    let base = base.and_then(|reference| resolve_branch_sha(repo, &format!("{reference}^{{commit}}")));
    let qa = crate::config::Config::load(cas_root).map_err(|error| error.to_string())?.qa();
    crate::qa_evidence::check_batch_template_scope(dir, head, repo, &qa.registry.path)?;
    crate::qa_evidence::batch_visual_evidence(dir, not_before, head, base.as_deref(), repo, &qa.registry.path)
        .and_then(|sweep| {
            let mut reports = sweep.reports;
            reports.extend(crate::qa_ledger::check_visual_capture(dir, task, &sweep.captures)?);
            Ok(reports)
        })
        .or_else(|problem| {
            if has_tip_bound_images(cas_root, task, head, not_before) { Ok(Vec::new()) } else { Err(problem) }
        })
}

fn has_tip_bound_images(cas_root: &Path, task: &Task, head: &str, not_before: i64) -> bool {
    fn tokens(text: &str) -> impl Iterator<Item = &str> {
        text.split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
    }
    let names_head = |token: &str| token.len() >= 7 && token.bytes().all(|b| b.is_ascii_hexdigit()) && head.starts_with(token);
    let cited: std::collections::BTreeSet<&str> = cas_store::task_note_markers::note_blocks(&task.notes)
        .into_iter()
        .filter(|block| tokens(block).any(names_head))
        .flat_map(tokens)
        .collect();
    crate::artifacts::proof::committed_task_artifacts(cas_root, &task.id)
        .unwrap_or_default()
        .iter()
        .any(|artifact| {
            artifact.mime.starts_with("image/")
                && cited.contains(artifact.id.as_str())
                && chrono::DateTime::parse_from_rfc3339(&artifact.created_at)
                    .is_ok_and(|published| published.timestamp() >= not_before)
        })
}

fn batch_visual_refusal(repo: &Path, dir: &Path, task: &Task, head: &str, problem: String) -> String {
    let relative = "skills/cas-ui-craft/scripts/visual-qa.mjs";
    let mut scripts = vec![repo.join("scripts/visual-qa.mjs")];
    scripts.extend([".claude", ".codex", ".grok", ".opencode", "cas-cli/src/builtins"]
        .into_iter().map(|base| repo.join(base).join(relative)));
    if let Some(home) = dirs::home_dir() {
        scripts.extend([".cas/claude-base", ".cas/codex-base", ".claude", ".codex", ".grok", ".config/opencode", ".opencode"]
            .into_iter().map(|base| home.join(base).join(relative)));
    }
    scripts.extend(["CLAUDE_CONFIG_DIR", "CODEX_HOME"].into_iter().filter_map(std::env::var_os)
        .map(|base| PathBuf::from(base).join(relative)));
    if let Some(config) = std::env::var_os("XDG_CONFIG_HOME") {
        scripts.push(PathBuf::from(config).join("opencode").join(relative));
    }
    let sweep = dir.join("visual-qa");
    let sweep = sweep.to_string_lossy();
    let sweep = shell_words::quote(&sweep);
    let command = scripts.iter().find(|path| path.is_file()).map(|path| {
        let script = path.to_string_lossy();
        let script = shell_words::quote(&script);
        format!("printf 'Delivered local URL: '; IFS= read -r qa_url && npm exec --yes --package=playwright -- node {script} {} --artifact-dir {sweep} \"$qa_url\"", crate::qa_evidence::BATCH_SWEEP_FLAGS)
    }).unwrap_or_else(|| "Install or refresh the cas-ui-craft skill to obtain the runnable visual-qa.mjs sweep.".into());
    // gate[G-171 park as-of]: Batch visual evidence for a rendered delivery
    crate::gates::tag("G-171", format!(
        "QA EVIDENCE REJECTED: {problem}. Serve the delivered build and run the strict sweep:\n\n\
         {command}\n\n\
         Use --journey for interaction states. If the sweep has existing findings, sweep the same pages on the measured base into visual-qa-baseline. Cite the changed-state PNG in a PASS or FAIL row in LEDGER.md; use the URL path as the cell, followed by [state] for journey captures.\n\n\
         If the sweep cannot be run, only a logged supervisor waiver is accepted: `{}verification action=qa_waive task_id={} head_sha={head} summary=\"<reason>\"`.",
        crate::tools::core::guidance::caller_prefix(), task.id
    ))
}

fn own_sweep_refusal(task: &Task, head: &str, problem: String) -> String {
    crate::gates::tag("G-171", format!(
        "QA EVIDENCE REJECTED: this delivery's own sweep of {head} fails: {problem}. Fix the findings and sweep again, \
         or sweep the same pages on the measured base into visual-qa-baseline to show they predate the delivery. \
         A logged supervisor waiver also admits it: `{}verification action=qa_waive task_id={} head_sha={head} summary=\"<reason>\"`.",
        crate::tools::core::guidance::caller_prefix(), task.id
    ))
}

/// Format preflight before either verification-dispatch path mutates state.
/// Existing ledgers are checked even for no-code tasks, whose runtime gate skips.
// gate[G-52 park as-of]: QA ledger rejected and Tier 2 adversarial probe
// gate-audit[require_missing]: selector Selects the appropriate preflight phase; missing mandatory ledger remains checked at final park.
pub fn ledger_preflight(
    cas_root: &Path,
    task: &Task,
    require_missing: bool,
) -> Result<(), String> {
    let config = crate::config::Config::load(cas_root)
        .map_err(|e| crate::gates::tag("G-52", format!("QA LEDGER REJECTED: {e}")))?;
    let paths = crate::config::resolved_factory_artifact_paths(
        cas_root,
        config.factory().artifacts_root.as_deref(),
    );
    let dir = task_qa_artifacts_dir(cas_root, &paths.base, task);
    let ledger = dir.join("LEDGER.md");
    crate::artifacts::proof::restore_cited_evidence(cas_root, task, &ledger);
    // Batch proof is owned by the existing shared-receipt gate, not an
    // individual ledger. Uncovered existing ledgers still need a format check.
    if !ledger.exists()
        && (!require_missing
            || !config.qa().evidence_gate
            || config.qa().mode == crate::config::QaMode::Batch
            || task.demo_statement.trim().is_empty()
            || delivery_is_tier_zero(cas_root, task))
    {
        return Ok(());
    }
    if dir.exists()
        && crate::config::canonical_factory_task_artifact_dir(&paths.base, &dir).is_none()
    {
        return Err(crate::gates::tag(
            "G-52",
            "QA LEDGER REJECTED: task artifact directory escapes its project namespace",
        ));
    }
    // A no-code audit report may be named LEDGER.md (cas-test-audit). Only a
    // file that declares the canonical QA matrix is held to it (GH #1766, #1817).
    if task.execution_note.as_deref() == Some("no-code")
        && std::fs::read_to_string(&ledger)
            .is_ok_and(|body| !crate::qa_ledger::declares_canonical(&body))
    {
        return Ok(());
    }
    // A covering review owns the canonical evidence for shipped work. Do not
    // apply a newer producer-ledger grammar retroactively to that delivery.
    // Resolve the actual delivery, rather than using an old anchor alone: a
    // newer unmerged task tip must not inherit its predecessor's approval.
    // Only positively validated proof replaces lint; lookup failures retain
    // the existing producer-ledger check below.
    if let Ok((repo, target)) = crate::qa_batch::task_context(cas_root, task)
        && let Some(head) = delivered_head(task, &repo, &target, None)
        && (crate::qa_batch::satisfying_receipt(cas_root, task, &repo, &target, &head)
            .is_ok_and(|receipt| receipt.is_some())
            || crate::qa_batch::covering_pass(cas_root, task, &repo, &target, &head)
                .is_ok_and(|pass| pass.is_some()))
    {
        return Ok(());
    }
    let report = crate::qa_ledger::check_for_task(&ledger, task);
    if report.ok {
        Ok(())
    } else {
        Err(crate::gates::tag("G-52", format!(
            "QA LEDGER REJECTED before verification dispatch:\n{}\nRun cas qa ledger check {} --task {}",
            report.refusal(),
            ledger.display(),
            task.id
        )))
    }
}

fn delivery_is_tier_zero(cas_root: &Path, task: &Task) -> bool {
    crate::qa_batch::task_context(cas_root, task).ok().is_some_and(|(repo, _)| {
        super::review_tier::tier_for_delivery(task, &repo)
            .is_some_and(|decision| decision.tier == super::review_tier::VerificationTier::Mechanical)
    })
}

/// A delivery that changes enforcement carries an adversarial probe in its task
/// ledger, in batch mode too: a batch round does not probe one task's guard.
fn adversarial_probe_refusal(task_id: &str, ledger: &Path, paths: &[String]) -> Option<String> {
    let (tier, reason) = super::review_tier::tier_for_paths(paths)?;
    if tier != super::review_tier::VerificationTier::Adversarial
        || std::fs::read_to_string(ledger)
            .is_ok_and(|text| super::review_tier::ledger_records_adversarial_probe(&text))
    {
        return None;
    }
    Some(crate::gates::tag("G-52", format!(
        "QA EVIDENCE REJECTED: Tier 2 delivery has no adversarial probe. {reason} Run `cas qa ledger init --task {task_id}` if {} is missing, add a row whose cell starts `Adversarial probe:` with what you tried to get past and what happened, or name in the close reason a passing test that exercises a refusal or negative case; the verifier accepts either.",
        ledger.display()
    )))
}

/// A missing flat citation can outlive the namespace migration in a running
/// service. Read its corresponding scoped file without rewriting task history.
/// Existing historical files, unsafe relative paths and unrelated citations
/// keep their original validation; all mapped bundles still undergo the full
/// containment, freshness, task/head binding and trace checks.
fn task_qa_notes<'a>(
    paths: &crate::config::FactoryArtifactPaths,
    task: &'a Task,
    read_dir: &Path,
) -> std::borrow::Cow<'a, str> {
    let original = std::borrow::Cow::Borrowed(task.notes.as_str());
    let [scoped, legacy] = paths.task_dirs(&task.id);
    if read_dir != scoped {
        return original;
    }
    let Some(cited) = crate::qa_evidence::cited_bundle_path(&task.notes) else {
        return original;
    };
    let cited = crate::qa_evidence::expand_home(&cited);
    let Ok(relative) = cited.strip_prefix(&legacy) else {
        return original;
    };
    if relative
        .components()
        .any(|part| !matches!(part, std::path::Component::Normal(_)))
        || !std::fs::symlink_metadata(&cited)
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    {
        return original;
    }
    let replacement = scoped.join(relative);
    if !replacement.is_file() {
        return original;
    }
    std::borrow::Cow::Owned(format!(
        "{}\n\n{}",
        task.notes,
        crate::qa_evidence::bundle_citation_note(replacement.display())
    ))
}

/// The target a delivery is diffed against: `origin/<target>` when that ref
/// exists, since a worker's local target is routinely stale after a PR merge,
/// otherwise the local branch (cas-bde8, GH #978).
fn live_target_ref(repo: &Path, target_branch: &str) -> String {
    let origin = format!("origin/{target_branch}");
    if resolve_branch_sha(repo, &origin).is_some() {
        origin
    } else {
        target_branch.to_string()
    }
}

/// A landed rewrite may reuse the passed round's own cited bundle only when
/// its complete delivery diff is identical. Ordinary PASS never replaces the
/// implementer's evidence, and a citation alone grants no approval.
pub(super) fn approved_receipt_bundle(
    cas_root: &Path,
    task: &Task,
    repo: &Path,
    target: &str,
    receipt: Option<&str>,
) -> Option<(cas_types::QaPass, PathBuf, String)> {
    use crate::bounded_process::{Deadline, run_command};
    use crate::git_evidence::resolve_ref_commit_sha;
    use std::time::Duration;

    let deadline = Deadline::after(Duration::from_secs(5));
    let git = |args: &[&str]| {
        run_command(
            Command::new("git").current_dir(repo).args(args),
            deadline,
            Duration::from_secs(1),
        )
        .ok()
        .filter(|output| output.status.success())
        .map(|output| output.stdout)
    };
    let receipt = resolve_ref_commit_sha(repo, receipt?)?;
    let target =
        resolve_ref_commit_sha(repo, &super::qa_dispatch::freshest_target_ref(repo, target))?;
    git(&["merge-base", "--is-ancestor", &receipt, &target])?;
    let start = task.deliverables.factory_branch_start.as_ref()?;
    if task.deliverables.work_target.as_ref() != Some(&start.work_target) {
        return None;
    }
    let base = resolve_ref_commit_sha(repo, &start.base_sha)?;
    let config = crate::config::Config::load(cas_root).ok()?;
    let paths = crate::config::resolved_factory_artifact_paths(
        cas_root,
        config.factory().artifacts_root.as_deref(),
    );
    let passes = cas_store::satisfying_qa_passes(cas_root, &task.id).ok()?;
    let diff = |from: &str, to: &str| {
        git(&[
            "diff",
            "--binary",
            "--full-index",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-relative",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            from,
            to,
            "--",
        ])
    };
    passes.into_iter().find_map(|pass| {
        if pass.state != cas_types::QaPassState::Passed || pass.branch != start.branch {
            return None;
        }
        let reviewed = resolve_ref_commit_sha(repo, &pass.bound_head)?;
        if task
            .deliverables
            .factory_branch_anchor
            .as_deref()
            .is_some_and(|anchor| {
                resolve_ref_commit_sha(repo, anchor)
                    .is_none_or(|anchor| anchor != reviewed && anchor != receipt)
            })
        {
            return None;
        }
        if reviewed == receipt
            || git(&["merge-base", "--is-ancestor", &reviewed, &receipt]).is_some()
        {
            return None;
        }
        git(&["merge-base", "--is-ancestor", &base, &reviewed])?;
        let history = String::from_utf8(git(&[
            "rev-list",
            "--parents",
            &format!("{base}..{reviewed}"),
        ])?)
        .ok()?;
        let count = history.lines().count();
        if count == 0
            || count > 200
            || history
                .lines()
                .any(|line| line.split_whitespace().count() != 2)
        {
            return None;
        }
        let reviewed_diff = diff(&base, &reviewed)?;
        if reviewed_diff.is_empty() {
            return None;
        }
        let ledger = Path::new(pass.ledger_path.as_deref()?);
        if !ledger.is_file() || std::fs::metadata(ledger).ok()?.len() == 0 {
            return None;
        }
        let bundle =
            crate::qa_pass::validate_round_bundle(ledger, &pass, cas_types::QaVerdict::Approved)
                .ok()?
                .canonicalize()
                .ok()?;
        if !paths.task_dirs(&task.id).iter().any(|dir| {
            crate::config::canonical_factory_task_artifact_dir(&paths.base, dir)
                .is_some_and(|root| bundle.starts_with(&root))
        }) {
            return None;
        }
        let cited = task
            .notes
            .lines()
            .filter(|line| line.contains("PLATFORM_PROOF"))
            .filter_map(|line| {
                line.split_once(crate::qa_evidence::REVIEW_BUNDLE_CITATION)
                    .or_else(|| line.split_once(crate::qa_evidence::BUNDLE_CITATION))
            })
            .filter_map(|(_, rest)| rest.split_whitespace().next())
            .any(|raw| {
                let path = raw.trim_matches(|ch: char| "(),[]{}<>\"'`;*.".contains(ch));
                crate::qa_evidence::expand_home(path)
                    .canonicalize()
                    .ok()
                    .as_ref()
                    == Some(&bundle)
            });
        if !cited {
            return None;
        }
        // Match the aggregate, never just the last cherry-pick. Trying the
        // bounded parent chain also permits a squash of those same commits.
        let parents = String::from_utf8(git(&[
            "rev-list",
            "--first-parent",
            &format!("--max-count={}", count + 1),
            &receipt,
        ])?)
        .ok()?;
        let receipt_base = parents
            .lines()
            .skip(1)
            .find(|candidate| {
                diff(candidate, &receipt).is_some_and(|patch| patch == reviewed_diff)
            })?
            .to_string();
        Some((pass, bundle, receipt_base))
    })
}

#[derive(Debug, Default)]
pub struct DeliveryEvidence {
    pub notes: Vec<String>,
    pub visual_files: Vec<PathBuf>,
}

/// [`qa_evidence_close_gate`] judged on `attributed_paths`: the paths this
/// task's own delivery commits changed, as selected by the close path's task
/// attribution (cas-bde8, GH #978).
///
/// Diffing the branch from its merge-base with the target counted an earlier
/// task's commits on a reused factory branch as this task's diff. That happens
/// whenever the target has not absorbed them as ancestors: a stale local
/// target, or a squash-merged PR. A backend-only task was then asked for web
/// QA evidence for the previous task's UI. When the attribution found this
/// task's changes, only those are judged, including an empty content range
/// from a merge-only or formatting-only task. With no selected task range or
/// legacy history, the branch diff against the live target applies.
pub fn qa_evidence_close_gate_for_paths(
    cas_root: &Path,
    task: &Task,
    repo: &Path,
    target_branch: &str,
    commit_receipt: Option<&str>,
    attributed_paths: Option<&[String]>,
    recorded_base: Option<&str>,
) -> Result<DeliveryEvidence, String> {
    delivery_evidence_gate(
        cas_root, task, repo, target_branch, commit_receipt, attributed_paths, recorded_base, false,
    )
}

pub fn fast_lane_visual_park_gate(
    cas_root: &Path,
    task: &Task,
    repo: &Path,
    target_branch: &str,
    commit_receipt: Option<&str>,
    attributed_paths: Option<&[String]>,
    recorded_base: Option<&str>,
) -> Result<DeliveryEvidence, String> {
    delivery_evidence_gate(
        cas_root, task, repo, target_branch, commit_receipt, attributed_paths, recorded_base, true,
    )
}

fn exact_qa_waiver(cas_root: &Path, task_id: &str, head: &str) -> Result<Option<cas_types::QaPass>, String> {
    Ok(cas_store::satisfying_qa_passes(cas_root, task_id)
        .map_err(|err| format!("QA EVIDENCE REJECTED: cannot read QA waivers: {err}"))?
        .into_iter()
        .find(|pass| pass.bound_head == head && pass.state == cas_types::QaPassState::Waived))
}

fn waiver_note(evidence: &str, waiver: &cas_types::QaPass) -> String {
    format!(
        "QA evidence {evidence} waived: head={} waiver={} supervisor={} reason={}",
        waiver.bound_head, waiver.id, waiver.issuer_agent_id.as_deref().unwrap_or(""),
        waiver.summary.as_deref().unwrap_or("")
    )
}

// gate-audit[exact_qa_waiver]: bypass G-171 An authenticated supervisor waiver for the exact delivered tip is accepted and logged.
// gate-audit[fast_lane_visual_only]: selector Routes other QA checks to the existing post-merge receipt without bypassing rendered batch visual proof.
#[allow(clippy::too_many_arguments)]
fn delivery_evidence_gate(
    cas_root: &Path,
    task: &Task,
    repo: &Path,
    target_branch: &str,
    commit_receipt: Option<&str>,
    attributed_paths: Option<&[String]>,
    recorded_base: Option<&str>,
    fast_lane_visual_only: bool,
) -> Result<DeliveryEvidence, String> {
    let mut evidence = DeliveryEvidence::default();
    let Ok(config) = crate::config::Config::load(cas_root) else {
        return Ok(evidence);
    };
    let qa = config.qa();
    let batch_mode = qa.mode == crate::config::QaMode::Batch;
    if fast_lane_visual_only && !batch_mode {
        return Ok(evidence);
    }
    let deferred = !fast_lane_visual_only && cas_store::has_qa_batch_deferral(cas_root, &task.id)
        .map_err(|e| format!("QA EVIDENCE REJECTED: cannot read batch deferral: {e}"))?;
    if (!qa.evidence_gate
        || task.task_type == TaskType::Epic
        || task.execution_note.as_deref() == Some("no-code"))
        && !deferred
    {
        return Ok(evidence);
    }
    let Some(head) = delivered_head(task, repo, target_branch, commit_receipt) else {
        if deferred {
            return Err("QA EVIDENCE REJECTED: deferred batch delivery has no resolvable head; restore its delivery anchor and record a batch_receipt".into());
        }
        return Ok(evidence);
    };
    let carried_bundle =
        approved_receipt_bundle(cas_root, task, repo, target_branch, commit_receipt);
    let range = carried_bundle
        .as_ref()
        .map(|(_, _, base)| (base.clone(), head.clone()))
        .or_else(|| {
            (!target_branch.is_empty())
                .then(|| {
                    delivery_range(
                        repo,
                        &head,
                        &live_target_ref(repo, target_branch),
                        recorded_base,
                    )
                })
                .flatten()
        });
    // cas-cab8: a lane whose tip the target already contains, with no receipt,
    // recorded boundary or parked anchor naming this task's delivery, has no
    // delivery of its own (a spike that made no commits, or a lane synced
    // forward onto its epic). Measuring it as an integrated receipt charged the
    // target's last commit to the task: a spike was asked for Tier 2 proof and
    // the Hub journeys because the epic's tip changed `lane.yml`.
    let nothing_of_its_own = carried_bundle.is_none()
        && commit_receipt.is_none()
        && attributed_paths.is_none()
        && recorded_base.is_none()
        && !target_branch.is_empty()
        && task.deliverables.factory_branch_anchor.is_none()
        && task.deliverables.historical_factory_branch_anchors.is_empty()
        && Command::new("git")
            .args(["merge-base", "--is-ancestor", &head, &live_target_ref(repo, target_branch)])
            .current_dir(repo)
            .status()
            .is_ok_and(|status| status.success());
    // An empty attributed set is authoritative: a merge-only or formatting-
    // only task delivered no reviewable UI, even if the branch's merge diff
    // contains UI files from the other parent (GH #1037).
    let changed = if nothing_of_its_own {
        Some(Vec::new())
    } else if carried_bundle.is_some() {
        // Exact aggregate equivalence supplies the delivery boundary even
        // when legacy attribution can recover only the final cherry-pick.
        range
            .as_ref()
            .and_then(|(from, to)| range_paths(repo, from, to))
    } else {
        match attributed_paths {
            Some(paths) => Some(paths.to_vec()),
            None => range
                .as_ref()
                .and_then(|(from, to)| range_paths(repo, from, to)),
        }
    };
    let mut journeys = changed
        .as_deref()
        .map(|paths| catalog_journeys_for(repo, Some(&head), paths))
        .unwrap_or_default();
    // cas-1b4d: in an operator's rapid-response window only journeys whose
    // owned files the delivery touched need evidence; the rest back-fill.
    let rapid = crate::rapid_response::active_for_delivery(cas_root, repo, task, changed.as_deref());
    if let Some(window) = rapid.as_ref()
        && let Some(owned) = changed
            .as_deref()
            .and_then(|paths| crate::rapid_response::owned_journeys(repo, &qa, paths))
    {
        crate::rapid_response::narrow_journeys(cas_root, window, &task.id, &mut journeys, &owned);
    }
    let reasons = user_facing_reasons(task, &qa, changed.as_deref(), &journeys).reasons;
    let terminal_render = changed
        .as_deref()
        .is_some_and(|paths| requires_terminal_qa(paths, &qa));
    let owes_visual = changed
        .as_deref()
        .is_some_and(|paths| crate::qa_pass::owes_visual_evidence(task, &qa, paths));
    let tier = evidence_tier(&reasons, terminal_render, owes_visual);
    if fast_lane_visual_only && !owes_visual {
        return Ok(evidence);
    }
    let paths = crate::config::resolved_factory_artifact_paths(
        cas_root,
        config.factory().artifacts_root.as_deref(),
    );
    let artifacts_dir = task_qa_artifacts_dir(cas_root, &paths.base, task);
    if artifacts_dir.exists()
        && crate::config::canonical_factory_task_artifact_dir(&paths.base, &artifacts_dir).is_none()
    {
        return Err("QA EVIDENCE REJECTED: task artifact directory aliases another project's namespace or escapes its configured base".into());
    }
    let visual_base = recorded_base.or_else(|| range.as_ref().map(|(base, _)| base.as_str()));
    // qa.visual_gate=release: the release walk is the visual check. Only this
    // delivery's own failing sweep holds it.
    let release_walk = qa.visual_gate == crate::config::QaVisualGate::Release;
    let require_visual = || {
        let checked = check_batch_visual_evidence(cas_root, task, &artifacts_dir, repo, &head, visual_base);
        if !release_walk {
            return checked.map_err(|problem| batch_visual_refusal(repo, &artifacts_dir, task, &head, problem));
        }
        let base = visual_base.and_then(|reference| resolve_branch_sha(repo, &format!("{reference}^{{commit}}")));
        match crate::qa_evidence::batch_visual_failure(&artifacts_dir, &head, base.as_deref(), repo, &qa.registry.path) {
            Some(problem) => Err(own_sweep_refusal(task, &head, problem)),
            None => Ok(checked.unwrap_or_default()),
        }
    };
    if fast_lane_visual_only {
        if let Some(waiver) = exact_qa_waiver(cas_root, &task.id, &head)? {
            evidence.notes.push(crate::gates::override_tag("G-171", waiver_note("batch visual evidence", &waiver)));
            return Ok(evidence);
        }
        evidence.visual_files = require_visual()?;
        return Ok(evidence);
    }
    let markers: Vec<SkipMarker> = match (range.as_ref(), changed.as_deref()) {
        (Some((from, to)), Some(paths)) => delivery_test_diff(repo, from, to, paths)
            .map(|diff| added_skip_markers(&diff))
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    if let Some(refusal) = changed
        .as_deref()
        .and_then(|changed| adversarial_probe_refusal(&task.id, &artifacts_dir.join("LEDGER.md"), changed))
    {
        return Err(refusal);
    }
    let notes = task_qa_notes(&paths, task, &artifacts_dir);
    let ctx = EvidenceContext {
        task_id: &task.id,
        task_artifacts_dir: &artifacts_dir,
        repo,
        delivered_head: &head,
        notes: &notes,
        deployed_origins: &qa.deployed_origins,
        capture_configured: qa
            .capture
            .as_ref()
            .is_some_and(|capture| capture.is_configured().unwrap_or(true)),
        rebind_scope: changed.as_deref().map(|files| (&qa, files)),
    };
    let carried_bundle = carried_bundle.filter(|_| tier == EvidenceTier::Bundle);
    let batch_receipt = if deferred {
        crate::qa_batch::satisfying_deferred_receipt(cas_root, task, repo, target_branch, &head)
            .map_err(|e| format!("QA EVIDENCE REJECTED: cannot read deferred receipts: {e}"))?
    } else if batch_mode {
        crate::qa_batch::satisfying_receipt(cas_root, task, repo, target_branch, &head)
            .map_err(|e| format!("QA EVIDENCE REJECTED: cannot read batch receipts: {e}"))?
    } else {
        None
    };
    let integrated = crate::qa_batch::integration_state(repo, &head, target_branch);
    let screenshot_review = tier == EvidenceTier::Bundle && integrated != Some(true);
    let covering_pass = if deferred {
        crate::qa_batch::covering_pass(cas_root, task, repo, target_branch, &head)
            .map_err(|e| format!("QA EVIDENCE REJECTED: cannot read covering QA pass: {e}"))?
    } else {
        None
    };
    // Unknown ancestry does not turn a batch park into a final close. G-83
    // still enforces recorded debt before any transition to Closed.
    let batch_ancestry_unknown = batch_mode && integrated.is_none();
    if deferred && !batch_ancestry_unknown && integrated != Some(false) && batch_receipt.is_none() && covering_pass.is_none() {
        let recorded = rapid.as_ref().is_some_and(|window| {
            crate::rapid_response::record_skip(
                cas_root, window, &task.id, "batch-qa-receipt", "closed before its batch QA receipt",
            )
        });
        if !recorded {
            return Err(crate::qa_batch::debt_refusal(cas_root, task, repo, target_branch, Some(&head)));
        }
    }
    // Missing target refs must not turn a batch park into per-task QA.
    // Proven integrated deliveries retain their final-close evidence path.
    let batch_defer = batch_mode
        && integrated != Some(true)
        && !matches!(tier, EvidenceTier::None);
    // Optional citations alone do not upgrade None/Ledger proof requirements.
    // A declared comparison still applies when batch approval replaces a bundle.
    let pair_coverage = if tier != EvidenceTier::Bundle
        || batch_receipt.is_some()
        || batch_defer
        || covering_pass.is_some()
        || carried_bundle.is_some()
    {
        crate::qa_evidence::validate_cited_pair_coverage(&ctx)
    } else {
        Ok(false)
    };
    // A supervisor waiver covers implementer evidence at this exact delivered
    // commit, including bundles (GH #1199). Independent QA PASS and ancestor
    // waivers do not do so; skip/focus markers still run below.
    // None-tier evidence needs a waiver only when declared coverage failed.
    let waiver = if tier != EvidenceTier::None || pair_coverage.is_err() {
        exact_qa_waiver(cas_root, &task.id, &head)?
    } else {
        None
    };
    let needs_bundle = tier == EvidenceTier::Bundle
        && !screenshot_review
        && batch_receipt.is_none()
        && !batch_defer
        && covering_pass.is_none()
        && carried_bundle.is_none();
    let restored = if waiver.is_none() && (needs_bundle || pair_coverage.is_err()) {
        crate::artifacts::qa::restore(cas_root, task, &notes, &artifacts_dir).map_err(|error| {
            format!("QA EVIDENCE REJECTED: cannot restore published bundle: {error}")
        })?
    } else {
        None
    };
    let resolved_notes = match restored {
        Some(bundle) => format!("{notes}\n\n{}", crate::qa_evidence::bundle_citation_note(bundle.display())),
        None => notes.to_string(),
    };
    let ctx = EvidenceContext {
        notes: &resolved_notes,
        ..ctx
    };
    let pair_coverage = if tier != EvidenceTier::Bundle
        || batch_receipt.is_some()
        || batch_defer
        || covering_pass.is_some()
        || carried_bundle.is_some()
    {
        crate::qa_evidence::validate_cited_pair_coverage(&ctx)
    } else {
        pair_coverage
    };
    // Batch deferral/approval can replace full proof, but cannot silently drop
    // cells from a declared comparison. Only the authenticated exact-tip waiver
    // above (or the close handler's recorded supervisor override) waives it.
    if waiver.is_none() {
        pair_coverage.map_err(|refusal| {
            format!(
                "QA EVIDENCE REJECTED: {}. Next: {}",
                refusal.problem, refusal.command
            )
        })?;
        if batch_defer && owes_visual {
            match require_visual() {
                Ok(files) => evidence.visual_files = files,
                Err(refusal) if release_walk => return Err(refusal),
                Err(warning) => evidence.notes.push(warning),
            }
        }
    }
    let mut pass = run_close_gate_with_write_dir(
        &ctx,
        if screenshot_review
            || waiver.is_some()
            || batch_receipt.is_some()
            || batch_defer
            || covering_pass.is_some()
            || carried_bundle.is_some()
        {
            EvidenceTier::None
        } else {
            tier
        },
        &reasons,
        &markers,
        &paths.task_dirs(&task.id)[0],
    )?;
    if screenshot_review {
        pass.notes.push("Screenshot review belongs to the independent review of changed screens (phone/desktop, light/dark); missing screenshots warn at park.".into());
    }
    if let Some((round, bundle, _)) = carried_bundle {
        pass.notes.push(format!(
            "QA evidence bundle accepted for identical landed delivery: pass={} reviewed={} receipt={} bundle={}",
            round.id, round.bound_head, head, bundle.display()
        ));
    }
    if let Some(qa_pass) = covering_pass {
        pass.notes.push(format!(
            "QA batch debt satisfied by passed independent QA: pass={} head={}",
            qa_pass.id, qa_pass.bound_head
        ));
    }
    if batch_defer {
        cas_store::defer_qa_batch_evidence(cas_root, &task.id, &head)
            .map_err(|e| format!("QA EVIDENCE REJECTED: cannot record batch deferral: {e}"))?;
        pass.notes.push(format!("QA batch evidence deferred: task={} head={head}; release QA owns the staging receipt; delivery close continues", task.id));
    }
    if let Some(receipt) = batch_receipt {
        if receipt.schema_version == cas_store::RELEASE_TAG_VERDICT_SCHEMA {
            pass.notes.push(format!(
                "QA batch debt satisfied by published tag: receipt={} tag={} task={} anchor={}",
                receipt.id,
                receipt.release_tag.as_deref().unwrap_or(""),
                task.id,
                receipt.task_heads.get(&task.id).map(String::as_str).unwrap_or(""),
            ));
        } else {
            let outcome = if receipt.schema_version == cas_store::RELEASE_VERDICT_SCHEMA {
                "QA batch debt satisfied by release verdict"
            } else {
                "QA batch evidence PASS"
            };
            pass.notes.push(format!(
                "{outcome}: receipt={} staging={} ledger={} task={} anchor={}",
                receipt.id,
                receipt.staging_sha,
                receipt.ledger_artifact_id,
                task.id,
                receipt.task_heads.get(&task.id).map(String::as_str).unwrap_or("")
            ));
        }
    }
    if let Some(waiver) = waiver {
        let evidence = match tier {
            EvidenceTier::Bundle => "bundle",
            EvidenceTier::Ledger { .. } => "ledger",
            EvidenceTier::None => "pair coverage",
        };
        let note = waiver_note(evidence, &waiver);
        pass.notes.push(if batch_defer && owes_visual {
            crate::gates::override_tag("G-171", note)
        } else {
            note
        });
    }
    if !pass.deferred_deployed.is_empty() {
        let agents = crate::store::open_agent_store(cas_root)
            .and_then(|store| Ok(store.list(None)?))
            .map_err(|err| {
                format!("QA EVIDENCE REJECTED: cannot validate deployed-verification owner: {err}")
            })?;
        for deferred in pass.deferred_deployed {
            let by_id = agents.iter().find(|agent| agent.id == deferred.owner);
            let named: Vec<_> = agents
                .iter()
                .filter(|agent| agent.name == deferred.owner)
                .collect();
            let owner = by_id.or_else(|| (named.len() == 1).then(|| named[0]));
            let Some(owner) = owner.filter(|agent| agent.role == cas_types::AgentRole::Supervisor)
            else {
                return Err(format!(
                    "QA EVIDENCE REJECTED: deployed-verification owner={} must identify one registered supervisor (use the agent id for ambiguous names)",
                    deferred.owner
                ));
            };
            pass.notes.push(format!(
                "POST-DEPLOY OBLIGATION: task={} head={} row={} ledger={} owner={} ({}); deferred deployed verification, not PASS.",
                task.id, head, deferred.row_id, deferred.ledger.display(), owner.name, owner.id
            ));
        }
    }
    evidence.notes.extend(pass.notes);
    Ok(evidence)
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(not(test), allow(dead_code, unused_imports))]
pub mod tests {
    use super::*;

    #[test]
    fn tier_two_delivery_needs_an_adversarial_probe_row() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = dir.path().join("LEDGER.md");
        let guard = ["cas-cli/src/hooks/handlers/handlers_events/pre_tool.rs".to_string()];
        let source = ["cas-cli/src/lib.rs".to_string()];
        assert!(adversarial_probe_refusal("cas-x", &ledger, &source).is_none());
        assert!(adversarial_probe_refusal("cas-x", &ledger, &guard).is_some());
        std::fs::write(&ledger, "| P1 | Adversarial probe: chained write | refused | refused | PASS | fixture | a.txt | - |\n").unwrap();
        assert!(adversarial_probe_refusal("cas-x", &ledger, &guard).is_none());
    }

    #[test]
    fn interaction_classification_is_conservative_and_configurable_cas_266e() {
        let mut qa = crate::config::QaConfig::default();
        let factory = vec!["crates/cas-factory-runtime/src/factory/daemon/runtime/output.rs".into()];
        assert!(!requires_terminal_qa(&factory, &qa));
        assert!(requires_terminal_qa(&["src/ui/status.rs".into()], &qa));
        assert!(!requires_terminal_qa(&["src/theme.rs".into()], &qa));
        qa.terminal_render_paths.push("src/theme.rs".into());
        assert!(requires_terminal_qa(&["src/theme.rs".into()], &qa));
        qa.terminal_interaction_paths.clear();
        assert!(requires_terminal_qa(&factory, &qa));
        qa.terminal_interaction_paths = vec!["**/tui/**".into()];
        assert!(!requires_terminal_qa(&["src/tui/input.rs".into()], &qa));
        qa.terminal_render_paths = vec!["**/ui/**".into()];
        qa.terminal_interaction_paths = vec!["**".into()];
        assert!(requires_terminal_qa(&["src/cli/status.rs".into()], &qa));
        assert!(!requires_terminal_qa(
            &["tests/cli/output_test.rs".into()],
            &qa
        ));
        qa.terminal_render_paths.clear();
        assert!(!requires_terminal_qa(&["src/cli/status.rs".into()], &qa));
    }

    #[test]
    fn terminal_surface_defaults_and_declared_paths_cas_2de9() {
        let old = vec![
            "**/ui/**",
            "**/tui/**",
            "**/*render*",
            "**/*output*",
            "**/*theme*",
            "**/*progress*",
        ];
        let mut with_cli = old.clone();
        with_cli.push("**/cli/**");
        for configured in [
            crate::config::default_terminal_render_paths(),
            old.into_iter().map(String::from).collect(),
            with_cli.into_iter().map(String::from).collect(),
        ] {
            let mut qa = crate::config::QaConfig::default();
            qa.terminal_render_paths = configured;
            for path in [
                "src/contracts/pdf.renderer.ts",
                "src/services/output.service.ts",
                "src/theme.rs",
                "src/progress.rs",
                "src/service.ts",
                "tests/cli/status.rs",
            ] {
                assert!(!requires_terminal_qa(&[path.into()], &qa), "{path}: {qa:?}");
            }
            for path in [
                "src/cli/status.rs",
                "src/tui/status.rs",
                "src/ui/status.rs",
                "src/doctor.rs",
                "src/doctor/output.rs",
                "src/terminal/report.py",
                "crates/cas-mux/src/render.rs",
                "crates/cas-mux/src/pane/style.rs",
                "crates/cas-mux/src/pane/snapshot.rs",
                "crates/ghostty_vt/src/lib.rs",
                "crates/ghostty_vt_sys/src/lib.rs",
                "crates/cas-diffs/src/widget.rs",
                "crates/cas-diffs/src/highlight.rs",
            ] {
                assert!(requires_terminal_qa(&[path.into()], &qa), "{path}: {qa:?}");
            }
            for input in [
                "crates/cas-mux/src/input_stream.rs",
                "crates/cas-mux/src/pty.rs",
                "crates/cas-mux/src/pane/mod.rs",
            ] {
                assert!(!requires_terminal_qa(&[input.into()], &qa));
            }
            qa.terminal_render_paths = vec!["src/shared/status.rs".into()];
            assert!(requires_terminal_qa(&["src/shared/status.rs".into()], &qa));
            assert!(!requires_terminal_qa(
                &["src/contracts/pdf.renderer.ts".into()],
                &qa
            ));
            qa.terminal_render_paths.clear();
            assert!(!requires_terminal_qa(&["src/cli/status.rs".into()], &qa));
            assert!(!requires_terminal_qa(
                &["crates/cas-mux/src/render.rs".into()],
                &qa
            ));
        }
    }

    pub fn git(repo: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(["-c", "user.name=QA", "-c", "user.email=qa@example.invalid"])
            .args(args)
            .current_dir(repo)
            .output()
            .expect("run git");
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    pub fn commit_file(repo: &Path, path: &str, body: &str) -> String {
        let file = repo.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, body).unwrap();
        git(repo, &["add", path]);
        git(repo, &["commit", "-q", "-m", path]);
        git(repo, &["rev-parse", "HEAD"])
    }

    /// cas-e4d2: the worker's branch holds a later hub-web commit from its
    /// next task. A close that names its Rust-only commit is judged on that
    /// commit, not refused as user-facing because of the branch tip.
    #[test]
    fn qa_prefers_project_evidence_over_colliding_legacy_cas_0876() {
        let temp = tempfile::tempdir().unwrap();
        let cas_root = temp.path().join("project/.cas");
        std::fs::create_dir_all(&cas_root).unwrap();
        let base = temp.path().join("artifacts");
        let [scoped, legacy] =
            crate::config::factory_task_artifact_dirs(&cas_root, &base, "cas-a4b1");
        let mut task = Task::new("cas-a4b1".into(), "QA evidence".into());
        std::fs::create_dir_all(scoped.join("github-issues")).unwrap();
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("LEDGER.md"), "historical evidence").unwrap();
        // An unnamespaced ledger can belong to another project with the
        // same short task id. Attachments alone must not select that ledger.
        assert_eq!(task_qa_artifacts_dir(&cas_root, &base, &task), scoped);
        let other_root = temp.path().join("other-project/.cas");
        std::fs::create_dir_all(&other_root).unwrap();
        let [other_scoped, _] = crate::config::factory_task_artifact_dirs(&other_root, &base, &task.id);
        std::fs::create_dir_all(&other_scoped).unwrap();
        std::fs::write(other_scoped.join("LEDGER.md"), "other project evidence").unwrap();
        assert_eq!(task_qa_artifacts_dir(&other_root, &base, &task), other_scoped);
        std::fs::write(scoped.join("LEDGER.md"), "new evidence").unwrap();
        assert_eq!(task_qa_artifacts_dir(&cas_root, &base, &task), scoped);
        std::fs::create_dir_all(legacy.join("qa")).unwrap();
        std::fs::write(legacy.join("qa/bundle.json"), "historical bundle").unwrap();
        task.notes = format!("qa-bundle: {}", legacy.join("qa/bundle.json").display());
        assert_eq!(task_qa_artifacts_dir(&cas_root, &base, &task), scoped);
        // A task's explicit historical citation remains a fallback when its
        // project has no QA evidence, never when scoped proof is available.
        std::fs::remove_file(scoped.join("LEDGER.md")).unwrap();
        assert_eq!(task_qa_artifacts_dir(&cas_root, &base, &task), legacy);
        std::fs::write(scoped.join("LEDGER.md"), "new evidence").unwrap();
        task.notes = format!("qa-bundle: {}", scoped.join("qa/bundle.json").display());
        assert_eq!(task_qa_artifacts_dir(&cas_root, &base, &task), scoped);
        std::fs::write(legacy.join("LEDGER.md"), "").unwrap();
        let ctx = EvidenceContext {
            task_id: &task.id,
            task_artifacts_dir: &legacy,
            repo: temp.path(),
            delivered_head: "",
            notes: &task.notes,
            deployed_origins: &[],
            capture_configured: false,
            rebind_scope: None,
        };
        let error = run_close_gate_with_write_dir(
            &ctx,
            EvidenceTier::Ledger { terminal_qa: false },
            &["demo".into()],
            &[],
            &scoped,
        )
        .unwrap_err();
        let (problem, next) = error.split_once("Next: ").unwrap();
        assert!(problem.contains(legacy.to_str().unwrap()), "{error}");
        assert!(next.contains(scoped.to_str().unwrap()), "{error}");
        assert!(!next.contains(legacy.to_str().unwrap()), "{error}");
    }

    #[test]
    fn restored_citation_after_batch_outcome_has_its_own_note_cas_d4310() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project/.cas");
        let base = temp.path().join("artifacts");
        let paths = crate::config::resolved_factory_artifact_paths(&root, Some(base.to_str().unwrap()));
        let [scoped, legacy] = paths.task_dirs("cas-restored");
        let bundle = scoped.join("qa/bundle.json");
        std::fs::create_dir_all(bundle.parent().unwrap()).unwrap();
        std::fs::write(&bundle, "restored bundle").unwrap();
        let mut task = Task::new("cas-restored".into(), "restored citation".into());
        task.notes = format!("[2026-11-04 19:00] qa-bundle: {}\n\n[2026-11-04 19:01] 📝 PROGRESS BATCH_CLOSE_OUTCOME qab-old: held", legacy.join("qa/bundle.json").display());
        let notes = task_qa_notes(&paths, &task, &scoped);
        assert_eq!(crate::qa_evidence::cited_bundle_path(&notes).as_deref(), bundle.to_str());
        assert_eq!(cas_store::task_note_markers::note_blocks(&notes).len(), 3,
            "the restored citation must have its own timestamped note, not join the outcome block");
    }

    /// cas-e86b: the evidence gate reads the same shared reasons, so a
    /// fixture-only HTML diff needs no evidence while a product page beside
    /// it still needs the bundle.
    #[test]
    fn fixture_html_needs_no_evidence_but_product_html_needs_the_bundle_cas_e86b() {
        let qa = crate::config::QaConfig::default();
        let task = Task::new("cas-e86b-fixture".into(), "checker fixtures".into());
        let fixtures: Vec<String> = [
            "scripts/visual-qa.mjs",
            "scripts/visual-qa-fixtures/clip-box.html",
            "scripts/visual-qa-fixtures/clip-overflow.html",
        ]
        .map(String::from)
        .to_vec();
        let reasons = user_facing_reasons(&task, &qa, Some(&fixtures), &[]).reasons;
        assert_eq!(
            evidence_tier(&reasons, false, crate::qa_pass::owes_visual_evidence(&task, &qa, &fixtures)),
            EvidenceTier::None,
            "{reasons:?}"
        );

        let mut mixed = fixtures.clone();
        mixed.push("hub-web/src/styles.css".into());
        let reasons = user_facing_reasons(&task, &qa, Some(&mixed), &[]).reasons;
        assert_eq!(
            evidence_tier(&reasons, false, crate::qa_pass::owes_visual_evidence(&task, &qa, &mixed)),
            EvidenceTier::Bundle,
            "{reasons:?}"
        );
    }

    #[test]
    fn api_paths_use_http_evidence_without_visual_bundle_cas_40d5() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path();
        git(repo, &["init", "-q", "-b", "main"]);
        commit_file(repo, "seed.txt", "seed");
        git(repo, &["checkout", "-q", "-b", "factory/api"]);
        std::fs::create_dir_all(repo.join("lib")).unwrap();
        commit_file(repo, "lib/Server.tsx", "export const status = 400;");
        let head = resolve_branch_sha(repo, "HEAD").unwrap();
        let mut config = crate::config::Config::default();
        config.set("qa.api_paths", "app/api/**, lib/**").unwrap();
        assert_eq!(
            config.get("qa.api_paths").as_deref(),
            Some("app/api/**,lib/**")
        );
        assert!(
            config
                .list()
                .contains(&("qa.api_paths".into(), "app/api/**,lib/**".into()))
        );
        let cas = crate::store::init_cas_dir(repo).unwrap();
        config.save(&cas).unwrap();
        assert_eq!(
            crate::config::Config::load(&cas)
                .unwrap()
                .get("qa.api_paths"),
            config.get("qa.api_paths")
        );
        let qa = config.qa();
        let task = Task::new("cas-api".into(), "API status change".into());
        let mut paths = vec!["app/api/route.ts".into(), "lib/Server.tsx".into()];
        let reasons =
            user_facing_reasons(&task, &qa, Some(&paths), &["broad-app-catalog".into()]).reasons;
        let tier = evidence_tier(&reasons, false, crate::qa_pass::owes_visual_evidence(&task, &qa, &paths));
        assert_eq!(tier, EvidenceTier::Ledger { terminal_qa: false });
        assert!(
            !reasons.is_empty(),
            "API paths must trigger QA without a demo"
        );
        let artifacts = repo.join("artifacts");
        std::fs::create_dir_all(&artifacts).unwrap();
        let transcript = format!(
            "head_sha: {head}\norigin: http://127.0.0.1:3000\n\
             cells=1; PASS=1; FAIL=0; NOT EXERCISED=0\nlabels: real-build=1\n\
             | id | cell | expected | observed | verdict | label | evidence path | defect task |\n\
             | A1 | invalid input | 400 | 400 | PASS | real-build | LEDGER.md | - |\n\
             request: POST http://127.0.0.1:3000/api/widgets\nstatus: 400\nbody: {{\"error\":\"invalid input\"}}\n"
        );
        std::fs::write(artifacts.join("LEDGER.md"), &transcript).unwrap();
        let ctx = EvidenceContext {
            task_id: &task.id,
            task_artifacts_dir: &artifacts,
            repo,
            delivered_head: &head,
            notes: "",
            deployed_origins: &[],
            capture_configured: false,
            rebind_scope: None,
        };
        let missing = run_close_gate_with_write_dir(&ctx, tier, &reasons, &[], &artifacts)
            .expect_err("the contract comparison is required, even when it has no differences");
        assert!(missing.contains("contracts.diff"), "{missing}");
        std::fs::write(artifacts.join("contracts.diff"), "").unwrap();
        run_close_gate_with_write_dir(&ctx, tier, &reasons, &[], &artifacts)
            .expect("two API artifacts suffice; no screenshots or bundle manifest");
        crate::store::open_task_store_local(&cas)
            .unwrap()
            .add(&task)
            .unwrap();
        let round: cas_types::QaPass = serde_json::from_value(serde_json::json!({
            "id": "qp-api", "task_id": task.id, "round": 1, "implementer_agent_id": "worker",
            "branch": "factory/api", "bound_head": head, "state": "claimed",
            "requested_at": chrono::Utc::now(), "deadline_at": chrono::Utc::now(),
        }))
        .unwrap();
        let approved = crate::qa_pass::validate_round_evidence(
            &cas,
            &artifacts.join("LEDGER.md"),
            &round,
            cas_types::QaVerdict::Approved,
        )
        .unwrap();
        assert_eq!(approved.0, "api-evidence:");
        std::fs::write(
            artifacts.join("LEDGER.md"),
            transcript.replace("| PASS |", "| FAIL |"),
        )
        .unwrap();
        crate::qa_pass::validate_round_evidence(
            &cas,
            &artifacts.join("LEDGER.md"),
            &round,
            cas_types::QaVerdict::Rejected,
        )
        .expect("an API defect can be rejected without a passing capture or visual bundle");
        std::fs::write(
            artifacts.join("LEDGER.md"),
            transcript.replace("status: 400", "status: missing"),
        )
        .unwrap();
        assert!(run_close_gate_with_write_dir(&ctx, tier, &reasons, &[], &artifacts).is_err());
        paths.push("app/page.tsx".into());
        let mixed = user_facing_reasons(&task, &qa, Some(&paths), &[]).reasons;
        assert_eq!(evidence_tier(&mixed, false, crate::qa_pass::owes_visual_evidence(&task, &qa, &paths)), EvidenceTier::Bundle);
    }

    #[test]
    fn rendered_surfaces_need_the_bundle_and_journey_or_demo_reasons_need_the_ledger() {
        assert_eq!(evidence_tier(&[], true, false), EvidenceTier::None);
        assert_eq!(evidence_tier(&[], false, true), EvidenceTier::Bundle);
        assert_eq!(
            evidence_tier(
                &["path:web/a.css (**/*.css)".into(), "demo_statement".into()],
                true,
                true
            ),
            EvidenceTier::Bundle
        );
        assert_eq!(
            evidence_tier(&["journeys:J03".into()], false, false),
            EvidenceTier::Ledger { terminal_qa: false }
        );
        assert_eq!(
            evidence_tier(&["demo_statement".into()], false, false),
            EvidenceTier::Ledger { terminal_qa: false }
        );
        assert_eq!(
            evidence_tier(&["demo_statement".into()], true, false),
            EvidenceTier::Ledger { terminal_qa: true }
        );
    }
}
