//! Rebind an approval to a proven equivalent delivery.
use super::*;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Authorization {
    dispatch_id: String,
    verdict_id: String,
    target: cas_types::WorkTarget,
    scope: String,
    cycle: u32,
}

#[derive(Serialize, Deserialize)]
struct Mapping {
    authorization: Authorization,
    candidate_key: String,
    #[serde(default)]
    target_catch_up: bool,
}

/// Routing through a release train is not a new feature plan. Keep individual
/// task/spec/policy semantics, excluding close prose and the routing target.
fn scope(root: &Path, task: &Task) -> Result<String, String> {
    let tasks = crate::store::open_task_store(root).map_err(|e| e.to_string())?;
    let specs = crate::store::open_spec_store(root).map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    let mut current = Some(task.clone());
    let mut seen = std::collections::HashSet::new();
    while let Some(plan) = current {
        if !seen.insert(plan.id.clone()) { return Err("cyclic carry-over plan".into()); }
        if !crate::tools::core::task::retired_trains::is_release_train(&plan) {
            let mut context = task_context(&plan);
            context.as_object_mut().unwrap().remove("work_target");
            context.as_object_mut().unwrap().remove("proof");
            hash.update(serde_json::to_vec(&context).map_err(|e| e.to_string())?);
            let mut linked = specs.get_for_task(&plan.id).map_err(|e| e.to_string())?;
            linked.sort_by(|a,b| a.id.cmp(&b.id));
            hash.update(serde_json::to_vec(&linked).map_err(|e| e.to_string())?);
        }
        current = tasks.get_parent_epic(&plan.id).map_err(|e| e.to_string())?;
    }
    let config = crate::config::Config::load(root).map_err(|e| e.to_string())?;
    hash.update(format!("{}:{:?}", config.verification_enabled(), config.qa().mode));
    Ok(format!("{:x}", hash.finalize()))
}

fn authorization_path(candidate: &Candidate, target: &cas_types::WorkTarget, scope: &str) -> Result<PathBuf,String> {
    let key = Sha256::digest(serde_json::to_vec(&(target, scope)).map_err(|e| e.to_string())?);
    Ok(candidate.directory()?.join(format!("retarget-{key:x}.json")))
}

fn verdict(root: &Path, dispatch: &VerificationDispatch) -> Result<Option<Verification>,String> {
    Ok(cas_store::get_verification_for_dispatch(root, &dispatch.id).map_err(|e| e.to_string())?
        .filter(|v| v.task_id == dispatch.task_id && v.status == VerificationStatus::Approved
            && v.verification_type == cas_types::VerificationType::Task
            && matches!(v.provenance, cas_types::VerificationProvenance::TaskVerifier | cas_types::VerificationProvenance::SupervisorDirect)))
}

impl CasCore {
    /// Called only by the authenticated, target-only proof_scope_fix path.
    /// This intent grants nothing until a clean merge and equal patch are proven.
    pub(crate) fn authorize_approved_retarget(&self, task: &Task, target: &cas_types::WorkTarget) -> Result<(),McpError> {
        let Some(dispatch) = cas_store::get_latest_verification_dispatch(&self.cas_root, &task.id).map_err(fail)? else { return Ok(()) };
        if dispatch.state != cas_types::VerificationDispatchState::Resolved { return Ok(()); }
        let Some(verdict) = verdict(&self.cas_root, &dispatch).map_err(fail)? else { return Ok(()) };
        let Some(original) = original_candidate_for_dispatch(&self.cas_root, &dispatch).map_err(fail)? else { return Ok(()) };
        let context = crate::tools::core::task::repo_context::resolve_repo_context(&self.cas_root, target).map_err(fail)?;
        if context.repo_root.canonicalize().map_err(fail)? != original.repository
            || target.target_branch == original.target_branch { return Ok(()); }
        repository_proof::verify_repository_proof(&original.proof).map_err(fail)?;
        let authorization = Authorization { dispatch_id:dispatch.id, verdict_id:verdict.id,
            target:target.clone(), scope:scope(&self.cas_root, task).map_err(fail)?, cycle:task.deliverables.delivery_cycle };
        // Write before the store correction: a failed correction leaves the old
        // WorkTarget, which cannot consume this target-specific intent.
        write_once(&authorization_path(&original, target, &authorization.scope).map_err(fail)?, &authorization).map_err(fail)
    }
}

