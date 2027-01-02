use super::*;
use cas_types::{FindingLikelihood, FindingReach, FindingSeverity, ReviewImpact};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Scope {
    repository: PathBuf,
    head: String,
    base: String,
    files: Vec<String>,
    criteria: String,
    parent_criteria: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    repair_artifacts: Vec<RepairArtifactScope>,
}

/// What every review of this task covers: each acceptance criterion and each
/// declared risk, by the name its verdict's `coverage` uses, with what to check.
pub(crate) fn review_areas(task: &Task) -> Vec<(String, String)> {
    use cas_types::TaskRisk;
    let mut areas: Vec<_> = criteria(&task.acceptance_criteria).into_iter().enumerate()
        .map(|(index, text)| (format!("criterion {}", index + 1), text.to_owned())).collect();
    if areas.is_empty() { areas.push(("task goal".into(), "The outcome the task description asks for.".into())); }
    areas.extend(task.risk.iter().filter_map(|risk| Some((format!("risk {risk}"), match risk {
        TaskRisk::BlastRadius => "Every caller, consumer and sibling path of each changed declaration.",
        TaskRisk::Concurrency => "Races between the changed reads and writes, repeated or overlapping actions, lock order, and state trusted after it went stale.",
        TaskRisk::Platform => "Linux and macOS behavior of each changed path.",
        TaskRisk::None => return None,
    }.into()))));
    areas
}

/// Criteria numbered from a line starting `1.`, inline or one per line; else
/// one per bullet; else the whole text.
fn criteria(text: &str) -> Vec<&str> {
    let text = text.trim();
    let mut starts: Vec<usize> = Vec::new();
    loop {
        let (from, marker) = (starts.last().map_or(0, |start| start + 1), format!("{}. ", starts.len() + 1));
        let next = text.char_indices().map(|(at, _)| at).filter(|&at| at >= from && text[at..].starts_with(&marker))
            .find(|&at| match text[..at].chars().next_back() {
                None | Some('\n') => true,
                Some(before) => !starts.is_empty() && before.is_whitespace(),
            });
        match next { Some(at) => starts.push(at), None => break }
    }
    if starts.is_empty() {
        let mut at = 0;
        for line in text.split_inclusive('\n') {
            if line.starts_with("- ") || line.starts_with("* ") { starts.push(at); }
            at += line.len();
        }
    }
    if starts.is_empty() && !text.is_empty() { starts.push(0); }
    let ends = starts.iter().skip(1).copied().chain([text.len()]);
    starts.iter().zip(ends).map(|(&start, end)| text[start..end].trim()).collect()
}

