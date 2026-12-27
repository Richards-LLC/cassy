//! The one review prompt: the daemon verifier and an independent review both get it.

use super::*;

pub const APPROACH_REVIEW: &str = include_str!("approach_review.md");

pub fn prompt(core: &CasCore, task: &Task, dispatch: &VerificationDispatch) -> Result<String, String> {
    compose(core, task, dispatch, false, false)
}

/// The daemon verifier's prompt for a reviewer the daemon does not run. It
/// binds no dispatch and records nothing; the caller records the verdict. It is
/// the Claude wording, whose `coverage` that recording needs.
pub fn independent_prompt(core: &CasCore, task: &Task) -> Result<String, String> {
    compose(core, task, &unrecorded_dispatch(task, format!("{INDEPENDENT_REVIEW}{}", task.id)), true, false)
}

pub(crate) const INDEPENDENT_REVIEW: &str = "independent-";

/// Names the parked tip, delivery cycle and review context an independent
/// review reads. A rejection carries it back as `dispatch_id`, so it cannot
/// land on a later delivery.
pub(crate) fn independent_review_id(root: &Path, task: &Task) -> Result<Option<String>, String> {
    let Some(anchor) = task.deliverables.factory_branch_anchor.as_deref()
        .filter(|_| task.status == cas_types::TaskStatus::AwaitingMerge) else { return Ok(None) };
    let context = super::super::context_digest_for_tip(root, task, Some(anchor))?;
    Ok(Some(format!("{INDEPENDENT_REVIEW}{}-{anchor}-{}-{}", task.id, task.deliverables.delivery_cycle, &context[..12])))
}

/// An independent review's dispatch, which exists only in memory.
pub(crate) fn unrecorded_dispatch(task: &Task, id: String) -> VerificationDispatch {
    let now = chrono::Utc::now();
    VerificationDispatch {
        id, task_id: task.id.clone(), receipt_id: None, delivery_transaction_id: None,
        repository: None, requester_agent_id: String::new(), owner_agent_id: String::new(), owner_factory_session: None,
        owner_machine_id: None, verifier_agent_id: None, capability_id: None,
        state: cas_types::VerificationDispatchState::Pending, requested_at: now, deadline_at: now, resolved_at: None,
        recovery_action: cas_types::VerificationRecoveryAction::SupervisorRedispatchOrDirect,
    }
}

/// One review's prompt, written for the model that runs it. Codex keeps the
/// wording it does better with (cas-416f). Only the launch knows the model, and
/// a failover can change it, so every launch writes its own.
pub struct ReviewPrompt {
    core: CasCore,
    task: Task,
    dispatch: VerificationDispatch,
    standard: String,
    correction: String,
    asks_coverage: bool,
}

impl ReviewPrompt {
    pub(super) fn new(core: &CasCore, task: &Task, dispatch: &VerificationDispatch) -> Result<Self, String> {
        Ok(Self { core: core.clone(), task: task.clone(), dispatch: dispatch.clone(),
            standard: prompt(core, task, dispatch)?, correction: String::new(), asks_coverage: true })
    }

    /// Write what a `cli` reviewer reads beside its `output`.
    pub fn write_for(&mut self, cli: cas_mux::SupervisorCli, output: &Path) -> Result<PathBuf, String> {
        self.asks_coverage = cli != cas_mux::SupervisorCli::Codex;
        let text = if self.asks_coverage { self.standard.clone() } else { compose(&self.core, &self.task, &self.dispatch, false, true)? };
        let input = output.with_file_name("prompt.txt");
        std::fs::write(&input, text + &self.correction).map_err(|e| e.to_string())?;
        Ok(input)
    }

    /// Whether the prompt written last asks a rejection for `coverage`.
    pub(super) fn asks_coverage(&self) -> bool { self.asks_coverage }

    pub(super) fn correct(&mut self, correction: String) { self.correction = correction; }
}

/// [`ReviewPrompt::asks_coverage`] for an attempt whose launcher is gone. Only
/// a prompt that asks for coverage names the review areas.
#[cfg(unix)]
pub(super) fn asked_coverage(output: &Path) -> bool {
    std::fs::read_to_string(output.with_file_name("prompt.txt")).is_ok_and(|text| text.contains("review_areas"))
}

