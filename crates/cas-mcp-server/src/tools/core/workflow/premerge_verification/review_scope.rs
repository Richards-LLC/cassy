use super::*;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Scope {
    repository: PathBuf,
    head: String,
    base: String,
    files: Vec<String>,
    criteria: String,
    parent_criteria: Option<String>,
}

fn path(root: &Path, dispatch: &str) -> PathBuf {
    root.join("verification-scopes").join(format!("{dispatch}.json"))
}

fn capture(core: &CasCore, task: &Task, parent: Option<&Task>, dispatch: &VerificationDispatch) -> Result<Option<Scope>, String> {
    let (repository, head, base) = if let Some(candidate) = candidate_for_dispatch(&core.cas_root, dispatch)? {
        let base = git(&candidate.repository, &["merge-base", &candidate.target_sha, &candidate.source_sha])?;
        (candidate.repository, candidate.source_sha, base)
    } else if let (Some(proof), Some(start)) = (&dispatch.repository, &task.deliverables.factory_branch_start) {
        (PathBuf::from(&proof.repository_root), proof.head_commit.clone(), start.base_sha.clone())
    } else {
        return Ok(None);
    };
    // A path that is not UTF-8 cannot round-trip as a pathspec; that
    // delivery keeps full reviews.
    let Some(files) = changed_paths(&repository, &base, &head)?.into_iter().collect::<Option<Vec<_>>>() else {
        return Ok(None);
    };
    Ok(Some(Scope { repository, head, base, files, criteria: task.acceptance_criteria.clone(),
        parent_criteria: parent.map(|parent| parent.acceptance_criteria.clone()) }))
}

/// Paths changed between two commits, read NUL-delimited so Git never quotes
/// them, and unpaired so a rename names both its source and destination
/// (GH #2930). `None` marks a path that is not UTF-8.
fn changed_paths(repository: &Path, from: &str, to: &str) -> Result<Vec<Option<String>>, String> {
    Ok(git_bytes(repository, &["diff", "--name-only", "-z", "--no-renames", from, to, "--"])?
        .split(|byte| *byte == 0).filter(|path| !path.is_empty())
        .map(|path| String::from_utf8(path.to_vec()).ok()).collect())
}