/// Replay the first-parent tail. A matching patch alone can hide a conflict
/// resolved in favour of the target, or a merge that introduced extra edits.
fn clean_target_history(original: &Candidate, current: &Candidate) -> Result<Option<bool>, String> {
    let repo = &current.repository;
    if original.repository != *repo || original.task_id != current.task_id
        || original.source_branch != current.source_branch { return Ok(None); }
    if git(repo, &["merge-base", "--is-ancestor", &original.source_sha, &current.source_sha]).is_err() { return Ok(None); }
    let tail = git(repo, &["rev-list", "--first-parent", "--parents", &format!("{}..{}", original.source_sha, current.source_sha)])?;
    let mut expected = current.source_sha.as_str();
    let mut merged_target = false;
    for line in tail.lines() {
        let parents = line.split_whitespace().collect::<Vec<_>>();
        match parents.as_slice() {
            &[commit, source, target] if commit == expected => {
                if git(repo, &["merge-base", "--is-ancestor", target, &current.target_sha]).is_err() {
                    return Ok(None);
                }
                let Ok(tree) = git(repo, &["merge-tree", "--write-tree", source, target]) else { return Ok(None) };
                if tree.lines().next() != Some(git(repo, &["rev-parse", &format!("{commit}^{{tree}}")])?.as_str()) {
                    return Ok(None);
                }
                merged_target = true;
                expected = source;
            }
            &[commit, parent] if original.target_branch == current.target_branch && commit == expected => {
                let paths = git_bytes(repo, &["diff", "--name-only", "--no-renames", "-z", parent, commit, "--"])?;
                if paths.split(|byte| *byte == 0).filter(|path| !path.is_empty())
                    .any(|path| !crate::qa_pass::is_generated_artifact(&String::from_utf8_lossy(path)))
                {
                    return Ok(None);
                }
                expected = parent;
            }
            _ => return Ok(None),
        }
    }
    Ok((expected == original.source_sha).then_some(merged_target))
}

fn equivalent(original: &Candidate, current: &Candidate) -> Result<bool,String> {
    let repo = &current.repository;
    if clean_target_history(original, current)?.is_none()
        || regenerated_merge_tree(repo, &current.target_sha, &current.source_sha)? != current.tree
    { return Ok(false); }
    let base = git(repo, &["merge-base", &original.source_sha, &original.target_sha])?;
    if !repository_proof::delivery_paths_changed(repo, &base, &original.source_sha, &original.target_sha, &current.target_sha)?.is_empty() { return Ok(false); }
    Ok(delivered_patch_id(repo, &original.target_sha, &original.tree).ok()
        .zip(delivered_patch_id(repo, &current.target_sha, &current.tree).ok())
        .is_some_and(|(old,new)| old == new))
}

fn same_source_patch(original: &Candidate, current: &Candidate, reviewed_target: &str) -> bool {
    let repo = &current.repository;
    original.repository == *repo && original.task_id == current.task_id
        && original.source_branch == current.source_branch
        && original.target_branch == current.target_branch
        && git(repo, &["merge-base", "--is-ancestor", &original.source_sha, &current.source_sha]).is_ok()
        && git(repo, &["merge-base", "--is-ancestor", &original.target_sha, &current.target_sha]).is_ok()
        && crate::qa_pass::source_patch_id(repo, &original.source_sha, reviewed_target)
            .zip(crate::qa_pass::source_patch_id(repo, &current.source_sha, &current.target_sha))
            .is_some_and(|(reviewed, carried)| reviewed == carried)
}

/// `Some(true)` marks an inherited verdict on a same-target catch-up.
fn carries(original: &Candidate, current: &Candidate) -> Result<Option<bool>, String> {
    if original.target_branch != current.target_branch {
        return Ok(equivalent(original, current)?.then_some(false));
    }
    if !same_source_patch(original, current, &original.target_sha) { return Ok(None); }
    clean_target_history(original, current)
}

const PLAN_SCOPE_FILE: &str = "plan-scope.json";

/// The plan scope the reviewer was dispatched under. The context digest also
/// hashes the park's close text, so it differs at every park and cannot say
/// whether the plan itself moved.
pub(super) fn record_scope(root: &Path, task: &Task, candidate: &Candidate) -> Result<(),String> {
    write_once(&candidate.directory()?.join(PLAN_SCOPE_FILE), &scope(root, task)?)
}