/// Every earlier review round, oldest first: each verdict with its findings, and
/// each unrecorded rejection a supervisor passed on. `repair` is what
/// the delivery then changed, up to the next round or this `review`.
pub(super) fn earlier_reviews(core: &CasCore, task: &Task, dispatch: &str, review: &serde_json::Value)
    -> Result<Vec<serde_json::Value>, String>
{
    let mut rounds: Vec<_> = reviewed_history(core, task, dispatch)?.into_iter().map(|verdict| {
        let scope: Option<Scope> = verdict.dispatch_id.as_deref()
            .and_then(|id| std::fs::read(path(&core.cas_root, id)).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        let findings: Vec<_> = verdict.issues.iter().filter(|issue| verdict.is_blocking_issue(issue)).collect();
        (verdict.created_at, scope.map(|scope| scope.head), serde_json::json!({
            "verdict":verdict.id, "status":verdict.status, "approach_stands":verdict.rejection.stands, "summary":verdict.summary, "findings":findings}))
    }).collect();
    for (at, returned) in crate::tools::core::task::repeat_review::supervisor_returns(&core.cas_root, &task.id).map_err(|e| e.to_string())? {
        // A refused return judged the version still parked, not an earlier one.
        if returned["rejection"] != true || (returned["held"] == true && returned["head"] == review["head"]) { continue; }
        rounds.push((at, returned["head"].as_str().map(str::to_owned), serde_json::json!({"status":"returned by the supervisor", "summary":returned["reason"]})));
    }
    rounds.sort_by_key(|(at, ..)| *at);
    let text = |key: &str| review[key].as_str().map(str::to_owned);
    let (repository, base, mut next) = (text("repository"), text("base"), text("head"));
    for (_, head, round) in rounds.iter_mut().rev() {
        if let (Some(repository), Some(base), Some(head), Some(next)) = (&repository, &base, head.as_ref(), &next) {
            round["repair"] = serde_json::json!(git(Path::new(repository), &["log", "--reverse", "--no-merges", "--stat",
                "--format=%h %s%n%b", next, &format!("^{head}"), &format!("^{base}")]).ok());
        }
        round["reviewed_sha"] = serde_json::json!(head);
        next = head.clone().or(next);
    }
    Ok(rounds.into_iter().map(|(_, _, round)| round).collect())
}

/// Resolve the live or parked delivery without binding an independent review to a dispatch.
pub(super) fn independent(core: &CasCore, task: &Task, parent: Option<&Task>) -> Result<serde_json::Value, String> {
    let history = reviewed_history(core, task, "")?;
    let mut review = serde_json::json!({"mode":"full", "reason":"independent_review", "known_limits":known_limits(&history)});
    let start = task.deliverables.factory_branch_start.as_ref();
    let Some(target) = task.deliverables.work_target.as_ref().or(start.map(|start| &start.work_target)) else { return Ok(review); };
    let repository = crate::tools::core::task::repo_context::resolve_repo_context(&core.cas_root, target)?.repo_root;
    let commit = |rev: &str| git(&repository, &["rev-parse", "--verify", "--quiet", &format!("{rev}^{{commit}}")]).ok();
    // A parked tip is the delivery even after its lane moved on; before a park
    // the lane itself is.
    let parked = task.deliverables.factory_branch_anchor.as_deref().and_then(commit);
    let lane = start.and_then(|start| commit(&format!("refs/heads/{}", start.branch)));
    let head = if matches!(task.status, cas_types::TaskStatus::Open | cas_types::TaskStatus::InProgress) { lane.or(parked) } else { parked.or(lane) };
    let Some(head) = head else { return Ok(review); };
    // Once landed, the merge base is the head itself; the start still bounds it.
    let base = review_target_for_mode(&repository, &target.target_branch, task.delivery_mode).ok()
        .and_then(|target| git(&repository, &["merge-base", &target, &head]).ok())
        .filter(|base| *base != head)
        .or_else(|| start.map(|start| own_base(&repository, &head, start)));
    if let Some(base) = &base
        && history.iter().any(Verification::is_rejected)
        && let Some(files) = changed_paths(&repository, base, &head)?.into_iter().collect::<Option<Vec<_>>>()
    {
        let current = Scope {
            repository: repository.clone(), head: head.clone(), base: base.clone(), files,
            criteria: task.acceptance_criteria.clone(),
            parent_criteria: parent.map(|parent| parent.acceptance_criteria.clone()),
            repair_artifacts: Vec::new(),
        };
        review = compare_review(core, task, Some(current), &history, None)?;
    }
    review["repository"] = serde_json::json!(repository);
    review["base"] = serde_json::json!(base);
    review["head"] = serde_json::json!(head);
    Ok(review)
}

/// Where a started delivery's own change begins, without a candidate to bound
/// it. A lane that merged its target since the start begins after what that
/// merge brought in (cas-7c9e); otherwise it begins at the start. A lane tip
/// that is itself a merge, landed by fast-forward, reads as an integration
/// merge whose first parent is the worker's own work, so the start stands.
fn own_base(repository: &Path, head: &str, start: &cas_types::FactoryBranchStart) -> String {
    crate::delivery_identity::DeliveryIdentity::measure(
        repository, head, &start.work_target.target_branch, Some(&start.base_sha),
    )
    .map(|identity| identity.base)
    .filter(|base| base != head && git(repository, &["merge-base", "--is-ancestor", &start.base_sha, base]).is_ok())
    .filter(|base| git(repository, &["rev-parse", "--verify", "--quiet", &format!("{head}^2")]).is_err()
        || git(repository, &["rev-parse", &format!("{head}^1")]).is_ok_and(|first| first != *base))
    .unwrap_or_else(|| start.base_sha.clone())
}

use cas_review_facts::rejections::review_scope_path as path;

fn read_recorded(root: &Path, dispatch: &str) -> Result<Option<Scope>, String> {
    match std::fs::read(path(root, dispatch)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|e| e.to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

pub(super) fn recorded_repair_artifacts(
    root: &Path,
    dispatch: &str,
) -> Result<Option<Vec<RepairArtifactScope>>, String> {
    Ok(read_recorded(root, dispatch)?.map(|scope| scope.repair_artifacts))
}

fn capture_with_repair_artifacts(
    core: &CasCore,
    task: &Task,
    parent: Option<&Task>,
    dispatch: &VerificationDispatch,
    explicit_repair_artifacts: Option<&[RepairArtifactScope]>,
) -> Result<Option<Scope>, String> {
    let (repository, head, base) = if let Some(candidate) = candidate_for_dispatch(&core.cas_root, dispatch)? {
        let base = git(&candidate.repository, &["merge-base", &candidate.target_sha, &candidate.source_sha])?;
        (candidate.repository, candidate.source_sha, base)
    } else if let (Some(proof), Some(start)) = (&dispatch.repository, &task.deliverables.factory_branch_start) {
        let (repository, head) = (PathBuf::from(&proof.repository_root), proof.head_commit.clone());
        // The target can move while this dispatch is reviewed; its recorded base stands.
        let base = std::fs::read(path(&core.cas_root, &dispatch.id)).ok()
            .and_then(|bytes| serde_json::from_slice::<Scope>(&bytes).ok())
            .filter(|scope| scope.head == head)
            .map_or_else(|| own_base(&repository, &head, start), |scope| scope.base);
        (repository, head, base)
    } else {
        return Ok(None);
    };
    // A path that is not UTF-8 cannot round-trip as a pathspec; that
    // delivery keeps full reviews.
    let Some(files) = changed_paths(&repository, &base, &head)?.into_iter().collect::<Option<Vec<_>>>() else {
        return Ok(None);
    };
    let repair_artifacts = match explicit_repair_artifacts {
        Some(artifacts) => artifacts.to_vec(),
        None => materialize_repair_artifacts(&core.cas_root, task, Some(&head))?,
    };
    Ok(Some(Scope {
        repository,
        head,
        base,
        files,
        criteria: task.acceptance_criteria.clone(),
        parent_criteria: parent.map(|parent| parent.acceptance_criteria.clone()),
        repair_artifacts,
    }))
}

/// Bind a dispatch's review scope (including the exact repair artifacts
/// materialized for this dispatch) at dispatch creation time so later decision
/// notes or branch moves cannot widen or alter it.
pub(super) fn record_for_dispatch(
    core: &CasCore,
    task: &Task,
    dispatch: &VerificationDispatch,
    repair_artifacts: &[RepairArtifactScope],
) -> Result<(), String> {
    let parent = core
        .open_task_store()
        .map_err(|e| e.message.to_string())?
        .get_parent_epic(&task.id)
        .map_err(|e| e.to_string())?;
    let current =
        capture_with_repair_artifacts(core, task, parent.as_ref(), dispatch, Some(repair_artifacts))?;
    if let Some(current) = &current {
        let scope_path = path(&core.cas_root, &dispatch.id);
        std::fs::create_dir_all(scope_path.parent().unwrap()).map_err(|e| e.to_string())?;
        write_once(&scope_path, current)?;
    }
    Ok(())
}

/// Paths changed between two commits, read NUL-delimited so Git never quotes
/// them, and unpaired so a rename names both its source and destination
/// (GH #2930). `None` marks a path that is not UTF-8.
fn changed_paths(repository: &Path, from: &str, to: &str) -> Result<Vec<Option<String>>, String> {
    Ok(git_bytes(repository, &["diff", "--name-only", "-z", "--no-renames", from, to, "--"])?
        .split(|byte| *byte == 0).filter(|path| !path.is_empty())
        .map(|path| String::from_utf8(path.to_vec()).ok()).collect())
}

/// Capture this dispatch's scope and keep it, so a later repair review can
/// compare against it whichever route reviewed this one (cas-aa157). Once
/// recorded for a dispatch, the bound scope stands unchanged.
fn record(core: &CasCore, task: &Task, parent: Option<&Task>, dispatch: &VerificationDispatch) -> Result<Option<Scope>, String> {
    if let Some(existing) = read_recorded(&core.cas_root, &dispatch.id)? {
        return Ok(Some(existing));
    }
    let current = capture_with_repair_artifacts(core, task, parent, dispatch, None)?;
    if let Some(current) = &current {
        let scope_path = path(&core.cas_root, &dispatch.id);
        std::fs::create_dir_all(scope_path.parent().unwrap()).map_err(|e| e.to_string())?;
        write_once(&scope_path, current)?;
    }
    Ok(current)
}

/// Keep an independent rejection's scope under the dispatch it committed with,
/// where the next review of the repair looks for it.
pub(crate) fn record_independent(core: &CasCore, task: &Task, review: &str, dispatch: &VerificationDispatch) -> Result<(), String> {
    let parent = core.open_task_store().map_err(|e| e.message.to_string())?
        .get_parent_epic(&task.id).map_err(|e| e.to_string())?;
    record(core, task, parent.as_ref(), dispatch)?;
    let _ = std::fs::remove_file(path(&core.cas_root, review));
    Ok(())
}

// A rejected close can be retried without request_changes. Conversely, a
// synced task can carry the rejection without the reviewing machine's store.
fn repair_anchor(task: &Task) -> Option<&str> {
    let delivery = &task.deliverables;
    delivery.premerge_repair.as_ref()
        .filter(|repair| repair.repair_cycle == delivery.delivery_cycle
            || (delivery.delivery_cycle == 0 && repair.repair_cycle == 1))
        .map(|repair| repair.rejected_anchor.as_str())
        .or_else(|| delivery.declined_factory_anchors().last().map(String::as_str))
}

fn portable_repair(task: &Task) -> bool {
    repair_anchor(task).is_some() || task.notes.contains(cas_store::REQUEST_CHANGES_AUDIT_PREFIX)
        || task.notes.lines().any(|line| line.starts_with("VERIFIER_BLOCKERS "))
}

pub fn inputs(core: &CasCore, task: &Task, parent: Option<&Task>, dispatch: &VerificationDispatch) -> Result<serde_json::Value, String> {
    let current = record(core, task, parent, dispatch)?;
    let history = reviewed_history(core, task, &dispatch.id)?;
    compare_review(core, task, current, &history, Some(dispatch))
}

fn compare_review(core: &CasCore, task: &Task, current: Option<Scope>, history: &[Verification], dispatch: Option<&VerificationDispatch>)
    -> Result<serde_json::Value, String>
{
    let prior = history.iter().find(|v| v.is_rejected());
    let blocking = prior.map(|prior| prior.issues.iter().filter(|issue| prior.is_blocking_issue(issue)).collect::<Vec<_>>())
        .unwrap_or_default();
    let known_limits = known_limits(history);
    let (base, head) = current.as_ref().map(|scope| (scope.base.clone(), scope.head.clone())).unzip();
    let full = |reason: &str| match prior {
        Some(prior) => serde_json::json!({"mode":"full", "reason":reason, "base":base, "head":head,
            "prior_verdict":prior.summary, "prior_blocking_findings":blocking, "known_limits":known_limits}),
        None => serde_json::json!({"mode":"full", "reason":reason, "base":base, "head":head}),
    };
    let Some(current) = current else { return Ok(full("no_source_boundary")); };
    let Some(prior) = prior else {
        return Ok(full(if portable_repair(task) { "portable_repair" } else { "first_review" }));
    };
    let Some(prior_dispatch) = prior.dispatch_id.as_deref() else { return Ok(full("legacy_review")); };
    if let Some(dispatch) = dispatch
        && let Some(candidate) = original_candidate_for_dispatch(&core.cas_root, dispatch)?
    {
        let earlier = cas_store::get_verification_dispatch(&core.cas_root, prior_dispatch)
            .map_err(|error| error.to_string())?;
        if let Some(previous) = original_candidate_for_dispatch(&core.cas_root, &earlier)?
            && (previous.repository != candidate.repository
                || previous.target_branch != candidate.target_branch
                || (previous.target_sha != candidate.target_sha
                    && !previous.disjoint_target_advance(&candidate.target_sha)?))
        {
            return Ok(full("target_scope_changed"));
        }
    }
    let Some(previous) = read_recorded(&core.cas_root, prior_dispatch)? else { return Ok(full("legacy_review")); };
    if dispatch.is_none() {
        if current.head == previous.head { return Ok(full("unchanged_head")); }
        if previous.base != current.base { return Ok(full("target_scope_changed")); }
    }
    if previous.criteria != current.criteria || previous.parent_criteria != current.parent_criteria {
        return Ok(full("criteria_changed"));
    }
    if git(&current.repository, &["merge-base", "--is-ancestor", &previous.head, &current.head]).is_err() {
        return Ok(full("source_scope_changed"));
    }
    let owned: std::collections::BTreeSet<&str> =
        previous.files.iter().chain(&current.files).map(String::as_str).collect();
    let changed: Vec<String> = changed_paths(&current.repository, &previous.head, &current.head)?
        .into_iter().flatten().filter(|file| owned.contains(file.as_str())).collect();
    let modules: Vec<_> = previous.files.iter().filter_map(|file| Path::new(file).parent()).collect();
    if changed.iter().any(|file| !previous.files.contains(file)
        && !modules.iter().any(|module| !module.as_os_str().is_empty() && Path::new(file).starts_with(module)))
    {
        return Ok(full("modules_changed"));
    }
    let diff = if changed.is_empty() { String::new() } else {
        let mut args = vec!["--literal-pathspecs", "diff", "--no-ext-diff", "--no-textconv", previous.head.as_str(), current.head.as_str(), "--"];
        args.extend(changed.iter().map(String::as_str));
        git(&current.repository, &args)?
    };
    let names = regex::Regex::new(r"(?:pub(?:\([^)]*\))?\s+(?:async\s+)?(?:fn|struct|enum|trait|type)|export\s+(?:async\s+)?(?:function|class|interface|type|const))\s+([A-Za-z_][A-Za-z0-9_]*)").map_err(|e| e.to_string())?;
    let mut symbols = std::collections::BTreeSet::new();
    let mut parser = cas_code::MultiLanguageParser::new().map_err(|e| e.to_string())?;
    for file in changed.iter().filter(|file| source_file(file)) {
        let read = |head: &str| git_bytes(&current.repository, &["show", &format!("{head}:{file}")])
            .ok().map(|source| String::from_utf8_lossy(&source).into_owned());
        let (before, after) = (read(&previous.head), read(&current.head));
        if (before.is_none() || after.is_none())
            && let Some(stem) = Path::new(file).file_stem().and_then(|s| s.to_str())
            && !matches!(stem, "mod" | "lib" | "index") { symbols.insert(stem.to_owned()); }
        let hunks = git(&current.repository, &["--literal-pathspecs", "diff", "-U0", "--no-color", "--no-renames", "--no-ext-diff",
            "--no-textconv", previous.head.as_str(), current.head.as_str(), "--", file.as_str()])?;
        let (mut removed, mut added) = (Vec::new(), Vec::new());
        for header in hunks.lines().filter_map(|line| line.strip_prefix("@@ -")) {
            let mut sides = header.split(' ');
            removed.extend(sides.next().and_then(line_range));
            added.extend(sides.next().and_then(|side| side.strip_prefix('+')).and_then(line_range));
        }
        if let Some(before) = before { symbols.extend(touched(&mut parser, &names, file, &before, &removed)); }
        if let Some(after) = after { symbols.extend(touched(&mut parser, &names, file, &after, &added)); }
    }
    let (consumers, consumer_search_complete) = find_consumers(&current, &symbols, &changed)?;
    Ok(serde_json::json!({
        "mode":"delta", "prior_rounds":history.len(), "prior_reviewed_sha":previous.head, "base":current.base, "head":current.head,
        "prior_blocking_findings":blocking, "known_limits":known_limits,
        "prior_verdict":prior.summary, "diff":diff, "consumer_candidates":consumers,
        "consumer_symbols":symbols, "consumer_search_complete":consumer_search_complete,
    }))
}

/// Approved and rejected verdicts of earlier dispatches, newest first.
fn reviewed_history(core: &CasCore, task: &Task, dispatch: &str) -> Result<Vec<Verification>, String> {
    let mut history: Vec<_> = core.open_verification_store().map_err(|e| e.to_string())?
        .get_for_task(&task.id).map_err(|e| e.to_string())?.into_iter()
        .filter(|verdict| matches!(verdict.status, VerificationStatus::Approved | VerificationStatus::Rejected)
            && verdict.dispatch_id.as_deref() != Some(dispatch))
        .collect();
    history.sort_by_key(|verdict| std::cmp::Reverse(verdict.created_at));
    Ok(history)
}

/// cas-aa157: recorded findings that did not block (`review_issue_is_known_limit`,
/// the same rule the gate counts). The next review sees them so it does not
/// raise them again; each occurrence is kept apart by its line.
fn known_limits(history: &[Verification]) -> Vec<&VerificationIssue> {
    let mut seen = std::collections::BTreeSet::new();
    history.iter().flat_map(|verdict| verdict.issues.iter())
        .filter(|issue| cas_types::review_issue_is_known_limit(issue))
        .filter(|issue| seen.insert((issue.file_label(), issue.line, issue.category.as_str(), issue.problem.as_str())))
        .collect()
}

/// Where a line of the prior reviewed commit sits in the current one.
#[derive(Debug, PartialEq)]
enum Moved {
    To(usize),
    /// The line was rewritten; these are its replacement lines (none when deleted).
    Rewritten(usize, usize),
}

/// The `(start, count)` of both sides of a zero-context hunk header.
fn hunk_sides(header: &str) -> Option<((usize, usize), (usize, usize))> {
    let mut sides = header.strip_prefix("@@ -")?.split(' ');
    let side = |text: &str| -> Option<(usize, usize)> {
        let (start, count) = text.split_once(',').unwrap_or((text, "1"));
        Some((start.parse().ok()?, count.parse().ok()?))
    };
    Some((side(sides.next()?)?, side(sides.next()?.strip_prefix('+')?)?))
}

/// Map `line` through zero-context hunks from the old side to the new side.
fn move_line(hunks: &[((usize, usize), (usize, usize))], line: usize) -> Moved {
    let mut shift = 0isize;
    for &((old, old_count), (new, new_count)) in hunks {
        if old_count == 0 {
            // A pure insertion after old line `old`.
            if line > old { shift += new_count as isize; continue; }
            break;
        }
        if line < old { break; }
        if line < old + old_count {
            return Moved::Rewritten(new, new + new_count);
        }
        shift += new_count as isize - old_count as isize;
    }
    Moved::To((line as isize + shift).max(0) as usize)
}

fn normalized(file: &str) -> &str {
    file.trim().trim_start_matches("./")
}

fn is_repo_relative_pathspec(file: &str) -> bool {
    let path = Path::new(file);
    !file.is_empty()
        && !path.is_absolute()
        && !path.components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        })
}

/// Whether `issue` targets one of the exact verified repair artifacts bound to
/// this dispatch: by exact published name, artifact id, `<id>-<name>`, or exact
/// (or canonicalized) materialized path. Never matches repo subpaths that only
/// share a basename (e.g. `migrations/backfill.sql`) or unrelated files.
fn issue_matches_repair_artifact(
    issue: &VerificationIssue,
    artifacts: &[RepairArtifactScope],
) -> bool {
    let raw = issue.file.trim();
    if raw.is_empty() || artifacts.is_empty() {
        return false;
    }
    let norm = normalized(raw);
    let raw_path = Path::new(raw);
    let raw_canon = raw_path
        .is_absolute()
        .then(|| std::fs::canonicalize(raw_path).ok())
        .flatten();
    artifacts.iter().any(|artifact| {
        norm == artifact.name
            || norm == artifact.artifact_id
            || norm == format!("{}-{}", artifact.artifact_id, artifact.name)
            || raw_path == artifact.path.as_path()
            || raw_canon.as_ref().is_some_and(|canon| {
                canon == &artifact.path
                    || std::fs::canonicalize(&artifact.path)
                        .ok()
                        .is_some_and(|art_canon| canon == &art_canon)
            })
    })
}

/// Whether `issue` restates a prior blocker. The identity taken before redaction
/// decides it, because two findings can share one redacted text. The prompt shows
/// the redacted text, so a copy of it restates too, and inherits the identity
/// when only one prior blocker reads that way.
fn restates_blocker(prior: Option<&cas_types::Verification>, blockers: &[(usize, &VerificationIssue)],
    issue: &mut VerificationIssue, same_line: impl Fn(Option<u32>, Option<u32>) -> bool) -> bool
{
    let key = issue.blocker_key();
    let mut copied = std::collections::BTreeSet::new();
    let mut restates = false;
    for &(index, earlier) in blockers {
        if normalized(&earlier.file) != normalized(&issue.file) || !same_line(earlier.line, issue.line) { continue; }
        let prior_key = prior.and_then(|v| v.rejection.blockers.get(index)).and_then(Option::as_ref);
        if prior_key == Some(&key) { return true; }
        if earlier.category == issue.category && earlier.problem.split_whitespace().eq(issue.problem.split_whitespace()) {
            restates = true;
            copied.extend(prior_key);
        }
    }
    if copied.len() == 1 { issue.prior_blocker = copied.pop_first().cloned(); }
    restates
}

/// A repair can reopen a prior blocker or cause a serious common-path regression.
/// Locate both in the bound candidate, excluding lines from unrelated target merges.
pub fn repair_may_block(core: &CasCore, task: &Task, dispatch: &VerificationDispatch, issues: &mut [VerificationIssue])
    -> Result<Vec<bool>, String>
{
    let parent = core.open_task_store().map_err(|e| e.message.to_string())?
        .get_parent_epic(&task.id).map_err(|e| e.to_string())?;
    let current = record(core, task, parent.as_ref(), dispatch)?;
    let history = reviewed_history(core, task, &dispatch.id)?;
    let prior = history.iter().find(|v| v.is_rejected());
    if prior.is_none() && !portable_repair(task) { return Ok(vec![true; issues.len()]); }
    let blockers: Vec<_> = prior.into_iter().flat_map(|v| v.issues.iter().enumerate().filter(|(_, issue)| v.is_blocking_issue(issue))).collect();
    // Without a comparable source boundary only exact restatements are identifiable.
    let mut unbound = || Ok(issues.iter_mut()
        .map(|issue| restates_blocker(prior, &blockers, issue, |was, now| was == now)).collect());
    let Some(current) = current else { return unbound(); };
    let Some(now) = dispatch.repository.as_ref().map(|proof| proof.head_commit.as_str()) else { return unbound(); };
    let (previous_head, was, previous_files, previous_artifacts) = if let Some(id) = prior.and_then(|v| v.dispatch_id.as_deref()) {
        let Some(previous) = read_recorded(&core.cas_root, id)? else { return unbound(); };
        let earlier = cas_store::get_verification_dispatch(&core.cas_root, id).map_err(|e| e.to_string())?;
        let Some(proof) = earlier.repository else { return unbound(); };
        (previous.head, proof.head_commit, previous.files, previous.repair_artifacts)
    } else {
        let Some(anchor) = repair_anchor(task).filter(|sha| matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit()))
            else { return unbound(); };
        (anchor.to_owned(), anchor.to_owned(), Vec::new(), Vec::new())
    };
    let repo = &current.repository;
    if git(repo, &["merge-base", "--is-ancestor", &previous_head, &current.head]).is_err() { return unbound(); }
    let repairs: std::collections::BTreeSet<String> = git(repo, &["rev-list", current.head.as_str(),
        &format!("^{previous_head}"), &format!("^{}", current.base)])?.lines().map(str::to_owned).collect();
    let owned: std::collections::BTreeSet<&str> =
        previous_files.iter().chain(&current.files).map(String::as_str).collect();
    let files: Vec<String> = changed_paths(repo, &previous_head, &current.head)?.into_iter().flatten()
        .filter(|file| owned.contains(file.as_str())).collect();
    let mut repaired = std::collections::BTreeMap::<&str, std::collections::BTreeSet<usize>>::new();
    if !repairs.is_empty() && !files.is_empty() {
        let mut args = vec!["--literal-pathspecs", "ls-tree", "-r", "-z", "--name-only", now, "--"];
        args.extend(files.iter().map(String::as_str));
        let present = git_bytes(repo, &args)?;
        for name in present.split(|byte| *byte == 0).filter(|name| !name.is_empty()) {
            let Some(file) = files.iter().find(|file| file.as_bytes() == name) else { continue };
            let blame = git(repo, &["--literal-pathspecs", "-c", "blame.ignoreRevsFile=", "blame", "--porcelain",
                now, "--", file.as_str()])?;
            let lines = repaired.entry(file.as_str()).or_default();
            for header in blame.lines().filter(|line| !line.starts_with('\t')) {
                let mut fields = header.split(' ');
                let (Some(commit), Some(_), Some(Ok(line))) =
                    (fields.next(), fields.next(), fields.next().map(str::parse::<usize>)) else { continue };
                if repairs.contains(commit) { lines.insert(line); }
            }
        }
    }
    // Each prior blocker's line carried into the current candidate.
    let mut moved = std::collections::BTreeMap::<&str, Vec<((usize, usize), (usize, usize))>>::new();
    for (_, issue) in &blockers {
        let file = normalized(&issue.file);
        if !is_repo_relative_pathspec(file)
            || issue.line.is_none()
            || moved.contains_key(file)
            || issue_matches_repair_artifact(issue, &previous_artifacts)
        {
            continue;
        }
        let hunks = git(repo, &["--literal-pathspecs", "diff", "-U0", "--inter-hunk-context=0", "--no-color",
            "--no-renames", "--no-ext-diff", "--no-textconv", &was, now, "--", file])?;
        moved.insert(file, hunks.lines().filter_map(hunk_sides).collect());
    }
    Ok(issues.iter_mut().map(|issue| {
        let file = normalized(&issue.file).to_owned();
        let restates = restates_blocker(prior, &blockers, issue, |was, now| match (was, now) {
            (None, None) => true,
            (Some(was), Some(now)) => match move_line(moved.get(file.as_str()).map_or(&[][..], Vec::as_slice), was as usize) {
                Moved::To(line) => line == now as usize,
                Moved::Rewritten(start, end) => (start..end).contains(&(now as usize)),
            },
            _ => false,
        });
        let serious = issue.triage.reach == FindingReach::Main
            || matches!(issue.triage.severity, FindingSeverity::Money | FindingSeverity::DataLoss)
            || issue.impact == Some(ReviewImpact::Safety);
        let touched = issue_matches_repair_artifact(issue, &current.repair_artifacts)
            || issue.line.zip(repaired.get(file.as_str())).is_some_and(|(line, lines)| lines.contains(&(line as usize)));
        restates
            || (touched && serious && issue.triage.likelihood == FindingLikelihood::CommonPath)
    }).collect())
}