pub fn inputs(core: &CasCore, task: &Task, parent: Option<&Task>, dispatch: &VerificationDispatch) -> Result<serde_json::Value, String> {
    let current = capture(core, task, parent, dispatch)?;
    if let Some(current) = &current {
        let scope_path = path(&core.cas_root, &dispatch.id);
        std::fs::create_dir_all(scope_path.parent().unwrap()).map_err(|e| e.to_string())?;
        write_once(&scope_path, current)?;
    }
    let history = reviewed_history(core, task, &dispatch.id)?;
    let prior = history.first().filter(|_| task.notes.contains(cas_store::REQUEST_CHANGES_AUDIT_PREFIX));
    let blocking = prior.map(|prior| prior.issues.iter().filter(|issue| prior.is_blocking_issue(issue)).collect::<Vec<_>>())
        .unwrap_or_default();
    let known_limits = known_limits(&history);
    let full = |reason: &str| match prior {
        Some(prior) => serde_json::json!({"mode":"full", "reason":reason,
            "prior_verdict":prior.summary, "prior_blocking_findings":blocking, "known_limits":known_limits}),
        None => serde_json::json!({"mode":"full", "reason":reason}),
    };
    let Some(current) = current else { return Ok(full("no_source_boundary")); };
    let Some(prior) = prior else { return Ok(full("first_review")); };
    let Some(prior_dispatch) = prior.dispatch_id.as_deref() else { return Ok(full("legacy_review")); };
    if let Some(candidate) = original_candidate_for_dispatch(&core.cas_root, dispatch)? {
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
    let previous: Scope = match std::fs::read(path(&core.cas_root, prior_dispatch)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string())?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(full("legacy_review")),
        Err(error) => return Err(error.to_string()),
    };
    if previous.criteria != current.criteria || previous.parent_criteria != current.parent_criteria {
        return Ok(full("criteria_changed"));
    }
    if git(&current.repository, &["merge-base", "--is-ancestor", &previous.head, &current.head]).is_err() {
        return Ok(full("source_scope_changed"));
    }
    // GH #2930: a disjoint target advance merged into the branch puts target
    // files in previous.head..current.head. The delta is only the paths the
    // delivery itself changed in either round; owned paths are all UTF-8.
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
        "mode":"delta", "prior_reviewed_sha":previous.head, "head":current.head,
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

/// cas-aa157: recorded correctness or safety findings that do not block (a
/// narrow tail, theoretical, or outside a repair). The next review sees them
/// so it does not raise them again.
fn known_limits(history: &[Verification]) -> Vec<&VerificationIssue> {
    let mut seen = std::collections::BTreeSet::new();
    history.iter().flat_map(|verdict| verdict.issues.iter()
        .filter(move |issue| issue.impact.is_some_and(cas_types::ReviewImpact::blocks) && !verdict.is_blocking_issue(issue)))
        .filter(|issue| seen.insert((issue.file_label(), issue.category.as_str(), issue.problem.as_str())))
        .collect()
}

/// cas-aa157: on a repair review, whether each finding may block. A finding
/// may block when it sits in code changed since the prior reviewed head
/// (three lines of slack), restates an unresolved prior blocker (same file and
/// category, with the same problem text or within three lines of it), or
/// carries `triage.regression` evidence. Every other finding is
/// a known limit. A first review, or one without both reviewed heads, keeps
/// every finding.
pub fn repair_may_block(core: &CasCore, task: &Task, dispatch: &VerificationDispatch, issues: &[VerificationIssue])
    -> Result<Vec<bool>, String>
{
    let all = Ok(vec![true; issues.len()]);
    if !task.notes.contains(cas_store::REQUEST_CHANGES_AUDIT_PREFIX) { return all; }
    let history = reviewed_history(core, task, &dispatch.id)?;
    let Some(prior) = history.first() else { return all; };
    let Some(prior_dispatch) = prior.dispatch_id.as_deref() else { return all; };
    let previous: Scope = match std::fs::read(path(&core.cas_root, prior_dispatch)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string())?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return all,
        Err(error) => return Err(error.to_string()),
    };
    let Some(current) = capture(core, task, None, dispatch)? else { return all; };
    let owned: std::collections::BTreeSet<&str> =
        previous.files.iter().chain(&current.files).map(String::as_str).collect();
    let mut changed = std::collections::BTreeMap::<String, Vec<(usize, usize)>>::new();
    for file in changed_paths(&current.repository, &previous.head, &current.head)?.into_iter().flatten()
        .filter(|file| owned.contains(file.as_str()))
    {
        let hunks = git(&current.repository, &["--literal-pathspecs", "diff", "-U0", "--no-color", "--no-renames",
            "--no-ext-diff", "--no-textconv", previous.head.as_str(), current.head.as_str(), "--", file.as_str()])?;
        let ranges = hunks.lines().filter_map(|line| line.strip_prefix("@@ -"))
            .filter_map(|header| header.split(' ').nth(1)?.strip_prefix('+'))
            .filter_map(|side| line_range(side).or_else(|| Some((side.split(',').next()?.parse().ok()?, 0))))
            .map(|(start, end)| (start.saturating_sub(3), end.max(start) + 3));
        changed.entry(file).or_default().extend(ranges);
    }
    Ok(issues.iter().map(|issue| {
        let file = issue.file.trim().trim_start_matches("./");
        issue.triage.is_regression()
            || prior.issues.iter().any(|earlier| prior.is_blocking_issue(earlier)
                && earlier.file_label() == issue.file_label() && earlier.category == issue.category
                && (earlier.problem.trim() == issue.problem.trim()
                    || earlier.line.zip(issue.line).is_some_and(|(was, now)| was.abs_diff(now) <= 3)))
            || changed.get(file).is_some_and(|ranges| issue.line.is_none_or(|line| {
                ranges.iter().any(|&(start, end)| (start..=end).contains(&(line as usize)))
            }))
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