fn read_scope(original: &Candidate) -> Option<String> {
    serde_json::from_slice(&std::fs::read(original.directory().ok()?.join(PLAN_SCOPE_FILE)).ok()?).ok()
}

/// An approved delivery re-parked on its own target needs no retarget intent:
/// the same delivery cycle and the plan scope the verifier saw are the proof.
fn may_mint(core: &CasCore, task: &Task, dispatch: &VerificationDispatch, original: &Candidate, plan: &str, tip: &str) -> Option<bool> {
    if dispatch.state != cas_types::VerificationDispatchState::Resolved || read_scope(original).as_deref() != Some(plan)
        || dispatch.receipt().ok()?.transaction().is_some()
        || task.deliverables.factory_branch_anchor.as_deref() != Some(tip) { return Some(false); }
    let conn = crate::qa_batch::release_close::read_connection(&core.cas_root).ok()?;
    Some(cycle::receipt_cycle(&conn, dispatch).ok()?? == cycle::current(&conn, task, tip).ok()??)
}

/// A running verifier owes its dispatch a verdict, unless its candidate only
/// merges the target into a tip an earlier dispatch of the same delivery cycle
/// and plan scope already approved: then a supervisor verdict loses nothing.
pub fn merges_target_only(core: &CasCore, task: &Task, running: &VerificationDispatch) -> bool {
    let proven = || -> Result<bool,String> {
        let root = &core.cas_root;
        if running.receipt()?.transaction().is_some() { return Ok(false); }
        let Some(current) = original_candidate_for_dispatch(root, running)? else { return Ok(false) };
        let conn = crate::qa_batch::release_close::read_connection(root)?;
        let Some(running_cycle) = cycle::receipt_cycle(&conn, running)? else { return Ok(false) };
        let plan = scope(root, task)?;
        let enabled = crate::config::Config::load(root).map_err(|e| e.to_string())?.verification().carry_target_catch_up;
        let verdicts = core.open_verification_store().map_err(|e| e.message.to_string())?
            .get_for_task(&task.id).map_err(|e| e.to_string())?;
        let earlier_ids: std::collections::BTreeSet<&str> = verdicts.iter()
            .filter_map(|v| v.dispatch_id.as_deref()).filter(|id| *id != running.id).collect();
        for id in earlier_ids {
            let Ok(earlier) = cas_store::get_verification_dispatch(root, id) else { continue };
            if !matches!(earlier.state, cas_types::VerificationDispatchState::Resolved | cas_types::VerificationDispatchState::Invalidated)
                || verdict(root, &earlier)?.is_none() { continue; }
            let Ok(Some(reviewed)) = original_candidate_for_dispatch(root, &earlier) else { continue };
            if cycle::receipt_cycle(&conn, &earlier)?.as_deref() == Some(running_cycle.as_str())
                && read_scope(&reviewed).as_deref() == Some(plan.as_str())
                && same_source_patch(&reviewed, &current, &reviewed.target_sha)
                && clean_target_history(&reviewed, &current)?.is_some_and(|merged| !merged || enabled)
            { return Ok(true); }
        }
        Ok(false)
    };
    proven().unwrap_or_else(|error| {
        tracing::warn!(task_id = %task.id, dispatch_id = %running.id, %error, "merge-only check failed; the running verifier keeps its dispatch");
        false
    })
}

fn read_mapping(original: &Candidate) -> Result<Option<Mapping>,String> {
    let path = original.directory()?.join("carryover.json");
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("carry mapping {}: {e}",path.display())),
    }
}