fn compose(core: &CasCore, task: &Task, dispatch: &VerificationDispatch, independent: bool, codex: bool) -> Result<String, String> {
    let store = core.open_task_store().map_err(|e| e.to_string())?;
    let parent = store.get_parent_epic(&task.id).map_err(|e| e.to_string())?;
    // An independent review binds no dispatch, so no proof is recorded for it.
    let recorded = if independent { None } else {
        crate::tools::core::task::lifecycle::report_proof::ReportProof::recorded(&core.cas_root, &dispatch.id)?
    };
    if recorded.is_none() && !independent && crate::tools::core::task::lifecycle::report_proof::is_report(task) {
        return Err(format!("{REPORT_PROOF_MISSING_CODE}: dispatch {} has no recorded report proof", dispatch.id));
    }
    // No-code close reviews bypass candidate preparation. Resolve committed
    // proof here, on the common launch path, before constructing the verifier
    // command. fetch_task checks task scope, revocation, size and SHA-256 and
    // derives this receiver's project namespace instead of a publisher path.
    let committed = crate::artifacts::proof::committed_task_artifacts(&core.cas_root, &task.id)
        .map_err(|error| error.to_string())?;
    let drift = |id: &str| format!(
        "{PROOF_DRIFT_CODE}: artifact {id} no longer matches the proof recorded on dispatch {}", dispatch.id
    );
    let mut reviewed = task.clone();
    let inventory = match recorded.as_ref() {
        Some(proof) => {
            reviewed.external_ref = proof.external_ref.clone();
            if let Some((id, _)) = proof.artifacts.iter().find(|(id, sha256)| {
                committed.iter().all(|artifact| &artifact.id != id || &artifact.sha256 != sha256)
            }) {
                return Err(drift(id));
            }
            proof.artifacts.clone()
        }
        None => committed.into_iter().map(|artifact| (artifact.id, artifact.sha256)).collect(),
    };
    let task = &reviewed;
    let mut artifacts = Vec::new();
    let mut fetched_ids = std::collections::BTreeSet::new();
    for (id, sha256) in inventory {
        let (record, path) = crate::artifacts::proof::fetch_task(&core.cas_root, &task.id, &id)
            .map_err(|error| {
                let drifted = error.downcast_ref::<crate::artifacts::ArtifactRevoked>().is_some()
                    || error.downcast_ref::<crate::artifacts::slack::PostError>().is_some_and(|download| {
                        matches!(download.code.as_str(), "artifact_checksum_mismatch" | "artifact_size_mismatch")
                    });
                if recorded.is_some() && drifted {
                    drift(&id)
                } else {
                    format!("Verifier artifact {id} unavailable: {error:#}")
                }
            })?;
        if recorded.is_some() && (record.id != id || record.sha256 != sha256) {
            return Err(drift(&id));
        }
        let frame_review_evidence = (record.name == "LEDGER.md")
            .then(|| crate::qa_batch::frame_review::for_ledger(&path));
        fetched_ids.insert(record.id.clone());
        artifacts.push(serde_json::json!({
            "task_id":record.task_id, "name":record.name, "artifact_id":record.id, "path":path, "sha256":record.sha256,
            "frame_review_evidence":frame_review_evidence,
        }));
    }
    let candidate = if independent { None } else { candidate_for_dispatch(&core.cas_root, dispatch)? };
    let mut review = if independent { super::super::review_scope::independent(core, task)? }
        else { super::super::review_scope::inputs(core, task, parent.as_ref(), dispatch)? };
    let bound_repair_artifacts = if independent {
        None
    } else {
        super::super::review_scope::recorded_repair_artifacts(&core.cas_root, &dispatch.id)?
    };
    let active_tip = candidate
        .as_ref()
        .map(|candidate| candidate.source_sha.as_str())
        .or_else(|| review["head"].as_str());
    let (repair_ids, repair_entries) = materialize_repair_artifacts_for_prompt(
        &core.cas_root,
        task,
        active_tip,
        bound_repair_artifacts.as_deref(),
        &fetched_ids,
    )?;
    for id in &repair_ids {
        if let Some(existing) = artifacts
            .iter_mut()
            .find(|entry| entry["artifact_id"].as_str() == Some(id.as_str()))
        {
            existing["repair_artifact"] = serde_json::json!(true);
        }
    }
    artifacts.extend(repair_entries);
    artifacts.extend(materialize_parent_plan_artifacts(&core.cas_root, task)?);
    let inherited = candidate.as_ref().and_then(|candidate| candidate.inherited_supervisor_call.as_ref());
    use crate::tools::core::task::lifecycle::qa_evidence_gate as evidence_gate;
    let evidence_dir = evidence_gate::task_evidence_dir(&core.cas_root, task)?;
    let (flow_evidence, flow_note) = crate::tools::core::task::repeat_review::verifier_flow_context(&core.cas_root, task, &evidence_dir, &artifacts);
    let config = core.load_config();
    let qa = config.qa();
    // qa.visual_gate=release: the release walk owns rendered evidence, so none is measured here.
    let scope = candidate.as_ref().filter(|_| qa.mode == crate::config::QaMode::Batch
        && qa.visual_gate == crate::config::QaVisualGate::Delivery).and_then(|candidate| {
        let repo = &candidate.repository;
        let head = &candidate.source_sha;
        // cas-7c9e: park's own answer. An unattributable delivery is measured whole, so nothing is hidden.
        let paths = core.delivery_own_paths(task, repo, &candidate.target_sha, head).or_else(|| {
            let (base, tip) = crate::qa_evidence::delivery_range(repo, head, &candidate.target_sha, None)?;
            crate::qa_evidence::range_paths(repo, &base, &tip)
        })?;
        Some((crate::qa_pass::owes_visual_evidence(task, &qa, &paths), candidate, paths))
    });
    let rendered_surface = scope.as_ref().map(|(rendered, ..)| *rendered);
    let (visual_evidence_present, visual_waiver, walk_owned) = match scope {
        Some((true, candidate, paths)) => {
            let (repo, head) = (&candidate.repository, &candidate.source_sha);
            let present = crate::qa_batch::production::covering_walk(&core.cas_root, repo, task,
                &candidate.proof.head_commit, &candidate.target_sha, &qa);
            let waiver = (!present)
                .then(|| crate::qa_pass::tip_visual_waiver(&core.cas_root, repo, task, &qa, &paths, head))
                .flatten()
                .map(|pass| serde_json::json!({"pass_id": pass.id, "bound_head": pass.bound_head, "summary": pass.summary}));
            // The merge after approval refuses with PRODUCTION_BATCH_QA_REQUIRED until a strict walk of
            // the exact merge candidate is recorded, so a delivery that gate scopes needs no bundle yet.
            let owned = crate::qa_batch::production::affected(&core.cas_root, repo, &candidate.target_branch,
                &candidate.target_sha, &candidate.source_sha)
                .is_ok_and(|scope| scope.iter().any(|(id, _)| *id == task.id));
            (present, waiver, owned)
        }
        _ => (false, None, false),
    };
    let supervisor_calls = core.open_verification_store().map_err(|e| e.to_string())?
        .get_for_task(&task.id).map_err(|e| e.to_string())?.into_iter()
        .filter(|call| call.dispatch_id.as_deref() == Some(dispatch.id.as_str())
            && call.status == VerificationStatus::SupervisorCall)
        .collect::<Vec<_>>();
    // The delta task input drops notes, and a verifier trusts only authenticated
    // sources, so a supervisor's ruling on a criterion would never reach it.
    let supervisor_decisions = crate::tools::core::task::supervisor_decisions(&core.cas_root, &task.id);
    // From the second round a review also judges the approach, over every earlier rejection.
    let rejected_before = crate::tools::core::task::repeat_review::rejected_before(&core.cas_root, &task.id, &dispatch.id)
        .map_err(|error| error.to_string())?;
    if independent || rejected_before {
        if let Some(proof) = &dispatch.repository { review["repository"] = serde_json::json!(proof.repository_root); }
        review["earlier_reviews"] = super::super::review_scope::earlier_reviews(core, task, &dispatch.id, &review)?.into();
    }
    let approach_review = if rejected_before { APPROACH_REVIEW } else { "" };
    let review_areas: Vec<_> = super::super::review_scope::review_areas(task).into_iter()
        .map(|(area, check)| serde_json::json!({"area":area, "check":check})).collect();
    let mut task_input = serde_json::to_value(task).map_err(|e| e.to_string())?;
    let mut parent_input = serde_json::to_value(&parent).map_err(|e| e.to_string())?;
    if review["mode"] == "delta" {
        task_input = serde_json::json!({"id":task.id, "title":task.title, "description":task.description, "acceptance_criteria":task.acceptance_criteria,
            "close_reason":task.close_reason, "deliverables":task.deliverables,
            "test_smells":crate::tools::core::task::lifecycle::close_ops::added_test_smells::park_note(&task.notes)});
        parent_input = serde_json::Value::Null;
    }
    // The measured tier, so the verifier never guesses which deliveries owe adversarial evidence.
    let verification_tier = match &candidate {
        Some(candidate) => review_paths(&candidate.repository, &candidate.source_sha, &candidate.target_sha)
            .and_then(|paths| review_tier::tier_for_tip(task, &candidate.source_sha, &paths)),
        None if independent => review["head"].as_str().zip(review["base"].as_str()).zip(review["repository"].as_str())
            .and_then(|((head, base), repository)| review_paths(Path::new(repository), head, base)
                .and_then(|paths| review_tier::tier_for_tip(task, head, &paths))),
        None => dispatch.repository.as_ref()
            .and_then(|proof| review_tier::tier_for_delivery(task, Path::new(&proof.repository_root))),
    }.map(|decision| decision.tier.number());
    let mut inputs = serde_json::json!({
        "task": task_input, "parent": parent_input, "dispatch": (!independent).then_some(dispatch), "review":review, "review_areas":review_areas,
        "verification_tier": verification_tier,
        "inherited_supervisor_call": inherited,
        "qa": {"mode": qa.mode, "evidence_gate": qa.evidence_gate, "visual_gate": qa.visual_gate, "rendered_surface": rendered_surface, "visual_evidence_present": visual_evidence_present, "visual_waiver": visual_waiver, "production_walk_owns_visual_evidence": walk_owned,
            "frame_review_evidence": crate::qa_batch::frame_review::for_task(&core.cas_root, &task.id),
            "batch_receipts": crate::qa_batch::production::task_receipts(&core.cas_root, &task.id)},
        "tests": candidate.as_ref().and_then(super::super::test_receipts::recorded),
        "supervisor_calls": supervisor_calls,
        "supervisor_decisions": supervisor_decisions,
        "flow_evidence": flow_evidence,
        "artifacts": artifacts,
    });
    if codex {
        // Its wording names no review areas; these inputs stay as it was measured with.
        inputs.as_object_mut().expect("review inputs").remove("review_areas");
        if let Some(review) = inputs["review"].as_object_mut().filter(|review| review["mode"] == "full") {
            review.remove("base");
            review.remove("head");
        }
    }
    let mut input = serde_json::to_string(&inputs).map_err(|e| e.to_string())?;
    if input.len() > 262_144 {
        let directory = core.cas_root.join("verification-runs").join(&dispatch.id);
        std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
        let path = directory.join(format!("review-input-{:x}.json", Sha256::digest(input.as_bytes())));
        write_once(&path, &inputs)?;
        input = serde_json::json!({"review_input_file": path}).to_string();
    }
    let criteria_only = config.verification().criteria_only;
    let (verifier, gate, deferral, frames) = if criteria_only {
        (include_str!("../../../../../../../../cas-cli/src/builtins/agents/task-verifier.body.md"),
         include_str!("../../../../../../../../cas-cli/src/builtins/skills/cas-qa-craft/references/verifier-evidence-gate.md"),
         "Evidence only a release can produce (measurements, journeys) is deferred to the owner the task names: record the row and that owner, with no supervisor_call. Any question beyond that policy still requires supervisor_call.",
         "")
    } else {
        (include_str!("../full_prompt/task-verifier.body.md"),
         include_str!("../full_prompt/verifier-evidence-gate.md"),
         "Other missing evidence, per_task unexercised journeys and any question beyond that policy still require supervisor_call.",
         FRAME_REVIEW)
    };
    let (verifier, gate, coverage) = if codex {
        use crate::builtins::{ReviewerText, codex_reviewer_text};
        let (verifier_text, gate_text) = if criteria_only {
            (ReviewerText::CriteriaVerifier, ReviewerText::CriteriaEvidenceGate)
        } else {
            (ReviewerText::FullVerifier, ReviewerText::FullEvidenceGate)
        };
        (codex_reviewer_text(verifier_text, verifier)?, codex_reviewer_text(gate_text, gate)?, "")
    } else {
        (verifier.to_owned(), gate.to_owned(), ", coverage (JSON-encoded object giving each review_areas name clean or findings)")
    };
    let (invocation, transport) = if independent {
        ("Independent review of one delivery. Read it at review.head in review.repository, whose checkout may be elsewhere, and diff from review.base. It is a whole-delivery review, not a repair review: report every blocker, and confirm each finding in review.earlier_reviews is resolved.",
         "You are the independent reviewer, so skip the MCP identity check and recording steps above; the supervisor records your verdict.")
    } else {
        ("Daemon-owned task-verifier invocation.",
         "Omit task_id, dispatch_id and verifier_capability: the daemon supplies the immutable dispatch identity and records your verdict through the existing sealed handoff. This daemon-owned transport replaces the MCP identity check and recording steps above; the daemon authenticates your distinct child and exact dispatch.")
    };
    let body = format!(
        "{}\n\n{}\n\n{invocation} The task and parent below include acceptance criteria, receipts and supervisor adversarial notes. Review the bound candidate using read-only filesystem commands. When review.mode=delta, review only prior_blocking_findings, the supplied diff since prior_reviewed_sha, its direct consumers, and any repair artifacts in artifacts (repair_artifact=true) named by supervisor_decisions. review.known_limits are reproduced correctness or safety findings recorded without blocking: never raise one again. Report every line in the bound candidate's coordinates. consumer_symbols and consumer_candidates are hints, not the full set: they name exported declarations whose parsed span the diff touches and added, removed or renamed module stems, and they can omit changed declarations such as Rust type aliases, ordinary TypeScript constants and private or re-exported items. From the supplied diff itself, check both sides of every renamed or removed declaration and find the callers each changed declaration affects, even when the hints omit it. Resolve the hints to actual callers and read them; candidate matches alone are not proof of a call. consumer_search_complete reports only the search for the supplied consumer_symbols: when false, that search hit its symbol or time bound, so search those names yourself; when true, it says nothing about declarations the hints omit. Do not repeat the original full review or reload task/parent history. Full review is selected when criteria or module scope changes; review.reason names why. A full review of a correction also carries prior_verdict and prior_blocking_findings: confirm each prior finding is resolved, but they are context, and the current acceptance criteria and supervisor_decisions stay authoritative. Apply this scope before the general full-file/plan-discovery instructions above. Do not edit, register, close, spawn agents, or call MCP. Return exactly one JSON object containing the arguments to verification action=add: status (approved, rejected, supervisor_call, or error), summary, confidence, files_reviewed (comma-separated), issues (JSON-encoded array){coverage}. {transport} Use qa.mode in the structured review context below. In batch mode, only the NOT EXERCISED journey walk may be assigned solely to release batch QA. Before approving, verify every other criterion and record each deferred row and its owner. In batch mode with qa.evidence_gate enabled, a delivery with qa.rendered_surface=true requires qa.visual_evidence_present (a published strict batch-walk bundle that saw this delivery's rendered surface) or an existing logged supervisor waiver for the delivery. A non-null qa.visual_waiver is that waiver for this exact tip (carried from an earlier tip when the delivery changes no rendered-surface path of its own); accept it and do not ask the supervisor again. When qa.production_walk_owns_visual_evidence is true, the merge gate for this delivery's target branch demands the strict production walk of the exact merge candidate only after approval (PRODUCTION_BATCH_QA_REQUIRED), so no bundle can exist yet: that walk is the visual evidence, a missing bundle or waiver is satisfied by the gate, do not call the supervisor about it, and state in the verdict that rendered evidence is owned by the post-approval production walk. A false or null qa.rendered_surface owes no visual evidence; never ask for screenshots or a waiver then. When qa.visual_gate is release, the release batch walk is the single visual check: missing visual evidence, walks or waivers are never a reason to call the supervisor or reject, so judge the code against the acceptance criteria. {} Test results and lane CI status are never missing evidence: worktree_merge's green-tip gate alone judges execution, so judge the code against the acceptance criteria, approve when they are met, and never call the supervisor for pending, absent or unread test receipts. Never waive rejection conditions or treat a deferred walk as PASS.\nAn inherited supervisor call is present only when inherited_supervisor_call is not null. It carries a prior answer for an unchanged delivery and must be applied only to that exact NOT EXERCISED row/question. Cite that inherited answer in your verdict; if the current question is different, make a new supervisor_call.\nTask evidence directory (LEDGER.md, logs and captures; read this exact path instead of deriving <project-key>): {}. If evidence is absent there, name this absolute path in the verdict.\n{flow_note}Review inputs:\n{}\nIf review_input_file is set, read that exact JSON file before reviewing; it contains the complete task, parent, dispatch, inherited answer and review context. Read large histories in sections as needed. The file replaces inline context, without dropping criteria or proof.\n",
        verifier,
        gate,
        deferral,
        evidence_dir.display(),
        input,
    );
    Ok(format!("{body}\nThe supervisor_calls array is this dispatch's persisted questions and answers. Apply supervisor_direct answers as scope context, then independently review and return the final verdict; an answer is not an approval.\nThe supervisor_decisions array holds the task's DECISION notes written by a live registered supervisor, oldest first, in full and delta reviews alike. A decision that revises or interprets an acceptance criterion is the authorized revision the criterion check asks for: judge the delivery against it instead of the superseded wording, and still verify the implementation independently. A decision is binding: never re-litigate it or reject for what it rules.\nThe tests object, when present, was checked before this review started. tests.passed lists the capped runner's passing receipts that count at this commit, tests.not_run names each suite nobody ran here and why, and tests.unknown says why the set could not be read. Never ask for those results again or reject because a listed suite was not run; the landing run is the first full suite.\n{frames}{}\n{approach_review}", walk_review()))
}

