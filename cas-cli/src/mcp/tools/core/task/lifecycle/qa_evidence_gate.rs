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

use crate::mcp::tools::core::imports::*;
use crate::qa_evidence::{
    EvidenceContext, EvidenceTier, SkipMarker, added_skip_markers, delivery_range,
    delivery_test_diff, range_paths, run_close_gate_with_write_dir,
};
use crate::qa_pass::{
    catalog_journeys_for, first_user_facing_path, is_non_surface_path, user_facing_reasons,
};

use super::close_ops::resolve_branch_sha;

pub(crate) fn delivered_head(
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
#[cfg(test)]
pub(crate) fn qa_evidence_close_gate(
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
pub(crate) fn task_evidence_dir(cas_root: &Path, task: &Task) -> Result<PathBuf, String> {
    let config = crate::config::Config::load(cas_root).map_err(|e| e.to_string())?;
    let paths = crate::config::resolved_factory_artifact_paths(
        cas_root,
        config.factory().artifacts_root.as_deref(),
    );
    Ok(task_qa_artifacts_dir(cas_root, &paths.base, task))
}

pub(crate) fn check_batch_visual_evidence(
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
        crate::mcp::tools::core::guidance::caller_prefix(), task.id
    ))
}

fn own_sweep_refusal(task: &Task, head: &str, problem: String) -> String {
    crate::gates::tag("G-171", format!(
        "QA EVIDENCE REJECTED: this delivery's own sweep of {head} fails: {problem}. Fix the findings and sweep again, \
         or sweep the same pages on the measured base into visual-qa-baseline to show they predate the delivery. \
         A logged supervisor waiver also admits it: `{}verification action=qa_waive task_id={} head_sha={head} summary=\"<reason>\"`.",
        crate::mcp::tools::core::guidance::caller_prefix(), task.id
    ))
}