/// Preserve the original dispatch proof; consumers resolve its derived mapping.
/// No old context, source change or explicit new delivery cycle can consume it.
pub(super) fn mapped(root: &Path, dispatch: &VerificationDispatch, original: &Candidate) -> Result<Option<(Candidate, bool)>,String> {
    let Some(mapping) = read_mapping(original)? else { return Ok(None) };
    let current = cas_store::get_latest_verification_dispatch(root, &dispatch.task_id).map_err(|e| e.to_string())?;
    if current.as_ref().is_none_or(|d| d.id != dispatch.id || d.state != cas_types::VerificationDispatchState::Resolved) { return Ok(None); }
    let task = crate::store::open_task_store(root).map_err(|e| e.to_string())?.get(&dispatch.task_id).map_err(|e| e.to_string())?;
    let Some(verdict) = verdict(root, dispatch)? else { return Ok(None) };
    let auth = &mapping.authorization;
    if auth.dispatch_id != dispatch.id || auth.verdict_id != verdict.id
        || task.deliverables.work_target.as_ref() != Some(&auth.target)
        || task.deliverables.delivery_cycle != auth.cycle || scope(root,&task)? != auth.scope { return Ok(None); }
    let authorized: Authorization = serde_json::from_slice(&std::fs::read(authorization_path(original,&auth.target,&auth.scope)?).map_err(|e|e.to_string())?).map_err(|e|e.to_string())?;
    if &authorized != auth { return Err("carry mapping differs from authorized retarget".into()); }
    if mapping.candidate_key.len() != 64 || !mapping.candidate_key.bytes().all(|b|b.is_ascii_hexdigit()) { return Err("invalid carry candidate key".into()); }
    let candidate: Candidate = serde_json::from_slice(&std::fs::read(root.join("verification-candidates").join(&mapping.candidate_key).join("candidate.json")).map_err(|e|e.to_string())?).map_err(|e|e.to_string())?;
    if candidate_manifest_key(&candidate)? != mapping.candidate_key
        || candidate.cas_root != root || candidate.target_branch != auth.target.target_branch
        || task.deliverables.factory_branch_anchor.as_deref() != Some(candidate.source_sha.as_str()) { return Ok(None); }
    if candidate.proof.repository_root != original.proof.repository_root
        || proof_candidate_key(&candidate.proof)?.as_deref() != Some(mapping.candidate_key.as_str())
        || git(&candidate.repository, &["rev-parse", &format!("{}^{{tree}}", candidate.proof.head_commit)])? != candidate.tree {
        return Err("carry candidate does not match its immutable repository proof".into());
    }
    repository_proof::verify_repository_proof(&candidate.proof).map_err(|e|e.to_string())?;
    let promoted = candidate.directory()?.join("promotion.json").is_file();
    let catch_up = if promoted && !mapping.target_catch_up && original.target_branch == candidate.target_branch {
        same_source_patch(original, &candidate, &candidate.target_sha).then_some(false)
    } else {
        carries(original, &candidate)?
    };
    let Some(target_catch_up) = catch_up else { return Ok(None) };
    if target_catch_up && !promoted
        && !crate::config::Config::load(root).map_err(|e| e.to_string())?.verification().carry_target_catch_up
    { return Ok(None); }
    Ok(Some((candidate, target_catch_up)))
}