/// The inclusive lines of a zero-context hunk side `start[,count]`; `None`
/// when that side has none.
fn line_range(side: &str) -> Option<(usize, usize)> {
    let (start, count) = side.split_once(',').unwrap_or((side, "1"));
    let (start, count) = (start.parse::<usize>().ok()?, count.parse::<usize>().ok()?);
    Some((start, start + count.checked_sub(1)?))
}

/// Exported declarations whose parsed extent, signature through body,
/// overlaps a changed range; text inside strings and comments declares nothing.
fn touched(parser: &mut cas_code::MultiLanguageParser, names: &regex::Regex, file: &str, source: &str,
    ranges: &[(usize, usize)]) -> Vec<String> {
    let (mut line, mut offset) = (1, 0);
    let exported: std::collections::BTreeSet<(usize, &str)> = names.captures_iter(source).filter_map(|capture| {
        let (start, name) = (capture.get(0)?.start(), capture.get(1)?.as_str());
        line += source[offset..start].matches('\n').count();
        offset = start;
        Some((line, name))
    }).collect();
    parser.parse_file(Path::new(file), source, "").map(|parsed| parsed.symbols).unwrap_or_default().into_iter()
        .filter(|symbol| exported.contains(&(symbol.line_start, symbol.name.as_str()))
            && ranges.iter().any(|&(start, end)| start <= symbol.line_end && symbol.line_start <= end))
        .map(|symbol| symbol.name).collect()
}