/// Format preflight before either verification-dispatch path mutates state.
/// Existing ledgers are checked even for no-code tasks, whose runtime gate skips.
// gate[G-52 park as-of]: QA ledger rejected and Tier 2 adversarial probe
// gate-audit[require_missing]: selector Selects the appropriate preflight phase; missing mandatory ledger remains checked at final park.
pub(crate) fn ledger_preflight(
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
pub(crate) struct DeliveryEvidence {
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
pub(crate) fn qa_evidence_close_gate_for_paths(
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

pub(super) fn fast_lane_visual_park_gate(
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

#[cfg(test)]
mod tests {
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

    /// GH #2111: pulse-card sets origins/registry, so qa.mode resolves to
    /// batch. Target ancestry cannot transfer implementer proof to per-task QA.
    #[test]
    fn pulse_card_batch_mode_owns_park_evidence_without_a_task_bundle() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        for (mode, expected) in [("", crate::config::QaMode::Batch), ("mode='per_task'\n", crate::config::QaMode::PerTask)] {
            for integration in [None, Some(false), Some(true)] {
                let temp = tempfile::tempdir().unwrap();
                let repo = temp.path();
                env.set_current_dir(repo);
                git(repo, &["init", "-q", "-b", "main"]);
                let base = commit_file(repo, "README.md", "base\n");
                git(repo, &["switch", "-q", "-c", "factory/worker"]);
                let path = "apps/frontend/app/src/components/auth/InspectionBanner.vue";
                let head = commit_file(repo, path, "<template>fixed</template>\n");
                if integration == Some(true) { git(repo, &["branch", "-f", "main", &head]); }
                let target = if integration.is_none() { "missing-target" } else { "main" };
                let root = crate::store::init_cas_dir(repo).unwrap();
                // Exact QA stanza from pulse-card; only the per-task control adds mode.
                std::fs::write(root.join("config.toml"), format!(
                    "[qa]\n{mode}deployed_origins=['https://getpulsecard.com']\n[qa.registry]\nenforce='enforce'\n"
                )).unwrap();
                assert_eq!(crate::config::Config::load(&root).unwrap().qa().mode, expected);
                assert_eq!(crate::qa_batch::integration_state(repo, &head, target), integration);
                let mut task = Task::new("cas-72c6-replay".into(), "Inspection banner fix".into());
                task.assignee = Some("worker".into());
                task.deliverables.factory_branch_anchor = Some(head.clone());
                crate::store::open_task_store(&root).unwrap().add(&task).unwrap();
                let changed = [path.to_string()];
                let check = || qa_evidence_close_gate_for_paths(
                    &root, &task, repo, target, Some(&head), Some(&changed), Some(&base),
                );
                let batch_park = expected == crate::config::QaMode::Batch
                    && integration != Some(true);
                let result = check();
                assert_eq!(result.is_ok(), integration != Some(true),
                    "mode={expected}, integration={integration:?}: {result:?}");
                assert_eq!(cas_store::has_qa_batch_deferral(&root, &task.id).unwrap(),
                    batch_park);
                if batch_park {
                    let evidence = result.unwrap();
                    assert!(evidence.visual_files.is_empty());
                    // qa.visual_gate=release (the default): the release walk, not this park, asks for visuals.
                    assert!(crate::gates::codes_in(&evidence.notes.join("\n")).is_empty(), "{:?}", evidence.notes);
                    assert!(check().is_ok());
                    // Once integrated, recorded staging evidence remains due.
                    git(repo, &["branch", "-f", "main", &head]);
                    assert!(qa_evidence_close_gate_for_paths(
                        &root, &task, repo, "main", Some(&head), Some(&changed), Some(&base),
                    ).is_err());
                } else if expected == crate::config::QaMode::PerTask && integration == Some(true) {
                    cas_store::defer_qa_batch_evidence(&root, &task.id, &head).unwrap();
                    assert!(check().is_err());
                }
            }
        }
    }

    #[test]
    fn batch_park_warns_about_visual_evidence_without_losing_its_deferral() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path();
        env.set_current_dir(repo);
        git(repo, &["init", "-q", "-b", "main"]);
        let base = commit_file(repo, "README.md", "base\n");
        git(repo, &["switch", "-q", "-c", "factory/worker"]);
        let head = commit_file(repo, "hub-web/src/Ranking.vue", "<template>Ranking</template>\n");
        let root = crate::store::init_cas_dir(repo).unwrap();
        std::fs::write(root.join("config.toml"), "[qa]\nmode='batch'\nvisual_gate='delivery'\napi_paths=['server/**']\n").unwrap();
        let task = Task::new("cas-0304-replay".into(), "Ranking panel".into());
        crate::store::open_task_store(&root).unwrap().add(&task).unwrap();
        let park = || qa_evidence_close_gate_for_paths(&root, &task, repo, "main", Some(&head), None, Some(&base));
        let warned = || {
            let evidence = park().unwrap();
            assert_eq!(crate::gates::codes_in(&evidence.notes.join("\n")), ["G-171"]);
            assert!(evidence.visual_files.is_empty());
            assert!(cas_store::has_qa_batch_deferral(&root, &task.id).unwrap());
            assert!(cas_store::production_qa_batch_deferrals(&root).unwrap().contains(&task.id));
        };
        warned();

        let dir = task_evidence_dir(&root, &task).unwrap();
        let sweep = dir.join("visual-qa");
        std::fs::create_dir_all(&sweep).unwrap();
        macro_rules! captured {
            ($path:literal) => { include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../scripts/visual-qa-fixtures/batch-park/", $path)) };
        }
        let install = |target: &Path, fixture: &[u8], revision: &str, shot: &[u8], update_digest: bool| {
            let mut report: serde_json::Value = serde_json::from_slice(fixture).unwrap();
            report["build"]["revision"] = revision.into();
            report["generatedAt"] = chrono::Utc::now().to_rfc3339().into();
            let capture = &mut report["screenshots"][1];
            let name = capture["path"].as_str().unwrap().to_owned();
            if update_digest {
                capture["sha256"] = format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(shot)).into();
            }
            std::fs::write(target.join(&name), shot).unwrap();
            std::fs::write(target.join("visual-qa.json"), report.to_string()).unwrap();
            name
        };
        let pass = captured!("pass/visual-qa.json");
        let capture = captured!("pass/127-0-0-1-52391-ranking-expanded-light-390x800.png");
        let name = install(&sweep, pass, &head, capture, false);
        std::fs::write(dir.join("unrelated.png"), capture).unwrap();

        let ledger = dir.join("LEDGER.md");
        let write_row = |verdict: &str, cell: &str, evidence: &str| {
            let passed = usize::from(verdict == "PASS");
            std::fs::write(&ledger, format!(
                "cells=1; PASS={passed}; FAIL=0; NOT EXERCISED={}\nlabels: real-build=1\n{}\n| M01 | {cell} | Ranking visible | Ranking visible | {verdict} | real-build | {evidence} | - |\n",
                1 - passed, crate::qa_ledger::HEADER,
            )).unwrap();
        };
        let cell = "/ranking/ [expanded]";
        let citation = |name: &str| format!("visual-qa/{name}");
        write_row("NOT EXERCISED: deferred to batch", cell, "-");
        warned();
        write_row("PASS", cell, "unrelated.png");
        warned();
        write_row("PASS", "/ranking/", &citation(&name));
        warned();
        write_row("PASS", cell, &citation(&name));
        std::fs::write(sweep.join(&name), captured!("pass/127-0-0-1-52391-ranking-light-390x800.png")).unwrap();
        warned();

        std::fs::write(sweep.join(&name), capture).unwrap();
        assert!(!park().unwrap().visual_files.is_empty());
        assert!(cas_store::has_qa_batch_deferral(&root, &task.id).unwrap());

        let gate_codes = || crate::gates::codes_in(&park().unwrap().notes.join("\n"));
        let corrupt = b"\x89PNG\x0d\x0a\x1a\x0a\x00\x00\x00\x0dIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x02\x00\x00\x00\x90wS\xde\x00\x00\x00\x06IDATx\x9c\xff\xff\xff\xff\x1d\xca|\x9e\x00\x00\x00\x00IEND\xaeB\x60\x82";
        install(&sweep, pass, &head, corrupt, true);
        let corrupt_codes = gate_codes();
        install(&sweep, pass, &base, capture, false);
        let wrong_tip_codes = gate_codes();
        let stale = install(&sweep, captured!("stale/visual-qa.json"), &head, captured!("stale/127-0-0-1-52573-ranking-expanded-light-390x800.png"), false);
        write_row("PASS", cell, &citation(&stale));
        let stale_build_codes = gate_codes();

        let baseline = dir.join("visual-qa-baseline");
        std::fs::create_dir_all(&baseline).unwrap();
        let scoped = install(&sweep, captured!("scoped-tip/visual-qa.json"), &head, captured!("scoped-tip/127-0-0-1-52460-ranking-expanded-light-390x800.png"), false);
        write_row("PASS", cell, &citation(&scoped));
        let baseline_run = |revision: &str| {
            install(&baseline, captured!("scoped-base/visual-qa.json"), revision, captured!("scoped-base/127-0-0-1-52519-ranking-expanded-light-390x800.png"), false);
        };
        baseline_run(&base);
        park().unwrap();
        baseline_run(&head);
        let wrong_base_codes = gate_codes();
        // qa.visual_gate=release: only this delivery's own failing sweep holds the park,
        // until a base sweep shows the findings predate it.
        std::fs::write(root.join("config.toml"), "[qa]\nmode='batch'\napi_paths=['server/**']\n").unwrap();
        let own_failure = park().unwrap_err();
        assert!(crate::gates::codes_in(&own_failure).contains(&"G-171"), "{own_failure}");
        baseline_run(&base);
        park().unwrap();

        git(repo, &["switch", "--detach", "-q", &base]);
        let api_head = commit_file(repo, "server/routes/ranking.ts", "export const ranking = [];\n");
        let api_task = Task::new("cas-0304-api".into(), "Ranking API".into());
        crate::store::open_task_store(&root).unwrap().add(&api_task).unwrap();
        assert!(qa_evidence_close_gate_for_paths(&root, &api_task, repo, "main", Some(&api_head), None, Some(&base)).is_ok());
        assert_eq!((corrupt_codes, wrong_tip_codes, wrong_base_codes, stale_build_codes),
            (vec!["G-171"], vec!["G-171"], vec!["G-171"], vec!["G-171"]));
    }

    fn journey_mapped_batch_repo(env: &mut crate::test_env_guard::TestEnvGuard) -> (tempfile::TempDir, PathBuf, String) {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path();
        env.set_current_dir(repo);
        git(repo, &["init", "-q", "-b", "main"]);
        commit_file(repo, "docs/qa/journeys.md", "### HUB-J27 · Supervisor commands\n");
        let base = commit_file(repo, "scripts/journeys-for-diff.py", "print('{\"journeys\": [{\"id\": \"HUB-J27\"}]}')\n");
        let root = crate::store::init_cas_dir(repo).unwrap();
        std::fs::write(root.join("config.toml"), "[qa]\nmode='batch'\nvisual_gate='delivery'\n").unwrap();
        (temp, root, base)
    }

    fn batch_visual_ask(root: &Path, repo: &Path, task: &Task, head: &str, base: &str) -> bool {
        let evidence = qa_evidence_close_gate_for_paths(root, task, repo, "main", Some(head), None, Some(base)).unwrap();
        crate::gates::codes_in(&evidence.notes.join("\n")).contains(&"G-171")
    }

    #[test]
    fn batch_visual_ask_follows_the_delivery_rendered_paths_cas_f28b() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (temp, root, base) = journey_mapped_batch_repo(&mut env);
        let repo = temp.path();
        let tasks = crate::store::open_task_store(&root).unwrap();
        let backend = "cas-cli/src/ui/factory/daemon/runtime/supervisor_commands.rs";
        let style = "hub-web/src/app.css";
        let asked = [("cas-260d-replay", backend), ("cas-f28b-style", style)].map(|(id, path)| {
            git(repo, &["switch", "--detach", "-q", &base]);
            let head = commit_file(repo, path, "changed\n");
            let task = Task::new(id.into(), path.into());
            tasks.add(&task).unwrap();
            (path, batch_visual_ask(&root, repo, &task, &head, &base))
        });
        assert_eq!(asked, [(backend, false), (style, true)]);
    }

    #[test]
    fn tip_bound_published_images_satisfy_the_batch_visual_ask_cas_f28b() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (temp, root, base) = journey_mapped_batch_repo(&mut env);
        let repo = temp.path();
        git(repo, &["switch", "--detach", "-q", &base]);
        let head = commit_file(repo, "hub-web/src/app.css", "changed\n");
        let tasks = crate::store::open_task_store(&root).unwrap();
        let id = "cas-4aaf-replay";
        tasks.add(&Task::new(id.into(), "Header ellipsis".into())).unwrap();
        let image = cas_store::PublishedArtifact {
            id: "art-f28b0001".into(), task_id: id.into(), name: "after-390-dark.png".into(),
            mime: "image/png".into(), size_bytes: 8, sha256: "a".repeat(64),
            cloud_artifact_id: Some("cloud-f28b".into()), status: "committed".into(),
            cloud_url: None, slack_permalink: None, created_at: chrono::Utc::now().to_rfc3339(),
            revocation: None,
        };
        crate::artifacts::proof::record_published(&root, &image).unwrap();
        let asked_after_citing = |commit: &str| {
            let at = chrono::Utc::now().format("%Y-%m-%d %H:%M");
            tasks.append_note(id, &format!("[{at}] 🧪 PLATFORM_PROOF capture at {commit}: {}", image.id)).unwrap();
            batch_visual_ask(&root, repo, &tasks.get(id).unwrap(), &head, &base)
        };
        assert_eq!([asked_after_citing(&base), asked_after_citing(&head)], [true, false]);
    }

    #[test]
    fn css_outside_a_custom_list_owes_visual_evidence_at_batch_and_fast_lane_park_cas_f28b() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path();
        env.set_current_dir(repo);
        git(repo, &["init", "-q", "-b", "main"]);
        let base = commit_file(repo, "README.md", "base\n");
        git(repo, &["switch", "-q", "-c", "factory/worker"]);
        let head = commit_file(repo, "styles/app.css", "body { gap: 8px; }\n");
        let root = crate::store::init_cas_dir(repo).unwrap();
        std::fs::write(root.join("config.toml"), "[qa]\nmode='batch'\nvisual_gate='delivery'\nuser_facing_paths=['web/**']\n").unwrap();
        let task = Task::new("cas-f28b-custom-css".into(), "Spacing".into());
        crate::store::open_task_store(&root).unwrap().add(&task).unwrap();
        let fast_lane = fast_lane_visual_park_gate(&root, &task, repo, "main", Some(&head), None, Some(&base))
            .unwrap_err();
        assert_eq!(
            (batch_visual_ask(&root, repo, &task, &head, &base), crate::gates::codes_in(&fast_lane).contains(&"G-171")),
            (true, true),
        );
    }

    #[test]
    fn ledger_preflight_preserves_batch_evidence_ownership() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        env.set_current_dir(dir.path());
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        let artifacts = dir.path().join("artifacts");
        let mut config = crate::config::Config::default();
        config
            .set("factory.artifacts_root", artifacts.to_str().unwrap())
            .unwrap();
        let mut task = Task::new("cas-ledger-batch".into(), "Batch delivery".into());
        task.demo_statement = "Walk the assembled staging build".into();
        for (mode, allowed_missing) in [("batch", true), ("per_task", false)] {
            config.set("qa.mode", mode).unwrap();
            config.save(&root).unwrap();
            assert_eq!(
                ledger_preflight(&root, &task, true).is_ok(),
                allowed_missing,
                "{mode}: shared batch evidence must not become a missing individual ledger"
            );
        }
        config.set("qa.mode", "batch").unwrap();
        config.save(&root).unwrap();
        let task_dir =
            crate::config::project_factory_artifacts_root(&root, &artifacts).join(&task.id);
        std::fs::create_dir_all(&task_dir).unwrap();
        std::fs::write(task_dir.join("LEDGER.md"), "malformed evidence").unwrap();
        let _ = ledger_preflight(&root, &task, true)
                .unwrap_err();
        let ledger = task_dir.join("LEDGER.md");
        for (owner, covers, accepted) in [
            (task.id.as_str(), Vec::new(), true),
            ("cas-other", Vec::new(), false),
            ("cas-other", vec![task.id.clone()], true),
        ] {
            let mut author = task.clone();
            author.id = owner.into();
            let body = crate::qa_ledger::scaffold_with_coverage(&author, &[], "fixture-build", &covers)
                .replacen(&format!("# QA evidence: {owner}"), &format!("# QA evidence: {owner} — frozen sign-in release review"), 1);
            std::fs::write(&ledger, body).unwrap();
            let cli_check = crate::mcp::host::task_tests::check_qa_ledger(&ledger, &task);
            assert_eq!(cli_check.ok, accepted, "CLI {owner}");
            assert_eq!(ledger_preflight(&root, &task, true).is_ok(), accepted, "close {owner}");
        }
    }

    #[test]
    fn no_code_audit_report_named_ledger_is_not_a_qa_matrix() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        env.set_current_dir(dir.path());
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        let artifacts = dir.path().join("artifacts");
        let mut config = crate::config::Config::default();
        config
            .set("factory.artifacts_root", artifacts.to_str().unwrap())
            .unwrap();
        config.save(&root).unwrap();
        let mut task = Task::new("cas-audit".into(), "Audit tests".into());
        task.execution_note = Some("no-code".into());
        let task_dir =
            crate::config::project_factory_artifacts_root(&root, &artifacts).join(&task.id);
        std::fs::create_dir_all(&task_dir).unwrap();
        let ledger = task_dir.join("LEDGER.md");
        let audit = "# Test audit\n\n| layer | cost | where |\n|---|---|---|\n| unit | 3m | ci |\n\n| id | item | verdict | tests | evidence | fix | covering | confidence |\n|---|---|---|---|---|---|---|---|\n| L2 | a.rs:1 | dup | t | e | f | none needed: dead | high |\n";
        std::fs::write(&ledger, audit).unwrap();
        assert!(ledger_preflight(&root, &task, true).is_ok());
        // Declaring the canonical matrix restores validation.
        std::fs::write(&ledger, format!("schema: 2\n{audit}")).unwrap();
        assert!(ledger_preflight(&root, &task, true).is_err());
        // Code tasks keep checking every ledger.
        task.execution_note = None;
        std::fs::write(&ledger, audit).unwrap();
        assert!(ledger_preflight(&root, &task, true).is_err());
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

    fn git(repo: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(["-c", "user.name=QA", "-c", "user.email=qa@example.invalid"])
            .args(args)
            .current_dir(repo)
            .output()
            .expect("run git");
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    fn commit_file(repo: &Path, path: &str, body: &str) -> String {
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

    /// cas-1b4d: a merged delivery with deferred batch evidence closes inside
    /// an operator's rapid-response window (skip ledgered) and is refused for
    /// its batch receipt without one.
    #[test]
    fn rapid_response_window_skips_the_batch_debt_refusal_cas_1b4d() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path();
        git(repo, &["init", "-q", "-b", "main"]);
        let base = commit_file(repo, "README.md", "base\n");
        let head = commit_file(repo, "src/lib.rs", "pub fn fixed() {}\n");
        let cas_root = crate::store::init_cas_dir(repo).unwrap();
        std::fs::write(cas_root.join("config.toml"), "[qa]\nmode='per_task'\nevidence_gate=true\n").unwrap();
        let store = crate::store::open_task_store(&cas_root).unwrap();
        let mut epic = Task::new("cas-ep1c".into(), "Hotfix".into());
        epic.task_type = TaskType::Epic;
        store.add(&epic).unwrap();
        let mut task = Task::new("cas-de11".into(), "Fix".into());
        task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: cas_types::WorkTarget { repo_selector: "project:test".into(), target_branch: "main".into() },
            assignee: "worker".into(),
            branch: "factory/worker".into(),
            base_sha: base,
        });
        task.deliverables.factory_branch_anchor = Some(head.clone());
        store.add(&task).unwrap();
        store
            .add_dependency(&cas_types::Dependency::new(
                task.id.clone(), epic.id.clone(), cas_types::DependencyType::ParentChild,
            ))
            .unwrap();
        cas_store::defer_qa_batch_evidence(&cas_root, &task.id, &head).unwrap();
        let refusal = qa_evidence_close_gate(&cas_root, &task, repo, "main", Some(&head)).unwrap_err();

        let window = crate::rapid_response::enable(
            &cas_root, store.as_ref(), &epic.id, chrono::Duration::hours(1), "outage", "revert", chrono::Utc::now(),
        )
        .unwrap();
        qa_evidence_close_gate(&cas_root, &task, repo, "main", Some(&head)).expect("the window skips the batch wait");
        assert_eq!(crate::rapid_response::ledger(&cas_root, &window)[0].check, "batch-qa-receipt");
    }

    #[test]
    fn commit_receipt_is_judged_instead_of_the_live_factory_tip() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        commit_file(&repo, "README.md", "base\n");
        git(&repo, &["switch", "-q", "-c", "factory/worker"]);
        let rust_only = commit_file(&repo, "src/lib.rs", "pub fn fixed() {}\n");
        let hub_web = commit_file(&repo, "hub-web/dist/app.css", "body { color: red }\n");
        let cas_root = temp.path().join(".cas");
        std::fs::create_dir_all(&cas_root).unwrap();
        std::fs::write(cas_root.join("config.toml"), "[qa]\nmode='per_task'\n").unwrap();

        let mut task = Task::new("cas-e4d2-regression".to_string(), "Rust fix".to_string());
        task.assignee = Some("worker".to_string());

        assert_eq!(
            delivered_head(&task, &repo, "main", Some(&rust_only)).as_deref(),
            Some(rust_only.as_str())
        );
        assert_eq!(
            delivered_head(&task, &repo, "main", None).as_deref(),
            Some(hub_web.as_str()),
            "without a receipt the unmerged branch tip is still the delivery"
        );

        qa_evidence_close_gate(&cas_root, &task, &repo, "main", Some(&rust_only))
            .expect("a Rust-only receipt needs no QA evidence");
        let refusal = qa_evidence_close_gate(&cas_root, &task, &repo, "main", None)
            .expect("screenshots are advisory for an unmerged web surface");

        // A deleted lane must not replace its durable delivery with the
        // closing checkout's unrelated HEAD (cas-420af).
        task.deliverables.factory_branch_anchor = Some(rust_only.clone());
        git(&repo, &["switch", "-q", "main"]);
        git(&repo, &["branch", "-D", "factory/worker"]);
        assert_eq!(delivered_head(&task, &repo, "main", None), Some(rust_only));
    }

    fn merged_receipt_fixture_gh1181(
        first: &str,
        later: Option<&str>,
    ) -> (tempfile::TempDir, String) {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        commit_file(&repo, "README.md", "base\n");
        git(&repo, &["switch", "-q", "-c", "factory/worker"]);
        commit_file(&repo, first, "first delivery\n");
        git(&repo, &["switch", "-q", "main"]);
        git(
            &repo,
            &[
                "merge",
                "-q",
                "--no-ff",
                "factory/worker",
                "-m",
                "Merge first PR",
            ],
        );
        let receipt = git(&repo, &["rev-parse", "HEAD"]);
        if let Some(later) = later {
            git(&repo, &["switch", "-q", "-c", "later-pr"]);
            commit_file(&repo, later, "later delivery\n");
            git(&repo, &["switch", "-q", "main"]);
            git(
                &repo,
                &["merge", "-q", "--no-ff", "later-pr", "-m", "Merge later PR"],
            );
        }
        std::fs::create_dir_all(temp.path().join(".cas")).unwrap();
        (temp, receipt)
    }

    #[test]
    fn backend_merge_receipt_does_not_require_qa_for_later_ui_merge_gh1181() {
        let (temp, receipt) = merged_receipt_fixture_gh1181(
            "src/service.ts",
            Some("hub-web/dist/CoachReportPreview.vue"),
        );
        let repo = temp.path().join("repo");
        let mut task = Task::new("cas-8103".into(), "Backend delivery".into());
        task.assignee = Some("worker".into());
        qa_evidence_close_gate(
            &temp.path().join(".cas"),
            &task,
            &repo,
            "main",
            Some(&receipt),
        )
        .expect("the earlier backend merge must not own the later UI merge");
        let (from, to) = delivery_range(&repo, &receipt, "main", None).unwrap();
        assert_eq!(to, receipt);
        assert_eq!(
            range_paths(&repo, &from, &to),
            Some(vec!["src/service.ts".into()])
        );
    }

    #[test]
    fn ui_merge_receipt_keeps_its_own_qa_requirement_after_later_backend_merge_gh1181() {
        for later in [None, Some("src/service.ts")] {
            let (temp, receipt) = merged_receipt_fixture_gh1181("hub-web/dist/own.vue", later);
            // This attribution control exercises individual evidence ownership.
            std::fs::write(temp.path().join(".cas/config.toml"), "[qa]\nmode='per_task'\n").unwrap();
            let repo = temp.path().join("repo");
            let mut task = Task::new("cas-8104".into(), "UI delivery".into());
            task.assignee = Some("worker".into());
            let refusal = qa_evidence_close_gate(
                &temp.path().join(".cas"),
                &task,
                &repo,
                "main",
                Some(&receipt),
            )
            .expect_err("the receipt's own UI still requires QA, even at the current target");

            assert!(!refusal.contains("src/service.ts"), "{refusal}");
        }
    }

    #[test]
    fn worker_tip_merge_uses_its_integration_merge_range_gh1181() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        commit_file(&repo, "README.md", "base\n");
        git(&repo, &["switch", "-q", "-c", "factory/worker"]);
        commit_file(&repo, "src/service.ts", "backend delivery\n");
        let own_commit = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["switch", "-q", "main"]);
        commit_file(&repo, "hub-web/dist/epic.vue", "incoming epic UI\n");
        git(&repo, &["switch", "-q", "factory/worker"]);
        git(
            &repo,
            &[
                "merge",
                "-q",
                "--no-ff",
                "main",
                "-m",
                "Sync epic into worker",
            ],
        );
        let worker_tip = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["switch", "-q", "main"]);
        git(
            &repo,
            &[
                "merge",
                "-q",
                "--no-ff",
                "factory/worker",
                "-m",
                "Integrate worker delivery",
            ],
        );
        let integration = git(&repo, &["rev-parse", "HEAD"]);
        std::fs::create_dir_all(temp.path().join(".cas")).unwrap();
        let mut task = Task::new("cas-8105".into(), "Backend delivery after sync".into());
        task.assignee = Some("worker".into());
        // cas-cca7: measured from the pre-sync anchor (the task's last own
        // commit), the first ancestry-path merge is the lane's own target
        // sync, whose first-parent diff is the incoming epic UI. Both heads
        // must resolve to the integration merge and the task-only paths.
        for head in [&worker_tip, &own_commit] {
            qa_evidence_close_gate(&temp.path().join(".cas"), &task, &repo, "main", Some(head))
                .expect("a worker sync merge must not adopt the epic's UI as its own delivery");
            let (from, to) = delivery_range(&repo, head, "main", None).unwrap();
            assert_eq!(to, integration, "head {head}");
            assert_eq!(
                range_paths(&repo, &from, &to),
                Some(vec!["src/service.ts".into()])
            );
        }
    }

    /// cas-bde8 (GH #978): task A's UI commits on a reused factory branch were
    /// merged by PR, but the local `main` was never refreshed. Backend-only
    /// task B, next on the same branch, is judged against `origin/main`, where
    /// A's commits already live, so it owes no web QA evidence.
    #[test]
    fn a_stale_local_target_does_not_charge_the_previous_tasks_ui_to_this_task() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        commit_file(&repo, "README.md", "base\n");
        git(&repo, &["switch", "-q", "-c", "factory/worker"]);
        let task_a = commit_file(&repo, "hub-web/dist/app.css", "body { color: red }\n");
        // The PR merged A into the remote main; local main is stale.
        git(&repo, &["switch", "-q", "--detach", "main"]);
        git(
            &repo,
            &["merge", "-q", "--no-ff", "-m", "Merge PR: task A", &task_a],
        );
        let merged = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["update-ref", "refs/remotes/origin/main", &merged]);
        git(&repo, &["switch", "-q", "factory/worker"]);
        commit_file(&repo, "src/lib.rs", "pub fn backend() {}\n");
        let cas_root = temp.path().join(".cas");
        std::fs::create_dir_all(&cas_root).unwrap();
        let mut task = Task::new("cas-bde8-b".to_string(), "Backend fix".to_string());
        task.assignee = Some("worker".to_string());

        qa_evidence_close_gate(&cas_root, &task, &repo, "main", None)
            .expect("task B's own diff is backend-only against origin/main");
    }

    /// cas-bde8 (GH #978): a squash-merged PR leaves task A's commits outside
    /// the target's ancestry, so no branch diff can separate them. The close
    /// path's task-attributed paths can, and they are what is judged.
    #[test]
    fn attributed_paths_judge_only_this_tasks_delivery_after_a_squash_merge() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        commit_file(&repo, "README.md", "base\n");
        git(&repo, &["switch", "-q", "-c", "factory/worker"]);
        let task_a = commit_file(&repo, "hub-web/dist/app.css", "body { color: red }\n");
        // Squash merge: the remote main carries A's change as a new commit.
        // It needs its own message: with commit_file's message (the path), the
        // same parent, tree and author inside one clock second, git computes
        // A's own id, A becomes an ancestor of origin/main, and the fixture is
        // no longer a squash merge (cas-e5ac: red in CI, empty branch diff).
        git(&repo, &["switch", "-q", "--detach", "main"]);
        // main predates A, so its checkout has no hub-web/dist yet.
        std::fs::create_dir_all(repo.join("hub-web/dist")).unwrap();
        std::fs::write(repo.join("hub-web/dist/app.css"), "body { color: red }\n").unwrap();
        git(&repo, &["add", "hub-web/dist/app.css"]);
        git(&repo, &["commit", "-q", "-m", "Task A (#1) (squashed)"]);
        let squashed = git(&repo, &["rev-parse", "HEAD"]);
        assert_ne!(squashed, task_a, "the squash commit is a new commit");
        git(
            &repo,
            &["update-ref", "refs/remotes/origin/main", &squashed],
        );
        let a_is_ancestor = Command::new("git")
            .args(["merge-base", "--is-ancestor", &task_a, "origin/main"])
            .current_dir(&repo)
            .status()
            .expect("run git")
            .success();
        assert!(
            !a_is_ancestor,
            "a squash merge leaves task A's commit outside origin/main's ancestry"
        );
        git(&repo, &["switch", "-q", "factory/worker"]);
        commit_file(&repo, "src/lib.rs", "pub fn backend() {}\n");
        let cas_root = temp.path().join(".cas");
        std::fs::create_dir_all(&cas_root).unwrap();
        std::fs::write(cas_root.join("config.toml"), "[qa]\nmode='per_task'\n").unwrap();
        let mut task = Task::new("cas-bde8-squash".to_string(), "Backend fix".to_string());
        task.assignee = Some("worker".to_string());

        let own = vec!["src/lib.rs".to_string()];
        qa_evidence_close_gate_for_paths(
            &cas_root,
            &task,
            &repo,
            "main",
            None,
            Some(own.as_slice()),
            None,
        )
        .expect("only this task's backend change is judged");
        // Without attribution the branch diff still sees A's UI: this is why
        // the close path passes the attributed paths.
        let refusal = qa_evidence_close_gate(&cas_root, &task, &repo, "main", None)
            .expect("unmerged UI evidence is advisory even without attribution");

        // An empty set from a selected delivery range is authoritative.
        // Callers pass None when attribution found no delivery range.
        qa_evidence_close_gate_for_paths(
            &cas_root,
            &task,
            &repo,
            "main",
            None,
            Some(Vec::<String>::new().as_slice()),
            None,
        )
        .expect("an attributed merge-only delivery has no UI change");

        // cas-cab8: a spike that made no commits sits on the target's tip, whose
        // last commit changed UI and a guard workflow. With nothing naming a
        // delivery, that tip is not the spike's, so no journey or Tier 2 proof
        // is owed.
        git(&repo, &["switch", "-q", "factory/worker"]);
        git(&repo, &["reset", "-q", "--hard", "origin/main"]);
        let spike = |id: &str| {
            let mut spike = Task::new(id.to_string(), "Spike".to_string());
            spike.task_type = TaskType::Spike;
            spike.assignee = Some("worker".to_string());
            spike
        };
        qa_evidence_close_gate(&cas_root, &spike("cas-cab8-empty"), &repo, "main", None)
            .expect("an empty delivery owes no journeys or adversarial probe");
        // Adversarial probe: the same spike that does change guard code is still
        // Tier 2, and the target's UI commit is still not charged to it.
        std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
        commit_file(&repo, ".github/workflows/lane.yml", "name: lane\n");
        let refusal = qa_evidence_close_gate(&cas_root, &spike("cas-cab8-guard"), &repo, "main", None)
            .expect_err("a spike that changes guard code is Tier 2");
        assert!(refusal.contains("G-52") && refusal.contains(".github/workflows/lane.yml"), "{refusal}");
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
