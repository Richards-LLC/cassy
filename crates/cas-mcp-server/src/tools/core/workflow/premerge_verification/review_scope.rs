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
    let files = git(&repository, &["diff", "--name-only", &base, &head, "--"])?
        .lines().map(str::to_owned).collect();
    Ok(Some(Scope { repository, head, base, files, criteria: task.acceptance_criteria.clone(),
        parent_criteria: parent.map(|parent| parent.acceptance_criteria.clone()) }))
}

pub(super) fn inputs(core: &CasCore, task: &Task, parent: Option<&Task>, dispatch: &VerificationDispatch) -> Result<serde_json::Value, String> {
    let full = |reason: &str| serde_json::json!({"mode":"full", "reason":reason});
    let Some(current) = capture(core, task, parent, dispatch)? else { return Ok(full("no_source_boundary")); };
    let scope_path = path(&core.cas_root, &dispatch.id);
    std::fs::create_dir_all(scope_path.parent().unwrap()).map_err(|e| e.to_string())?;
    write_once(&scope_path, &current)?;
    let mut history = core.open_verification_store().map_err(|e| e.to_string())?
        .get_for_task(&task.id).map_err(|e| e.to_string())?;
    history.sort_by_key(|verdict| std::cmp::Reverse(verdict.created_at));
    if !task.notes.contains(cas_store::REQUEST_CHANGES_AUDIT_PREFIX) { return Ok(full("first_review")); }
    let Some(prior) = history.iter().find(|verdict| matches!(verdict.status, VerificationStatus::Approved | VerificationStatus::Rejected)
        && verdict.dispatch_id.as_deref() != Some(&dispatch.id)) else { return Ok(full("first_review")); };
    let Some(prior_dispatch) = prior.dispatch_id.as_deref() else { return Ok(full("legacy_review")); };
    if let Some(candidate) = original_candidate_for_dispatch(&core.cas_root, dispatch)? {
        let prior = cas_store::get_verification_dispatch(&core.cas_root, prior_dispatch)
            .map_err(|error| error.to_string())?;
        if let Some(previous) = original_candidate_for_dispatch(&core.cas_root, &prior)?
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
    let changed = git(&current.repository, &["diff", "--name-only", &previous.head, &current.head, "--"])?;
    let modules: Vec<_> = previous.files.iter().filter_map(|file| Path::new(file).parent()).collect();
    if changed.lines().any(|file| !previous.files.iter().any(|prior| prior == file)
        && !modules.iter().any(|module| !module.as_os_str().is_empty() && Path::new(file).starts_with(module)))
    {
        return Ok(full("modules_changed"));
    }
    let diff = git(&current.repository, &["diff", "--no-ext-diff", "--no-textconv", &previous.head, &current.head, "--"])?;
    let names = regex::Regex::new(r"(?:pub(?:\([^)]*\))?\s+(?:async\s+)?(?:fn|struct|enum|trait|type)|export\s+(?:async\s+)?(?:function|class|interface|type|const))\s+([A-Za-z_][A-Za-z0-9_]*)").map_err(|e| e.to_string())?;
    let mut symbols = std::collections::BTreeSet::new();
    for file in changed.lines() {
        if let Some(stem) = Path::new(file).file_stem().and_then(|s| s.to_str())
            && !matches!(stem, "mod" | "lib" | "index") { symbols.insert(stem.to_owned()); }
        if let Ok(source) = git(&current.repository, &["show", &format!("{}:{file}", current.head)]) {
            symbols.extend(names.captures_iter(&source).map(|capture| capture[1].to_owned()));
        }
    }
    let mut args = vec!["grep", "-l", "-w", "-F"];
    for symbol in &symbols { args.extend(["-e", symbol.as_str()]); }
    let consumers = if symbols.is_empty() { Vec::new() } else {
        args.extend([current.head.as_str(), "--"]);
        let output = Command::new("git").arg("-C").arg(&current.repository).args(&args)
            .env_remove("GIT_DIR").env_remove("GIT_WORK_TREE").env_remove("GIT_INDEX_FILE").env_remove("GIT_COMMON_DIR")
            .output().map_err(|e| e.to_string())?;
        if !output.status.success() && output.status.code() != Some(1) {
            return Err(format!("consumer search failed: {}", String::from_utf8_lossy(&output.stderr)));
        }
        String::from_utf8_lossy(&output.stdout).lines()
            .filter_map(|line| line.strip_prefix(&format!("{}:", current.head)))
            .filter(|file| !changed.lines().any(|changed| changed == *file))
            .map(str::to_owned).collect::<Vec<_>>()
    };
    Ok(serde_json::json!({
        "mode":"delta", "prior_reviewed_sha":previous.head, "head":current.head,
        "prior_blocking_findings":prior.issues.iter().filter(|issue| prior.is_blocking_issue(issue)).collect::<Vec<_>>(),
        "prior_verdict":prior.summary, "diff":diff, "consumer_candidates":consumers,
        "consumer_symbols":symbols,
    }))
}