/// The full prompt's design/UX frame review; the criteria-only prompt leaves it to the release batch.
const FRAME_REVIEW: &str = "qa.frame_review_evidence and artifacts[].frame_review_evidence supply optional ledger-bound design/UX annotations and the union of sweep and functional-walk captures, including Frame index entries. Use available frames within this existing independent review against the resolved surface DESIGN.md, its kitchen sink when present, and UX checks on changed screens, including applicable pending, empty and confirmation states. Annotations are author declarations: assess their independence and evidence yourself. Missing, substituted or failing per-frame annotations, unavailable captures and omitted states are advisory: report their counts and findings, without requiring another review or blocking the PASS receipt solely for these coverage gaps. The existing independent review verdict still governs actual delivery defects.\n";

/// How a production browser walk (a no-code task whose ledger `build:` names a merge candidate) is judged.
/// The journey rule is the one the merge refusal and `cas qa ledger check` enforce.
fn walk_review() -> String {
    format!("Production walk review, only when the task is a production browser walk (a no-code task whose ledger `build:` names a merge candidate). Judge each journey criterion by this rule, which the merge refusal, `cas qa ledger check` and `verification action=batch_receipt` all enforce; an acceptance criterion that names only per-journey runVisualQa sweeps is met by native journey-eval captures that satisfy it, and a different origin for those captures is by design. {} \
        A walk worker cannot record its batch receipt: the supervisor records it after the worker parks, so the worker's ledger may truthfully call it pending. qa.batch_receipts lists the receipts recorded for this task now; one there meets a criterion that asks for the receipt and supersedes the ledger row. An empty list is a real gap.",
        crate::qa_batch::production::journey_evidence_rule())
}