pub(super) fn reuse(
    core: &CasCore,
    task: &Task,
    repo: &Path,
    source: &str,
    target: &str,
    digest: &str,
    dispatch: Option<&VerificationDispatch>,
    target_refresh: &mut Option<TargetRefresh>,
) -> Result<Option<Approval>, McpError> {
    let Some(dispatch) = dispatch else { return Ok(None) };
    if !matches!(dispatch.state, cas_types::VerificationDispatchState::Resolved | cas_types::VerificationDispatchState::Invalidated) { return Ok(None); }
    let Some(verdict) = verdict(&core.cas_root,dispatch).map_err(fail)? else { return Ok(None) };
    let Some(original) = original_candidate_for_dispatch(&core.cas_root,dispatch).map_err(fail)? else { return Ok(None) };
    let Some(work_target) = task.deliverables.work_target.as_ref().filter(|t|t.target_branch == target) else { return Ok(None) };
    let same_target = original.target_branch == target;
    let semantic_scope = scope(&core.cas_root,task).map_err(fail)?;
    let path = authorization_path(&original,work_target,&semantic_scope).map_err(fail)?;
    let (auth, minted): (Authorization, bool) = match std::fs::read(&path) {
        Ok(bytes) => (serde_json::from_slice(&bytes).map_err(fail)?, false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && same_target => {
            // An unchanged tip is the ordinary re-park, kept by the approval it already holds.
            let Ok(tip) = git(repo,&["rev-parse",source]) else { return Ok(None) };
            if tip == original.source_sha || !may_mint(core,task,dispatch,&original,&semantic_scope,&tip).unwrap_or(false) { return Ok(None); }
            (Authorization { dispatch_id:dispatch.id.clone(), verdict_id:verdict.id.clone(), target:work_target.clone(),
                scope:semantic_scope.clone(), cycle:task.deliverables.delivery_cycle }, true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(fail(e)),
    };
    if auth.dispatch_id != dispatch.id || auth.verdict_id != verdict.id || auth.target != *work_target
        || auth.scope != semantic_scope || auth.cycle != task.deliverables.delivery_cycle { return Ok(None); }
    let source_sha = git(repo,&["rev-parse",source]).map_err(fail)?;
    if same_target && source_sha == original.source_sha { return Ok(None); }
    if same_target {
        ensure_target_refreshed(target_refresh, repo, target, task.delivery_mode)?;
    }
    if target_refresh.as_ref().and_then(TargetRefresh::fetch_error).is_some() {
        return Ok(None);
    }
    let target_sha = review_target_for_mode(repo, target, task.delivery_mode).map_err(fail)?;
    let mut preview = original.clone();
    preview.source_branch = source.into();
    preview.source_sha = source_sha;
    preview.target_sha = target_sha;
    preview.target_branch = target.into();
    if !same_target {
        preview.tree = regenerated_merge_tree(repo,&preview.target_sha,&preview.source_sha).map_err(fail)?;
    }
    let Some(target_catch_up) = carries(&original, &preview).map_err(fail)? else { return Ok(None) };
    if target_catch_up
        && !crate::config::Config::load(&core.cas_root).map_err(fail)?.verification().carry_target_catch_up
    { return Ok(None); }
    let candidate = core.build_verification_candidate(task,repo,source,target,digest.into(),None)?;
    candidate.validate(&core.cas_root,task).map_err(fail)?;
    if candidate.source_sha != preview.source_sha || candidate.target_sha != preview.target_sha {
        return Ok(None);
    }
    let current = core.open_task_store()?.get(&task.id).map_err(fail)?;
    if current.deliverables.factory_branch_anchor.as_deref() != Some(candidate.source_sha.as_str())
        || current.deliverables.work_target.as_ref() != Some(&auth.target)
        || current.deliverables.delivery_cycle != auth.cycle || scope(&core.cas_root,&current).map_err(fail)? != auth.scope { return Err(fail("retarget carry raced a task change")); }
    if minted { write_once(&path,&auth).map_err(fail)?; }
    let mapping = Mapping { authorization:auth, candidate_key:candidate_manifest_key(&candidate).map_err(fail)?, target_catch_up };
    cas_runtime::fs_stamp::atomic_write(&original.directory().map_err(fail)?.join("carryover.json"), &serde_json::to_string(&mapping).map_err(fail)?).map_err(fail)?;
    cas_store::carry_forward_approved_verification(&core.cas_root,&current,&dispatch.id,&verdict.id).map_err(fail)?;
    let mut carried = current.clone();
    carried.deliverables.premerge_approval = Some(cas_types::PortablePremergeApproval {
        verdict_id:verdict.id.clone(), dispatch_id:dispatch.id.clone(), approved_anchor:candidate.source_sha.clone(), delivery_cycle:carried.deliverables.delivery_cycle,
    });
    core.open_task_store()?.update_if_current(&carried,&current).map_err(fail)?;
    if target_catch_up {
        crate::quality_ledger::inherited_verdict(&core.cas_root, &task.id, &verdict.id, &candidate.proof.head_commit);
    }
    Ok(Some(Approval { candidate, dispatch_id:dispatch.id.clone(), verdict_id:verdict.id, target_advance:TargetAdvancePolicy::RequireDisjoint, target_catch_up }))
}

/// Release/close consumes the same mapping, with a positively checked landing.
pub(super) fn published(root:&Path, task:&Task, anchor:&str, published:&str) -> Result<Option<String>,String> {
    let Some(dispatch)=cas_store::get_latest_verification_dispatch(root,&task.id).map_err(|e|e.to_string())? else { return Ok(None) };
    let Some(original)=original_candidate_for_dispatch(root,&dispatch)? else { return Ok(None) };
    let Some((candidate, target_catch_up))=mapped(root,&dispatch,&original)? else { return Ok(None) };
    if candidate.source_sha != anchor { return Ok(None); }
    let Some(verdict)=verdict(root,&dispatch)? else { return Ok(None) };
    let approval=Approval {candidate,dispatch_id:dispatch.id,verdict_id:verdict.id.clone(),target_advance:TargetAdvancePolicy::ExistingProof,target_catch_up};
    if approval.promotion()?.is_some_and(|record|git(&approval.candidate.repository,&["merge-base","--is-ancestor",&record.landed_sha,published]).is_ok()) { return Ok(Some(verdict.id)); }
    Ok(None)
}