/// Languages whose files can call a changed symbol. Docs, plans, lockfiles,
/// release notes and hidden tool state only mention it (GH #2930).
const SOURCE_EXTENSIONS: &[&str] = &[
    "rs", "ts", "tsx", "js", "jsx", "mjs", "cjs", "py", "go", "java", "kt", "swift",
    "c", "h", "cc", "cpp", "hpp", "cs", "rb", "php", "scala", "sh", "vue", "svelte",
];
/// The consumer search is a hint inside the verifier's deadline; it must not
/// spend it (GH #2930 measured 11+ minutes across a whole tree).
const MAX_CONSUMER_SYMBOLS: usize = 128;
const CONSUMER_SEARCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

fn source_file(file: &str) -> bool {
    let path = Path::new(file);
    path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| SOURCE_EXTENSIONS.contains(&ext))
        && !path.file_name().is_some_and(|name| name.to_string_lossy().starts_with("RELEASE_NOTES"))
        && !path.components().any(|part| {
            let part = part.as_os_str().to_string_lossy();
            part.starts_with('.') || part == "docs"
        })
}

/// Unchanged source files that name a changed symbol, and whether every symbol
/// was searched within the time bound.
fn find_consumers(current: &Scope, symbols: &std::collections::BTreeSet<String>, changed: &[String]) -> Result<(Vec<String>, bool), String> {
    if symbols.is_empty() { return Ok((Vec::new(), true)); }
    let mut command = Command::new("git");
    command.arg("-C").arg(&current.repository).args(["grep", "-l", "-z", "-w", "-F"]);
    for symbol in symbols.iter().take(MAX_CONSUMER_SYMBOLS) { command.args(["-e", symbol.as_str()]); }
    command.arg(&current.head).arg("--")
        .args(SOURCE_EXTENSIONS.iter().map(|ext| format!(":(glob)**/*.{ext}")))
        .args([":(exclude,glob)**/.*", ":(exclude,glob)**/.*/**", ":(exclude,glob)**/docs/**",
            ":(exclude,glob)**/RELEASE_NOTES*"])
        .env_remove("GIT_DIR").env_remove("GIT_WORK_TREE").env_remove("GIT_INDEX_FILE").env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_LITERAL_PATHSPECS");
    let output = match crate::bounded_process::run_command(&mut command,
        crate::bounded_process::Deadline::after(CONSUMER_SEARCH_TIMEOUT), CONSUMER_SEARCH_TIMEOUT)
    {
        Ok(output) => output,
        Err(crate::bounded_process::BoundedCommandError::TimedOut) => return Ok((Vec::new(), false)),
        Err(crate::bounded_process::BoundedCommandError::Io) => return Err("consumer search could not run".into()),
    };
    if !output.status.success() && output.status.code() != Some(1) {
        return Err(format!("consumer search failed: {}", String::from_utf8_lossy(&output.stderr)));
    }
    let prefix = format!("{}:", current.head);
    let found = String::from_utf8_lossy(&output.stdout).split('\0')
        .filter_map(|line| line.strip_prefix(&prefix))
        .filter(|file| !changed.iter().any(|changed| changed == file))
        .map(str::to_owned).collect();
    Ok((found, symbols.len() <= MAX_CONSUMER_SYMBOLS))
}
