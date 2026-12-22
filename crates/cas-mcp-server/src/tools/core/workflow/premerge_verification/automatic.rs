//! Daemon-owned transport for the existing task verifier. Only the final
//! verdict arguments cross the harness boundary; authority stays server-side.
use super::*;
use std::process::Stdio;

use crate::accounts::FinalRootCleanupHooks as _;
use crate::config::LlmRoleConfig;
use crate::tools::core::workflow_bindings::run_harness;

use super::super::verification_tools::INVALID_VERIFICATION_ISSUES;

mod rejection;

pub const OWNER_KEY: &str = cas_store::AUTOMATIC_PREMERGE_OWNER_KEY;
const PROOF_DRIFT_CODE: &str = "verifier_dispatch_proof_drift";
const REPORT_PROOF_MISSING_CODE: &str = "verifier_dispatch_report_proof_missing";
const CORRECTION_ECHO_CHARS: usize = 32 * 1024;

pub fn owns(root: &Path, dispatch: &VerificationDispatch) -> bool {
    dispatch.verifier_agent_id.as_deref().is_some_and(|id| {
        crate::store::open_agent_store(root)
            .ok()
            .and_then(|store| store.get(id).ok())
            .is_some_and(|agent| agent.metadata.get(OWNER_KEY) == Some(&dispatch.id))
    })
}

pub fn prompt(core: &CasCore, task: &Task, dispatch: &VerificationDispatch) -> Result<String, String> {
    let store = core.open_task_store().map_err(|e| e.to_string())?;
    let parent = store.get_parent_epic(&task.id).map_err(|e| e.to_string())?;
    let recorded = crate::tools::core::task::lifecycle::report_proof::ReportProof::recorded(&core.cas_root, &dispatch.id)?;
    if recorded.is_none() && crate::tools::core::task::lifecycle::report_proof::is_report(task) {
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
        artifacts.push(serde_json::json!({
            "task_id":record.task_id, "name":record.name, "artifact_id":record.id, "path":path, "sha256":record.sha256,
            "frame_review_evidence":frame_review_evidence,
        }));
    }
    artifacts.extend(materialize_parent_plan_artifacts(&core.cas_root, task)?);
    let candidate = candidate_for_dispatch(&core.cas_root, dispatch)?;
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
        let impact = store.get_execution_state(&task.id).ok().flatten();
        let parked_base = impact.as_ref().map(|state| &state["qa_impact"])
            .filter(|impact| impact["head_sha"].as_str() == Some(head.as_str()))
            .and_then(|impact| impact["base_sha"].as_str());
        let (base, tip) = if let Some(base) = parked_base {
            (base.to_owned(), head.clone())
        } else {
            crate::qa_evidence::delivery_range(repo, head, &candidate.target_sha, None)?
        };
        let paths = crate::qa_evidence::range_paths(repo, &base, &tip)?;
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
    let review = super::review_scope::inputs(core, task, parent.as_ref(), dispatch)?;
    let mut task_input = serde_json::to_value(task).map_err(|e| e.to_string())?;
    let mut parent_input = serde_json::to_value(&parent).map_err(|e| e.to_string())?;
    if review["mode"] == "delta" {
        task_input = serde_json::json!({"id":task.id, "title":task.title, "acceptance_criteria":task.acceptance_criteria,
            "close_reason":task.close_reason, "deliverables":task.deliverables});
        parent_input = serde_json::Value::Null;
    }
    // The measured tier, so the verifier never guesses which deliveries owe adversarial evidence.
    let verification_tier = match &candidate {
        Some(candidate) => review_paths(&candidate.repository, &candidate.source_sha, &candidate.target_sha)
            .and_then(|paths| review_tier::tier_for_tip(task, &candidate.source_sha, &paths)),
        None => dispatch.repository.as_ref()
            .and_then(|proof| review_tier::tier_for_delivery(task, Path::new(&proof.repository_root))),
    }.map(|decision| decision.tier.number());
    let inputs = serde_json::json!({
        "task": task_input, "parent": parent_input, "dispatch": dispatch, "review":review,
        "verification_tier": verification_tier,
        "inherited_supervisor_call": inherited,
        "qa": {"mode": qa.mode, "evidence_gate": qa.evidence_gate, "visual_gate": qa.visual_gate, "rendered_surface": rendered_surface, "visual_evidence_present": visual_evidence_present, "visual_waiver": visual_waiver, "production_walk_owns_visual_evidence": walk_owned,
            "frame_review_evidence": crate::qa_batch::frame_review::for_task(&core.cas_root, &task.id),
            "batch_receipts": crate::qa_batch::production::task_receipts(&core.cas_root, &task.id)},
        "supervisor_calls": supervisor_calls,
        "supervisor_decisions": supervisor_decisions,
        "flow_evidence": flow_evidence,
        "artifacts": artifacts,
    });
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
        (include_str!("../../../../../../../cas-cli/src/builtins/agents/task-verifier.body.md"),
         include_str!("../../../../../../../cas-cli/src/builtins/skills/cas-qa-craft/references/verifier-evidence-gate.md"),
         "Evidence only a release can produce (measurements, journeys) is deferred to the owner the task names: record the row and that owner, with no supervisor_call. Any question beyond that policy still requires supervisor_call.",
         "")
    } else {
        (include_str!("full_prompt/task-verifier.body.md"),
         include_str!("full_prompt/verifier-evidence-gate.md"),
         "Other missing evidence, per_task unexercised journeys and any question beyond that policy still require supervisor_call.",
         FRAME_REVIEW)
    };
    let body = format!(
        "{}\n\n{}\n\nDaemon-owned task-verifier invocation. The task and parent below include acceptance criteria, receipts and supervisor adversarial notes. Review the bound candidate using read-only filesystem commands. When review.mode=delta, review only prior_blocking_findings, the supplied diff since prior_reviewed_sha, and its direct consumers. review.known_limits are reproduced correctness or safety findings recorded without blocking: never raise one again. Report every line in the bound candidate's coordinates. consumer_symbols and consumer_candidates are hints, not the full set: they name exported declarations whose parsed span the diff touches and added, removed or renamed module stems, and they can omit changed declarations such as Rust type aliases, ordinary TypeScript constants and private or re-exported items. From the supplied diff itself, check both sides of every renamed or removed declaration and find the callers each changed declaration affects, even when the hints omit it. Resolve the hints to actual callers and read them; candidate matches alone are not proof of a call. consumer_search_complete reports only the search for the supplied consumer_symbols: when false, that search hit its symbol or time bound, so search those names yourself; when true, it says nothing about declarations the hints omit. Do not repeat the original full review or reload task/parent history. Full review is selected when criteria or module scope changes; review.reason names why. A full review of a correction also carries prior_verdict and prior_blocking_findings: confirm each prior finding is resolved, but they are context, and the current acceptance criteria and supervisor_decisions stay authoritative. Apply this scope before the general full-file/plan-discovery instructions above. Do not edit, register, close, spawn agents, or call MCP. Return exactly one JSON object containing the arguments to verification action=add: status (approved, rejected, supervisor_call, or error), summary, confidence, files_reviewed (comma-separated), issues (JSON-encoded array). Omit task_id, dispatch_id and verifier_capability: the daemon supplies the immutable dispatch identity and records your verdict through the existing sealed handoff. This daemon-owned transport replaces the MCP identity check and recording steps above; the daemon authenticates your distinct child and exact dispatch. Use qa.mode in the structured review context below. In batch mode, only the NOT EXERCISED journey walk may be assigned solely to release batch QA. Before approving, verify every other criterion and record each deferred row and its owner. In batch mode with qa.evidence_gate enabled, a delivery with qa.rendered_surface=true requires qa.visual_evidence_present (a published strict batch-walk bundle that saw this delivery's rendered surface) or an existing logged supervisor waiver for the delivery. A non-null qa.visual_waiver is that waiver for this exact tip (carried from an earlier tip when the delivery changes no rendered-surface path of its own); accept it and do not ask the supervisor again. When qa.production_walk_owns_visual_evidence is true, the merge gate for this delivery's target branch demands the strict production walk of the exact merge candidate only after approval (PRODUCTION_BATCH_QA_REQUIRED), so no bundle can exist yet: that walk is the visual evidence, a missing bundle or waiver is satisfied by the gate, do not call the supervisor about it, and state in the verdict that rendered evidence is owned by the post-approval production walk. A false or null qa.rendered_surface owes no visual evidence; never ask for screenshots or a waiver then. When qa.visual_gate is release, the release batch walk is the single visual check: missing visual evidence, walks or waivers are never a reason to call the supervisor or reject, so judge the code against the acceptance criteria. {} Test results and lane CI status are never missing evidence: worktree_merge's green-tip gate alone judges execution, so judge the code against the acceptance criteria, approve when they are met, and never call the supervisor for pending, absent or unread test receipts. Never waive rejection conditions or treat a deferred walk as PASS.\nAn inherited supervisor call is present only when inherited_supervisor_call is not null. It carries a prior answer for an unchanged delivery and must be applied only to that exact NOT EXERCISED row/question. Cite that inherited answer in your verdict; if the current question is different, make a new supervisor_call.\nTask evidence directory (LEDGER.md, logs and captures; read this exact path instead of deriving <project-key>): {}. If evidence is absent there, name this absolute path in the verdict.\n{flow_note}Review inputs:\n{}\nIf review_input_file is set, read that exact JSON file before reviewing; it contains the complete task, parent, dispatch, inherited answer and review context. Read large histories in sections as needed. The file replaces inline context, without dropping criteria or proof.\n",
        verifier,
        gate,
        deferral,
        evidence_dir.display(),
        input,
    );
    Ok(format!("{body}\nThe supervisor_calls array is this dispatch's persisted questions and answers. Apply supervisor_direct answers as scope context, then independently review and return the final verdict; an answer is not an approval.\nThe supervisor_decisions array holds the task's DECISION notes written by a live registered supervisor, oldest first, in full and delta reviews alike. A decision that revises or interprets an acceptance criterion is the authorized revision the criterion check asks for: judge the delivery against it instead of the superseded wording, and still verify the implementation independently. A decision is binding: never re-litigate it or reject for what it rules.\n{frames}{}\n", walk_review()))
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

/// The account spawn_workers would launch among `accounts` (cas-c386). With
/// no eligible home, refuse with each home's state rather than blame the
/// default home.
fn launch_account(
    provider: crate::accounts::Provider,
    root: &Path,
    accounts: &[crate::account_registry::Account],
) -> Result<crate::account_registry::Account, (String, bool)> {
    let policy = crate::account_selection::load_policy(Some(root));
    let now = chrono::Utc::now();
    let selection = crate::account_selection::launch_choice(accounts, provider, now, &policy);
    if let Some(choice) = selection.recommended {
        return Ok(choice.account.clone());
    }
    let homes = selection
        .excluded
        .iter()
        .map(|(account, why)| {
            let alias = account.folder.file_name().unwrap_or_default().to_string_lossy();
            format!("{alias}: {why}")
        })
        .collect::<Vec<_>>()
        .join("; ");
    Err((format!(
        "no eligible {} account ({})",
        provider.name(),
        if homes.is_empty() { "no accounts found" } else { &homes }
    ), !selection.exhausted.is_empty()))
}

type LaunchEnvironment = crate::accounts::LaunchEnvironment;

enum LaunchTarget {
    Account(crate::account_registry::Account),
    Agy,
    Gateway(cas_mux::SupervisorCli),
}

impl LaunchTarget {
    fn key(&self) -> LaunchKey {
        match self {
            Self::Account(account) => LaunchKey::Account(account.folder.clone()),
            Self::Agy => LaunchKey::Agy,
            Self::Gateway(cli) => LaunchKey::Gateway(*cli),
        }
    }

    fn label(&self) -> String {
        match self {
            Self::Account(account) => format!("{} account {}", account.provider.name(), account.name),
            Self::Agy => "Antigravity (agy)".to_string(),
            Self::Gateway(cli) => format!("{cli:?} (gateway)"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum LaunchKey {
    Account(PathBuf),
    Agy,
    Gateway(cas_mux::SupervisorCli),
}

/// A verifier launch: the target account or harness, the model when it is not
/// the recipe's, and the notice naming any fallback.
struct Launch {
    cli: cas_mux::SupervisorCli,
    target: LaunchTarget,
    environment: LaunchEnvironment,
    model: Option<String>,
    notice: Option<String>,
}

pub fn codex_verifier_model(
    reviewer: &LlmRoleConfig,
    account: &crate::account_registry::Account,
    installed: &dyn Fn() -> Option<String>,
) -> Result<(String, Option<String>), String> {
    use crate::factory_auth_health::{CodexModelSupport, codex_account_model_support, codex_model_for_account};
    let recipe = verifier_recipe(reviewer, cas_mux::SupervisorCli::Codex)?;
    let now = chrono::Utc::now();
    if !matches!(codex_account_model_support(&account.folder, &recipe.model, now, installed), CodexModelSupport::Unsupported { .. }) {
        return Ok((recipe.model.clone(), None));
    }
    if reviewer.model.as_ref() == Some(&recipe.model) {
        return Err(format!("codex account {} does not list {}, set by llm.reviewer.model", account.name, recipe.model));
    }
    // A catalogue without the verifier's model runs the stock Codex spawn's
    // catalogue-safe chain: the stock model, then its registry fallbacks.
    let stock = cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Codex);
    let model = codex_model_for_account(&account.folder, stock, now, installed).ok_or_else(|| format!(
        "codex account {} lists neither {}, {stock} nor their registry fallbacks", account.name, recipe.model,
    ))?;
    Ok((model, Some(recipe.model.clone())))
}

enum LaunchFailure {
    Accounts { detail: String, exhausted: bool },
    Environment(String),
}

/// Static tie-break / direct-fallback verifier order (operator decisions
/// #597615 and #4336700): prefer the delivery's own provider when live Home
/// Gateway quota headroom is off or unreachable.
pub fn verifier_order(delivery: cas_mux::SupervisorCli) -> [cas_mux::SupervisorCli; 3] {
    use cas_mux::SupervisorCli::{Agy, Claude, Codex};
    match delivery {
        Agy => [Agy, Claude, Codex],
        Codex => [Codex, Claude, Agy],
        _ => [Claude, Codex, Agy],
    }
}

/// Order daemon pre-merge verifier backends by live Home Gateway quota
/// headroom (skipping providers at/above threshold or in hub cooldown), using
/// [`verifier_order`] as the deterministic tie-breaker and fallback when live
/// gateway quota is off or unreachable.
pub fn quota_aware_verifier_order(
    reviewer: &LlmRoleConfig,
    delivery: cas_mux::SupervisorCli,
    quota: Option<&crate::provider_quota::ProviderQuotaSnapshot>,
    now: chrono::DateTime<chrono::Utc>,
) -> (Vec<cas_mux::SupervisorCli>, Vec<(cas_mux::SupervisorCli, String)>) {
    let base = verifier_order(delivery);
    let Some(quota) = quota.filter(|quota| quota.is_ok()) else {
        return (base.to_vec(), Vec::new());
    };
    let models: Vec<(cas_mux::SupervisorCli, Option<String>)> = base
        .into_iter()
        .map(|cli| (cli, verifier_recipe(reviewer, cli).ok().map(|recipe| recipe.model.clone())))
        .collect();
    let refs: Vec<(cas_mux::SupervisorCli, Option<&str>)> = models
        .iter()
        .map(|(cli, model)| (*cli, model.as_deref()))
        .collect();
    quota.order_harnesses(&refs, now)
}

/// The harness that wrote the delivery: a supervisor assignee's registered
/// supervisor CLI, any other assignee's worker CLI, or Claude (the stock
/// worker harness) when the assignee is unregistered.
pub fn delivery_harness(core: &CasCore, task: &Task) -> cas_mux::SupervisorCli {
    use crate::tools::service::factory_ops::{supervisor_cli_from_agent, worker_cli_from_agent};
    let agents = core.open_agent_store().ok();
    task.assignee
        .as_deref()
        .zip(agents.as_deref())
        .and_then(|(assignee, agents)| crate::tools::core::task::resolve_agent_identity(agents, assignee))
        .map_or(cas_mux::SupervisorCli::Claude, |agent| match agent.role {
            cas_types::AgentRole::Supervisor => supervisor_cli_from_agent(&agent),
            _ => worker_cli_from_agent(&agent),
        })
}

fn launch_accounts(
    reviewer: &LlmRoleConfig,
    root: &Path,
    worktree: &Path,
    delivery: cas_mux::SupervisorCli,
    agy_refusal: Option<(&str, bool)>,
) -> Result<Launch, LaunchFailure> {
    use crate::accounts::Provider;
    use cas_mux::SupervisorCli;
    let mut refusals = Vec::new();
    let mut exhausted = false;
    let configured = reviewer_cli(reviewer).map_err(LaunchFailure::Environment)?;
    for cli in reviewer_first(configured, verifier_order(delivery).to_vec()) {
        if cli == SupervisorCli::Agy {
            if let Some((reason, spent)) = agy_refusal {
                refusals.push(format!("agy: {reason}"));
                exhausted |= spent;
                continue;
            }
            let now = chrono::Utc::now();
            if let Some(until) = cas_pty::agy_state_dir()
                .and_then(|dir| crate::account_selection::exhausted_until(&dir))
                .filter(|until| *until > now)
            {
                refusals.push(format!("agy: exhausted until {}", until.to_rfc3339()));
                exhausted = true;
                continue;
            }
            let environment = match cas_workflow::host::host().launch_environment(cli, "default", root) {
                Ok(environment) => environment,
                Err(error) => {
                    refusals.push(format!("agy: {error}"));
                    continue;
                }
            };
            let notice = (!refusals.is_empty()).then(|| {
                format!("Automatic verifier ran on Antigravity (agy): {}.", refusals.join("; "))
            });
            return Ok(Launch {
                cli,
                target: LaunchTarget::Agy,
                environment,
                model: None,
                notice,
            });
        }
        let (provider, label) = if cli == SupervisorCli::Codex { (Provider::Codex, "Codex") } else { (Provider::Claude, "Claude") };
        let Some(mut accounts) = dirs::home_dir()
            .and_then(|home| crate::account_registry::collect_for(provider, &home, false).ok())
        else {
            refusals.push(format!("{} accounts could not be read", provider.name()));
            continue;
        };
        // cas-dddb: an account whose catalogue lists no verifier model leaves
        // this launch, so the provider's next eligible account runs before the
        // other provider. Each refusal removes one account, bounding the
        // passes; once one is refused, finding no other adds nothing.
        let mut catalogue_refused = false;
        loop {
            let account = match launch_account(provider, root, &accounts) {
                Ok(account) => account,
                Err(_) if catalogue_refused && reviewer.model.is_some() && configured == Some(cli) => {
                    return Err(LaunchFailure::Environment(refusals.join("; ")));
                }
                Err(_) if catalogue_refused => break,
                Err((refusal, spent)) => {
                    refusals.push(refusal);
                    exhausted |= spent;
                    break;
                }
            };
            let environment = cas_workflow::host::host().launch_environment(cli, &account.name, root)
                .map_err(LaunchFailure::Environment)?;
            let (model, replaced) = if cli == SupervisorCli::Codex {
                let version = std::cell::OnceCell::new();
                let installed = || {
                    version.get_or_init(|| crate::factory_auth_health::codex_version(
                        verifier_process(&environment, worktree),
                        crate::bounded_process::Deadline::after(std::time::Duration::from_secs(3)),
                    )).clone()
                };
                match codex_verifier_model(reviewer, &account, &installed) {
                    Ok((model, replaced)) => (Some(model), replaced),
                    Err(refusal) => {
                        refusals.push(refusal);
                        accounts.retain(|other| other.folder != account.folder);
                        catalogue_refused = true;
                        continue;
                    }
                }
            } else {
                (None, None)
            };
            let mut notices = Vec::new();
            if !refusals.is_empty() {
                notices.push(format!("Automatic verifier ran on {label} account {}: {}.", account.name, refusals.join("; ")));
            }
            if let (Some(model), Some(from)) = (&model, replaced) {
                notices.push(format!(
                    "Automatic verifier ran on Codex account {} with {model}: its model catalogue does not list {from}.", account.name,
                ));
            }
            let notice = (!notices.is_empty()).then(|| notices.join(" "));
            return Ok(Launch { cli, target: LaunchTarget::Account(account), environment, model, notice });
        }
    }
    Err(LaunchFailure::Accounts { detail: refusals.join("; "), exhausted })
}

fn launch_gateway(
    reviewer: &LlmRoleConfig,
    delivery: cas_mux::SupervisorCli,
    gateway: &cas_mux::gateway::VerifierTransport,
    gateway_refusals: &HashMap<cas_mux::SupervisorCli, (String, bool)>,
    quota: Option<&crate::provider_quota::ProviderQuotaSnapshot>,
) -> Result<Launch, LaunchFailure> {
    use cas_mux::SupervisorCli;
    let mut refusals = Vec::new();
    let mut exhausted = false;
    let (ordered, quota_excluded) = quota_aware_verifier_order(reviewer, delivery, quota, chrono::Utc::now());
    for (_, reason) in quota_excluded {
        refusals.push(reason);
        exhausted = true;
    }
    let configured = reviewer_cli(reviewer).map_err(LaunchFailure::Environment)?;
    for cli in reviewer_first(configured, ordered) {
        let label = match cli {
            SupervisorCli::Agy => "Antigravity (agy)",
            SupervisorCli::Codex => "Codex",
            _ => "Claude",
        };
        if let Some((reason, spent)) = gateway_refusals.get(&cli) {
            refusals.push(format!("{label}: {reason}"));
            exhausted |= *spent;
            continue;
        }
        let recipe = match verifier_recipe(reviewer, cli) {
            Ok(recipe) => recipe,
            Err(error) => {
                refusals.push(format!("{label}: {error}"));
                continue;
            }
        };
        let named = reviewer.model.is_some() && configured == Some(cli);
        if (named || cli == SupervisorCli::Agy)
            && let Some(reason) = gateway.unserved_model(cli.backend().name(), &recipe.model)
        {
            if named {
                return Err(LaunchFailure::Environment(format!("{reason}. Set llm.reviewer.model to one it serves")));
            }
            refusals.push(format!("agy: {reason}"));
            continue;
        }
        let environment = match cas_workflow::host::host().gateway_verifier_environment(cli) {
            Ok(environment) => environment,
            Err(error) => {
                refusals.push(format!("{label}: {error}"));
                continue;
            }
        };
        let notice = (!refusals.is_empty()).then(|| {
            format!("Automatic verifier ran on {label} via home gateway: {}.", refusals.join("; "))
        });
        return Ok(Launch {
            cli,
            target: LaunchTarget::Gateway(cli),
            environment,
            model: None,
            notice,
        });
    }
    Err(LaunchFailure::Accounts {
        detail: format!("verifier_gateway_unavailable: {}", refusals.join("; ")),
        exhausted,
    })
}

/// `[llm.reviewer]` as it is on disk now, so a change reaches the next review.
fn reviewer_settings(root: &Path) -> Result<LlmRoleConfig, String> {
    let config = crate::config::Config::load(root).map_err(|error| error.to_string())?;
    Ok(config.llm().reviewer.unwrap_or_default())
}

/// The harness `[llm.reviewer]` names, directly or through its model.
fn reviewer_cli(reviewer: &LlmRoleConfig) -> Result<Option<cas_mux::SupervisorCli>, String> {
    let cli = match (reviewer.harness.as_deref(), reviewer.model.as_deref()) {
        (Some(harness), _) => harness.parse()
            .map_err(|_| format!("llm.reviewer.harness {harness:?} is not a harness"))?,
        (None, Some(model)) => cas_factory::model_harness(model)
            .ok_or_else(|| format!("llm.reviewer.model {model:?} names no known provider; set llm.reviewer.harness too"))?,
        (None, None) => return Ok(None),
    };
    cas_factory::reviewer_recipe_for_cli(cli).map_err(|error| format!("llm.reviewer: {error}"))?;
    Ok(Some(cli))
}

/// The configured reviewer harness goes first; the rest stay as failover.
fn reviewer_first(
    configured: Option<cas_mux::SupervisorCli>,
    mut order: Vec<cas_mux::SupervisorCli>,
) -> Vec<cas_mux::SupervisorCli> {
    order.sort_by_key(|cli| Some(*cli) != configured);
    order
}

/// The registry's reviewer recipe with `[llm.reviewer]` applied on its harness.
fn verifier_recipe(
    reviewer: &LlmRoleConfig,
    cli: cas_mux::SupervisorCli,
) -> Result<cas_factory::RouteRecipe, String> {
    let mut recipe = cas_factory::reviewer_recipe_for_cli(cli)?.clone();
    if reviewer_cli(reviewer)?.is_none_or(|configured| configured == cli) {
        if let Some(model) = &reviewer.model {
            recipe.model.clone_from(model);
        }
        if let Some(effort) = &reviewer.reasoning_effort {
            recipe.default_effort = effort.parse().map_err(|error| format!("llm.reviewer.reasoning_effort: {error}"))?;
        }
        let spec = cas_mux::WorkerSpec {
            cli, model: Some(recipe.model.clone()), effort: Some(recipe.default_effort), ..Default::default()
        };
        cas_factory::validate_explicit(&spec, &cas_factory::CapabilitySnapshot::default())
            .map_err(|error| format!("llm.reviewer: {error}"))?;
    }
    Ok(recipe)
}

fn verifier_process(environment: &LaunchEnvironment, worktree: &Path) -> Command {
    let mut command = Command::new(&environment.executable);
    for key in &environment.remove {
        command.env_remove(key);
    }
    command.envs(environment.set.iter().map(|(key, value)| (key, value)));
    command.current_dir(worktree);
    crate::internal_llm::isolate_command(&mut command);
    for key in ["CAS_AGENT_ID", "CLAUDECODE", "CODEX_THREAD_ID"] {
        command.env_remove(key);
    }
    command
}

const AGY_VERIFIER_SETTINGS: &str = r#"{"permissions":{"allow":["command(*)"]}}"#;

const AGY_DIRECT_STRIPPED_ENV: [&str; 3] = [
    "AGY_LLM_GATEWAY_URL",
    cas_pty::gateway_key::AGY_GATEWAY_KEY_ENV,
    "AGY_LLM_GATEWAY_MODELS",
];

const AGY_COMMON_STRIPPED_ENV: [&str; 5] = [
    cas_pty::gateway_key::GATEWAY_KEY_FILE_ENV,
    cas_mux::gateway::TRANSPORT_ENV,
    "ANTIGRAVITY_SOURCE_METADATA",
    "ANTIGRAVITY_APP_DATA_DIR",
    "ANTIGRAVITY_AGENTAPI_EXE",
];

const CLAUDE_GATEWAY_STRIPPED_ENV: [&str; 4] = [
    "ANTHROPIC_API_KEY",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
];

const CODEX_GATEWAY_STRIPPED_ENV: [&str; 3] = [
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
    "CODEX_ACCESS_TOKEN",
];

const VERIFIER_GATEWAY_CLIENT: &str = "cassy/premerge-verifier";

fn prepare_agy_workspace(worktree: &Path, state_dir: Option<&Path>) -> Result<(), String> {
    let state = match state_dir {
        Some(dir) => dir.to_path_buf(),
        None => cas_pty::agy_state_dir()
            .ok_or_else(|| "refusing to launch agy verifier: HOME is not set".to_string())?,
    };
    cas_pty::ensure_agy_workspace_ready_in(&state, worktree)
        .map(|_| ())
        .map_err(|error| format!("refusing to launch agy verifier: {error}"))
}

fn push_unique_add_dir(dirs: &mut Vec<PathBuf>, worktree: &Path, candidate: PathBuf) {
    if candidate.as_os_str().is_empty() || candidate == worktree || candidate.starts_with(worktree) {
        return;
    }
    if dirs.iter().any(|existing| existing == &candidate || candidate.starts_with(existing)) {
        return;
    }
    dirs.retain(|existing| !existing.starts_with(&candidate));
    dirs.push(candidate);
}

fn agy_add_dirs(
    root: &Path,
    worktree: &Path,
    dispatch: &VerificationDispatch,
    input: &Path,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    push_unique_add_dir(&mut dirs, worktree, root.join("verification-runs").join(&dispatch.id));
    if let Some(parent) = input.parent() {
        push_unique_add_dir(&mut dirs, worktree, parent.to_path_buf());
    }
    let configured = crate::config::Config::load(root)
        .ok()
        .and_then(|config| config.factory().artifacts_root.clone());
    let artifacts = crate::config::resolved_factory_artifact_paths(root, configured.as_deref());
    push_unique_add_dir(&mut dirs, worktree, artifacts.project_root);
    let legacy = artifacts.base.join(&dispatch.task_id);
    if legacy.is_dir() {
        push_unique_add_dir(&mut dirs, worktree, legacy);
    }
    dirs
}

#[allow(clippy::too_many_arguments)]
fn command(
    root: &Path,
    dispatch: &VerificationDispatch,
    environment: &LaunchEnvironment,
    worktree: &Path,
    input: &Path,
    output: &Path,
    cli: cas_mux::SupervisorCli,
    model: Option<&str>,
    gateway: Option<&cas_mux::gateway::VerifierTransport>,
) -> Result<Command, String> {
    command_with_agy_state(root, dispatch, environment, worktree, input, output, cli, model, gateway, None)
}

#[allow(clippy::too_many_arguments)]
fn command_with_agy_state(
    root: &Path,
    dispatch: &VerificationDispatch,
    environment: &LaunchEnvironment,
    worktree: &Path,
    input: &Path,
    output: &Path,
    cli: cas_mux::SupervisorCli,
    model: Option<&str>,
    gateway: Option<&cas_mux::gateway::VerifierTransport>,
    agy_state: Option<&Path>,
) -> Result<Command, String> {
    let recipe = verifier_recipe(&reviewer_settings(root)?, cli)?;
    let model = model.unwrap_or(&recipe.model);
    let effort = recipe.default_effort;
    let mut command = verifier_process(environment, worktree);
    match cli {
        cas_mux::SupervisorCli::Codex => {
            sandbox_preflight()?;
            let mut args = codex_exec_args(model, effort.as_str(), output);
            if let Some(gateway) = gateway {
                let codex_home = output.with_file_name("codex-home");
                std::fs::create_dir_all(&codex_home).map_err(|e| e.to_string())?;
                for key in CODEX_GATEWAY_STRIPPED_ENV {
                    command.env_remove(key);
                }
                command.env("CODEX_HOME", &codex_home);
                command.env(cas_pty::gateway_key::CODEX_GATEWAY_KEY_ENV, gateway.key());
                command.env("CODEX_INTERNAL_ORIGINATOR_OVERRIDE", VERIFIER_GATEWAY_CLIENT);
                let insert_at = args.len().saturating_sub(3);
                args.splice(
                    insert_at..insert_at,
                    gateway.codex_provider_args().into_iter().map(std::ffi::OsString::from),
                );
            }
            command.args(args);
        }
        cas_mux::SupervisorCli::Claude => {
            if let Some(gateway) = gateway {
                let claude_home = output.with_file_name("claude-home");
                std::fs::create_dir_all(&claude_home).map_err(|e| e.to_string())?;
                for key in CLAUDE_GATEWAY_STRIPPED_ENV {
                    command.env_remove(key);
                }
                command.env("CLAUDE_CONFIG_DIR", &claude_home);
                command.env("CLAUDE_SECURESTORAGE_CONFIG_DIR", &claude_home);
                command.env("ANTHROPIC_BASE_URL", gateway.endpoint());
                command.env("ANTHROPIC_AUTH_TOKEN", gateway.key());
                command.env("CLAUDE_AGENT_SDK_CLIENT_APP", VERIFIER_GATEWAY_CLIENT);
            }
            command.args(["-p", "--model"]).arg(model).args([
                "--effort",
                effort.as_str(),
                "--allowedTools",
                "Read,Grep,Glob,Bash",
                "--strict-mcp-config",
                "--mcp-config",
                "{\"mcpServers\":{}}",
                "--settings",
                r#"{"autoMemoryEnabled":false,"claudeMdExcludes":["**/skills/exa-search/**"]}"#,
            ]);
        }
        cas_mux::SupervisorCli::Agy => {
            prepare_agy_workspace(worktree, agy_state)?;
            for key in AGY_COMMON_STRIPPED_ENV {
                command.env_remove(key);
            }
            command.env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
            if let Some(gateway) = gateway {
                command.env("AGY_LLM_GATEWAY_URL", gateway.endpoint());
                command.env(cas_pty::gateway_key::AGY_GATEWAY_KEY_ENV, gateway.key());
                command.env("AGY_LLM_GATEWAY_MODELS", gateway.agy_models_env(model));
            } else {
                for key in AGY_DIRECT_STRIPPED_ENV {
                    command.env_remove(key);
                }
            }
            let add_dirs = agy_add_dirs(root, worktree, dispatch, input);
            command.args(agy_exec_args(model, input, &add_dirs));
        }
        _ => unreachable!(),
    }
    Ok(command)
}

/// The Antigravity (`agy`) verifier's headless print-mode arguments.
pub fn agy_exec_args(
    model: &str,
    prompt_file: &Path,
    add_dirs: &[PathBuf],
) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = [
        "--model",
        model,
        "--sandbox",
        "--disable-slash-commands",
        "--output-format",
        "stream-json",
        "--settings",
        AGY_VERIFIER_SETTINGS,
    ]
    .map(std::ffi::OsString::from)
    .into();
    for dir in add_dirs {
        args.push("--add-dir".into());
        args.push(dir.as_os_str().to_owned());
    }
    args.push(
        format!(
            "-p=Read the complete pre-merge verification instructions and review inputs from {} (read the whole file in sections if needed) and follow them strictly. Do not edit files or call MCP tools. Return only the single final JSON verdict object.",
            prompt_file.display()
        )
        .into(),
    );
    args
}

/// The Codex verifier's `exec` arguments, after the sandbox preflight.
pub fn codex_exec_args(model: &str, effort: &str, output: &Path) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = ["exec", "--sandbox", "read-only", "--skip-git-repo-check", "--model"]
        .map(std::ffi::OsString::from)
        .into();
    args.push(model.into());
    for value in [
        format!("model_reasoning_effort=\"{effort}\""),
        "project_doc_max_bytes=0".into(),
        "skills.include_instructions=false".into(),
        "features.apps=false".into(),
        "features.plugins=false".into(),
        "features.memories=false".into(),
        // GH #2023: `exec` runs with approval: never, which refuses every MCP
        // call that needs approval. Pre-approve only Cassy's canonical server;
        // its own identity checks still apply. Command and args keep the
        // table valid when the account's config has no `cs` server.
        "mcp_servers.cs.command=\"cas\"".into(),
        "mcp_servers.cs.args=[\"serve\"]".into(),
        "mcp_servers.cs.default_tools_approval_mode=\"approve\"".into(),
    ] {
        args.push("-c".into());
        args.push(value.into());
    }
    args.push("--output-last-message".into());
    args.push(output.into());
    args.push("-".into());
    args
}

/// Probe the same namespace primitive before paying for a model that cannot read.
fn sandbox_preflight() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        use crate::bounded_process::{Deadline, run_command};
        let output = run_command(
            Command::new("bwrap").args(["--ro-bind", "/", "/", "--proc", "/proc", "--dev", "/dev", "--", "/bin/true"]),
            Deadline::after(std::time::Duration::from_secs(5)), std::time::Duration::from_secs(5),
        ).map_err(|e| format!("verifier_bwrap_preflight: probe_start_failed: {e:?}; install bubblewrap and inspect the launch context"))?;
        if !output.status.success() {
            let read = |path| std::fs::read_to_string(path).ok().map(|s| s.trim().to_string());
            let uid_map = read("/proc/self/uid_map");
            let initial = uid_map.as_deref().is_some_and(|map| {
                map.split_whitespace().eq(["0", "0", "4294967295"])
            });
            let status = read("/proc/self/status").unwrap_or_default().lines()
                .filter(|line| line.starts_with("NoNewPrivs:") || line.starts_with("Seccomp:") || line.starts_with("CapBnd:"))
                .map(str::to_string).collect::<Vec<_>>();
            return Err(format!("verifier_bwrap_preflight: {}", serde_json::json!({
                "cause": if initial { "host_namespace_policy" } else { "nested_user_namespace_context" },
                "pid": std::process::id(), "status": status, "uid_map": uid_map,
                "user_namespace": std::fs::read_link("/proc/self/ns/user").ok(),
                "apparmor_profile": read("/proc/self/attr/current"),
                "max_user_namespaces": read("/proc/sys/user/max_user_namespaces"),
                "kernel.unprivileged_userns_clone": read("/proc/sys/kernel/unprivileged_userns_clone"),
                "kernel.apparmor_restrict_unprivileged_userns": read("/proc/sys/kernel/apparmor_restrict_unprivileged_userns"),
                "stderr": tail(&output.stderr),
                "remedy": if initial {
                    "Inspect the named host user-namespace limits and AppArmor policy; keep the read-only sandbox enabled"
                } else {
                    "Launch the verifier from the factory daemon outside worker store isolation; do not disable either sandbox or change host policy"
                }
            })));
        }
    }
    Ok(())
}

pub const LAUNCH_ATTEMPTS: u32 = 4;
const LAUNCH_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(15);
/// cas-111e: contention waits double from the retry delay up to this cap and
/// stop after the window, without spending launch attempts.
const CONTENTION_BACKOFF_CAP: std::time::Duration = std::time::Duration::from_secs(300);
const CONTENTION_WINDOW: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// How the request side treats a refused launch (cas-4fd6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retry {
    /// Retrying cannot change the answer.
    Never,
    /// A wait that clears on its own; queue behind it without spending an attempt.
    Contended,
    /// Anything else: a bounded number of attempts with a growing delay.
    Backoff,
}

/// A refused launch and what retrying it can achieve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchError {
    pub retry: Retry,
    pub message: String,
}

/// The daemon names each refusal with a leading code. The code, matched whole,
/// is the classification; the message text after it is never searched.
pub fn retry_for_code(message: &str) -> Retry {
    match refusal_code(message) {
        "verifier_factory_scope"
        | "verifier_factory_task_terminal"
        | "verifier_factory_owner"
        | "verifier_factory_unsupported"
        | "verifier_handoff_not_active" => Retry::Never,
        "verifier_factory_store_busy" | "verifier_factory_launch_dropped" => Retry::Contended,
        _ => Retry::Backoff,
    }
}

fn refusal_code(message: &str) -> &str {
    message.split_once(':').map_or(message, |(code, _)| code).trim()
}

/// A store refusal with its code, by the typed error: contention is named
/// `verifier_factory_store_busy`, everything else keeps its own text.
pub(super) fn store_refusal(error: &cas_store::StoreError) -> String {
    use cas_store::StoreError;
    let contended = match error {
        StoreError::Database(sqlite) => cas_store::shared_db::is_busy_error(sqlite),
        StoreError::Io(io) => io.kind() == std::io::ErrorKind::WouldBlock,
        StoreError::VerifierHandoffPending => true,
        _ => false,
    };
    if contended {
        format!("verifier_factory_store_busy: {error}")
    } else {
        error.to_string()
    }
}

/// cas-d824: a failed start is re-attempted here, on the thread that already
/// owns the request, rather than waiting for an operator to repeat the merge.
/// A refusal is classified by its typed [`Retry`], not by its text: a
/// permanent one stops at once, contention queues behind its holder with a
/// doubling delay for up to `window` and spends no attempt (cas-111e), and
/// anything else is retried with a growing delay. Returns the attempts spent
/// and the true blocker.
pub fn request_with_retry(
    attempts: u32,
    delay: std::time::Duration,
    window: std::time::Duration,
    mut request: impl FnMut() -> Result<(), LaunchError>,
) -> Result<(), (u32, String)> {
    let started = std::time::Instant::now();
    let (mut attempt, mut waits) = (1, 0u32);
    loop {
        match request() {
            Ok(()) => return Ok(()),
            Err(LaunchError { retry, message: error }) => {
                let permanent = retry == Retry::Never;
                if retry == Retry::Contended {
                    let pause = delay.saturating_mul(1 << waits.min(16)).min(CONTENTION_BACKOFF_CAP);
                    if started.elapsed() + pause >= window {
                        return Err((attempt, format!(
                            "{error}; still contended after {} s and {} waits",
                            started.elapsed().as_secs(), waits + 1,
                        )));
                    }
                    std::thread::sleep(pause);
                    waits += 1;
                    continue;
                }
                if permanent || attempt >= attempts {
                    return Err((attempt, error));
                }
                std::thread::sleep(delay * attempt);
                attempt += 1;
            }
        }
    }
}

pub(super) fn recover_expired_claim(core: &CasCore, dispatch: &VerificationDispatch) -> Result<VerificationDispatch, String> {
    recover_expired_claim_with_probes(core, dispatch,
        crate::daemon::pid_alive, crate::daemon::read_pid_starttime)
}

pub fn recover_expired_claim_with_probes(
    core: &CasCore, dispatch: &VerificationDispatch,
    pid_alive: impl Fn(u32) -> bool, read_starttime: impl Fn(u32) -> Option<u64>,
) -> Result<VerificationDispatch, String> {
    let now = chrono::Utc::now();
    if dispatch.deadline_at > now
        || !matches!(dispatch.state, cas_types::VerificationDispatchState::Claimed | cas_types::VerificationDispatchState::TimedOut)
    { return Ok(dispatch.clone()); }
    let agents = core.open_agent_store().map_err(|e| e.to_string())?;
    let caller = agents.get(&core.get_agent_id().map_err(|e| e.to_string())?).map_err(|e| store_refusal(&e))?;
    let Ok(owner) = agents.get(&dispatch.owner_agent_id) else {
        // GH #2363: a retired owner's expired hold is adopted by its claimed
        // local successor here, before the retry reads the dispatch, so a
        // TimedOut hold is not left to a retry that never launches it and the
        // retry's refusal names the dispatch's real state.
        return if caller.role == cas_types::AgentRole::Supervisor {
            launch_dispatch(&core.cas_root, &dispatch.id, None)
        } else {
            Ok(dispatch.clone())
        };
    };
    // GH #2405: one supervisor's session can hold several live identities. The
    // owner stays the dispatch's owner; a live sibling of the same factory
    // session on this machine may retry it, so the retry is not stranded behind
    // an identity that never answers.
    let sibling = caller.is_alive()
        && caller.machine_id == owner.machine_id
        && caller.factory_session.is_some()
        && caller.factory_session == owner.factory_session;
    if caller.role != cas_types::AgentRole::Supervisor
        || owner.role != cas_types::AgentRole::Supervisor
        || (caller.id != owner.id && !sibling)
    {
        return Ok(dispatch.clone());
    }
    let Some(child) = dispatch.verifier_agent_id.as_deref().and_then(|id| agents.get(id).ok()) else {
        // GH #2492/#2453: a hold that never bound a verifier (an expired
        // Pending dispatch that a close retry persisted as TimedOut) has no
        // verifier to protect, so the owner's retry reopens it. A recorded
        // verifier that is unreadable keeps its claim.
        return if dispatch.verifier_agent_id.is_none() {
            cas_store::recover_expired_dead_verifier_dispatch(&core.cas_root, &dispatch.id, &owner, None, now)
                .map_err(|e| store_refusal(&e))
        } else {
            Ok(dispatch.clone())
        };
    };
    let machine = cas_types::Agent::get_or_generate_machine_id();
    let daemon_owned = child.metadata.get(OWNER_KEY) == Some(&dispatch.id);
    let local = child.machine_id.as_deref() == Some(machine.as_str())
        || (child.machine_id.is_none() && daemon_owned && owner.machine_id.as_deref() == Some(machine.as_str()));
    if !local {
        return Ok(dispatch.clone());
    }
    let stalled = daemon_owned
        && !crate::factory_review_scratch::verifier_progressing(&core.cas_root, dispatch, Some(&child), now);
    let confirmed_dead = stalled || child.status == cas_types::AgentStatus::Shutdown
        || child.pid.is_some_and(|pid| {
            if !pid_alive(pid) { return true; }
            child.pid_starttime.or_else(|| child.metadata
                .get(crate::daemon::PID_STARTTIME_KEY).and_then(|value| value.parse::<u64>().ok()))
                .is_some_and(|expected| read_starttime(pid).is_some_and(|actual| actual != expected))
        });
    if !confirmed_dead { return Ok(dispatch.clone()); }
    cas_store::recover_expired_dead_verifier_dispatch(&core.cas_root, &dispatch.id, &owner, Some(&child), now)
        .map_err(|e| store_refusal(&e))
}

/// Claim synchronously, then do provider work off the MCP/control loop. The
/// existing dispatch claim prevents a second launch, including manual races.
pub(super) fn launch_dispatch(root: &Path, id: &str, session: Option<&str>) -> Result<VerificationDispatch, String> {
    let dispatch = cas_store::get_verification_dispatch(root, id).map_err(|e| store_refusal(&e))?;
    let agents = crate::store::open_agent_store(root).map_err(|e| e.to_string())?;
    if agents.get(&dispatch.owner_agent_id).is_ok() {
        return Ok(dispatch);
    }
    let machine = cas_types::Agent::get_or_generate_machine_id();
    let retired = cas_store::SqliteAgentStore::open(root).map_err(|e| store_refusal(&e))?;
    let dead = |agent: &cas_types::Agent| {
        agent.machine_id.as_deref() == Some(machine.as_str())
            && (agent.status == cas_types::AgentStatus::Shutdown || matches!(
                crate::daemon::evaluate_liveness(agent,
                    crate::daemon::pid_alive, crate::daemon::pid_matches_fingerprint),
                crate::daemon::LivenessOutcome::Dead { .. }
            ))
    };
    for successor in agents.list(None).map_err(|e| store_refusal(&e))? {
        if successor.role != cas_types::AgentRole::Supervisor || !successor.is_alive()
            || successor.machine_id.as_deref() != Some(machine.as_str()) || dead(&successor)
            || session.is_some_and(|session| successor.factory_session.as_deref() != Some(session))
        { continue; }
        if retired.supervisor_handoffs_claimed_by(&successor).map_err(|e| store_refusal(&e))?
            .iter().any(|handoff| handoff.agent_id == dispatch.owner_agent_id)
        {
            let verifier = dispatch.verifier_agent_id.as_deref()
                .and_then(|id| agents.get(id).ok()).filter(&dead);
            return cas_store::adopt_retired_verification_dispatch(
                root, id, &successor, verifier.as_ref(), chrono::Utc::now(),
            ).map_err(|e| store_refusal(&e));
        }
    }
    Err("verification_owner_handoff_scope: missing owner's claimed local successor is unavailable".into())
}

pub fn launch(
    core: &CasCore, task: &Task, dispatch: &VerificationDispatch,
) -> Result<Option<std::thread::JoinHandle<()>>, String> {
    launch_with_factory(
        core,
        task,
        dispatch,
        #[cfg(unix)]
        crate::tools::core::workflow_bindings::request_verifier,
    )
}

fn launch_with_factory(
    core: &CasCore,
    task: &Task,
    dispatch: &VerificationDispatch,
    #[cfg(unix)] request: impl Fn(&str, &str) -> Result<(), LaunchError> + Send + 'static,
) -> Result<Option<std::thread::JoinHandle<()>>, String> {
    let dispatch = launch_dispatch(&core.cas_root, &dispatch.id, None)?;
    #[cfg(unix)]
    if let Some(session) = core.open_agent_store().map_err(|e| e.to_string())?
        .get(&dispatch.owner_agent_id).map_err(|e| store_refusal(&e))?.factory_session
    {
        // The MCP backend may inherit the worker's userns. Only the factory
        // daemon owns the context from which the harness sandbox can start.
        let worker = core.clone();
        let dispatch = dispatch.clone();
        return std::thread::Builder::new().name(format!("verifier-request-{}", task.id))
            .spawn(move || {
                // cas-5d2e: the same retry guidance as a local launch failure.
                if let Err((attempts, error)) = request_with_retry(
                    LAUNCH_ATTEMPTS,
                    LAUNCH_RETRY_DELAY,
                    CONTENTION_WINDOW,
                    || request(&session, &dispatch.id),
                ) {
                    let _ = attention(&worker, &dispatch, &format!(
                        "Automatic verifier could not start: {error} (launch attempt {attempts} of {LAUNCH_ATTEMPTS}). {}",
                        recovery(&worker.cas_root, &dispatch)
                    ));
                }
            }).map(Some).map_err(|e| e.to_string());
    }
    launch_local(core, task, &dispatch)
}

pub fn launch_local(
    core: &CasCore,
    task: &Task,
    dispatch: &VerificationDispatch,
) -> Result<Option<std::thread::JoinHandle<()>>, String> {
    if cas_store::get_verification_dispatch(&core.cas_root, &dispatch.id)
        .map_err(|e| store_refusal(&e))?.state != cas_types::VerificationDispatchState::Pending {
        return Ok(None);
    }
    // A candidate review reads its disposable candidate; a no-code close
    // dispatch has no repository proof and reviews from the project checkout.
    let worktree = match dispatch.repository.as_ref() {
        Some(proof) => PathBuf::from(&proof.worktree_root),
        None => core.cas_root.parent().unwrap_or(&core.cas_root).to_path_buf(),
    };
    // A replacement must not read an earlier attempt's verdict or overwrite
    // its stderr. The exact dispatch and candidate remain unchanged.
    let output = attempt_output(&core.cas_root, dispatch)?;
    let root = core.cas_root.clone();
    let delivery = delivery_harness(core, task);
    launch_with_runner(core, task, dispatch, output, move |dispatch, input, output| {
        run_with_failover(&root, &worktree, delivery, dispatch, input, output)
    })
}

fn attempt_output(root: &Path, dispatch: &VerificationDispatch) -> Result<PathBuf, String> {
    let directory = root.join("verification-runs").join(&dispatch.id)
        .join(format!("attempt-{:032x}", rand::random::<u128>()));
    std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    Ok(directory.join("verdict.json"))
}

#[cfg(any(test, feature = "test-support"))]
pub fn launch_with_preparation(
    core: &CasCore,
    task: &Task,
    dispatch: &VerificationDispatch,
    output: PathBuf,
    prepare: impl FnOnce(&Path) -> Result<(Command, Option<String>), String> + Send + 'static,
) -> Result<Option<std::thread::JoinHandle<()>>, String> {
    let root = core.cas_root.clone();
    let mut prepare = Some(prepare);
    launch_with_runner(core, task, dispatch, output, move |dispatch, input, output| {
        let prepare = prepare.take().ok_or("a prepared verifier runs once")?;
        let (mut command, notice) = prepare(output)?;
        let result = run_harness(&root, dispatch, &mut command, input, output, None)?;
        Ok((HarnessRun::Exited(result), notice))
    })
}

pub fn launch_with_runner(
    core: &CasCore,
    task: &Task,
    dispatch: &VerificationDispatch,
    mut output: PathBuf,
    mut run: impl FnMut(&VerificationDispatch, &Path, &mut PathBuf) -> Result<(HarnessRun, Option<String>), String> + Send + 'static,
) -> Result<Option<std::thread::JoinHandle<()>>, String> {
    let live = cas_store::get_verification_dispatch(&core.cas_root, &dispatch.id)
        .map_err(|e| store_refusal(&e))?;
    if live.state != cas_types::VerificationDispatchState::Pending {
        return Ok(None);
    }
    let mut child = cas_types::Agent::new_sub_agent(
        format!("task-verifier-{:032x}", rand::random::<u128>()),
        "task-verifier".into(),
        live.owner_agent_id.clone(),
    );
    // The daemon owns this identity and submits the harness's structured
    // verdict. The subprocess never receives a credential or this identity.
    child.pid = Some(std::process::id());
    child.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
    crate::daemon::stamp_pid_fingerprint(&mut child, std::process::id());
    child.metadata.insert(OWNER_KEY.into(), live.id.clone());
    child.factory_session = core
        .open_agent_store()
        .map_err(|e| e.to_string())?
        .get(&live.owner_agent_id)
        .map_err(|e| store_refusal(&e))?
        .factory_session;
    // One transaction: a bind lost to contention must not strand a pending
    // handoff that refuses every later start for this owner (cas-111e).
    cas_store::issue_and_bind_server_verifier_handoff(
        &core.cas_root,
        &task.id,
        &live.id,
        &format!("daemon:{}", live.id),
        &child,
    )
    .map_err(|e| store_refusal(&e))?;
    // Issuing the handoff may have refreshed an expired pending deadline; the
    // prompt, review budget and recovery guard must use the refreshed row.
    let live = cas_store::get_verification_dispatch(&core.cas_root, &live.id)
        .map_err(|e| store_refusal(&e))?;
    let worker = core.clone();
    let task = task.clone();
    let handle = std::thread::Builder::new().name(format!("verifier-{}", task.id)).spawn(move || {
        // Account/login probes, review context and notices may block. The
        // exact dispatch is already claimed, so the merge can return its hold
        // while startup continues; retries cannot launch another verifier.
        let result = (|| {
            let body = prompt(&worker, &task, &live)?;
            let input = output.with_file_name("prompt.txt");
            std::fs::write(&input, &body).map_err(|e| e.to_string())?;
            let (result, notice) = run(&live, &input, &mut output)?;
            if let Some(notice) = notice
                && let Err(error) = attention(&worker, &live, &notice)
            {
                tracing::warn!(dispatch_id = %live.id, %error, "Verifier startup notice failed");
            }
            match review(&worker, &task, &live, &child.id, result, &output) {
                // One correction round on this dispatch; nothing was recorded.
                Err(refusal) if refusal.contains(INVALID_VERIFICATION_ISSUES) => {
                    let previous = std::fs::read(&output).unwrap_or_default();
                    let previous: String = String::from_utf8_lossy(&previous).chars().take(CORRECTION_ECHO_CHARS).collect();
                    std::fs::write(&input, format!(
                        "{body}\n\nYour verdict was refused and nothing was recorded: {refusal}\nYour refused output:\n{previous}\nReturn the complete corrected verdict as one JSON object.\n"
                    )).map_err(|e| e.to_string())?;
                    let _ = std::fs::remove_file(&output);
                    let (result, _) = run(&live, &input, &mut output)
                        .map_err(|e| format!("{refusal}; the correction run failed: {e}"))?;
                    review(&worker, &task, &live, &child.id, result, &output)
                }
                settled => settled,
            }
        })();
        // The existing daemon expiry sweep owns timeout escalation and its
        // durable dedupe key; do not emit a second timeout wake here. The
        // deadline is the live one while this attempt holds the claim: a
        // progressing review may have extended it, a replacement's is not ours.
        let deadline = cas_store::get_verification_dispatch(&worker.cas_root, &live.id).ok()
            .filter(|current| holds_claim(current, &live))
            .map_or(live.deadline_at, |dispatch| dispatch.deadline_at);
        let mut told = false;
        let error = result.err().map(|error| {
            let error = crate::tools::service::agent_search_system::system::redact_known_credentials(&error);
            // GH #2930: why this attempt stopped stays beside its prompt and
            // logs, including a prompt or startup that outlived the deadline.
            let log = output.with_file_name("failure.log");
            if let Err(write) = std::fs::write(&log, format!("{error}\n")) {
                tracing::warn!(dispatch_id = %live.id, %error, %write, "Verifier failure log not written");
            } else if chrono::Utc::now() >= deadline {
                tracing::warn!(dispatch_id = %live.id, %error, log = %log.display(),
                    "Automatic verifier stopped after its deadline; the expiry notice owns recovery");
            }
            error
        });
        if let Some(error) = error && chrono::Utc::now() < deadline && !resolved(&worker, &live) {
            let code = refusal_code(&error);
            if matches!(code, PROOF_DRIFT_CODE | REPORT_PROOF_MISSING_CODE) {
                let retired = cas_store::invalidate_verification_dispatch_for_proof_drift(&worker.cas_root, &live.id);
                let detail = match retired {
                    Ok(_) => {
                        let retry = retry_call(&worker.cas_root, &live);
                        let recovery = if code == REPORT_PROOF_MISSING_CODE {
                            format!("Reconnect or restart the Cassy MCP session that requested the review so it uses the installed binary, then retry {retry}.")
                        } else {
                            format!("Retry {retry} to request a new review of the current report.")
                        };
                        format!("Automatic verifier stopped: {error}. This dispatch was retired. {recovery}")
                    }
                    Err(retire) => format!("Automatic verifier stopped: {error}. Retiring this dispatch failed: {retire}. Inspect it before retrying."),
                };
                if let Err(notice) = attention(&worker, &live, &detail) {
                    tracing::warn!(dispatch_id = %live.id, %notice, "{detail}");
                }
                told = true;
            } else { match cas_store::release_failed_verifier_dispatch(&worker.cas_root, &live.id, &child.id, &error) {
                Ok(true) => {
                    let retry = recovery(&worker.cas_root, &live);
                    let _ = attention(&worker, &live, &format!(
                        "Automatic verifier stopped: {error}. Its claim was released and audited. {retry}"
                    ));
                }
                Ok(false) => {} // A verdict, timeout or replacement already owns recovery.
                Err(recovery) => {
                    let _ = attention(&worker, &live, &format!("Automatic verifier stopped: {error}. Claim recovery failed: {recovery}. Inspect this exact dispatch before retrying."));
                }
            } }
        }
        if !told {
            notify_retired(&worker, &live);
        }
        if let Ok(agents) = worker.open_agent_store() {
            let _ = agents.graceful_shutdown(&child.id);
        }
    }).map_err(|e| e.to_string())?;
    Ok(Some(handle))
}

/// One notice per retired review (cas-e4d3). A rejection reads as a
/// rejection; any other retirement says its delivery, target or review
/// context changed. `None` while the review is not retired.
pub fn notify_retired(core: &CasCore, dispatch: &VerificationDispatch) -> Option<String> {
    let retired = cas_store::get_verification_dispatch(&core.cas_root, &dispatch.id)
        .is_ok_and(|now| now.state == cas_types::VerificationDispatchState::Invalidated);
    if !retired {
        return None;
    }
    let id = &dispatch.id;
    let recorded = cas_store::get_verification_for_dispatch(&core.cas_root, id).ok().flatten();
    let verdict = recorded.as_ref().map(|verdict| verdict.status);
    let detail = if let Some(rejection) = recorded.filter(|verdict| verdict.status == VerificationStatus::Rejected) {
        let candidate = original_candidate_for_dispatch(&core.cas_root, dispatch).ok().flatten();
        let outcome = rejection::outcome(core, dispatch, candidate.as_ref());
        // cas-9402: a rejection can coincide with a real move; say both, then what it found.
        let moved = candidate.as_ref().map(moved_since_review).unwrap_or_default();
        let moved = if moved.is_empty() { String::new() } else { format!(" Since the review, {}.", moved.join(" and ")) };
        let blocking: Vec<String> = rejection.issues.iter()
            .filter(|issue| issue.severity == cas_types::IssueSeverity::Blocking)
            .map(|issue| format!("{}: {}", issue.location(), issue.problem)).collect();
        let blocking = if blocking.is_empty() { String::new() } else { format!("\nBlocking findings: {}", blocking.join("; ")) };
        format!("Review {id} rejected the delivery. {outcome}{moved}\nVerdict: {}{blocking}",
            rejection.summary)
    } else {
        if verdict == Some(VerificationStatus::Approved)
            && let Some(task) = core
                .open_task_store()
                .ok()
                .and_then(|tasks| tasks.get(&dispatch.task_id).ok())
            && let Some(current_anchor) = task.deliverables.factory_branch_anchor.as_deref()
            && let Some(superseded_tip) =
                crate::factory_ci_retry::superseded_approved_tip(&core.cas_root, &task, dispatch)
        {
            let replacement = cas_store::get_latest_verification_dispatch(&core.cas_root, &dispatch.task_id)
                .ok()
                .flatten()
                .filter(|latest| latest.id != *id)
                .map(|latest| latest.id);
            return Some(crate::factory_ci_retry::publish_superseded_approval_notice(
                &core.cas_root,
                dispatch,
                &superseded_tip,
                current_anchor,
                replacement.as_deref(),
            ));
        }
        let next = match cas_store::get_latest_verification_dispatch(&core.cas_root, &dispatch.task_id)
            .ok().flatten().filter(|latest| latest.id != *id)
        {
            Some(latest) => format!("Review {} replaced it and now holds this delivery.", latest.id),
            None => format!("Request it again: {}", retry_call(&core.cas_root, dispatch)),
        };
        let approved = if verdict == Some(VerificationStatus::Approved) { " approved the delivery but" } else { "" };
        format!("Review {id}{approved} was retired because its delivery, target or review context changed, so its queued merge was dropped; nothing landed. {next}")
    };
    let detail = format!("Task {} dispatch {id}: {detail}", dispatch.task_id);
    if let Err(error) = crate::supervisor_notices::publish_merge_outcome(&core.cas_root, Some(&dispatch.owner_agent_id), &detail,
        &format!("{id}:retired"), serde_json::json!({"task_id":dispatch.task_id, "dispatch_id":id}))
    {
        tracing::warn!(dispatch_id = %id, %error, "retired review notice not recorded");
    }
    Some(detail)
}

/// The delivery branch and target moves since `candidate` was reviewed.
fn moved_since_review(candidate: &Candidate) -> Vec<String> {
    let short = |sha: &str| sha.get(..12).unwrap_or(sha).to_string();
    let repo = &candidate.repository;
    let tips = [
        (&candidate.source_branch, &candidate.source_sha, git(repo, &["rev-parse", &candidate.source_branch])),
        (&candidate.target_branch, &candidate.target_sha, review_target(repo, &candidate.target_branch)),
    ];
    tips.into_iter().filter_map(|(branch, reviewed, now)| now.ok().filter(|now| now != reviewed)
        .map(|now| format!("{branch} moved from {} to {}", short(reviewed), short(&now)))).collect()
}

/// A retry is executable only while its recorded owner can launch it.
pub fn recovery_retry(root: &Path, dispatch: &VerificationDispatch) -> Option<String> {
    let owner_available = cas_store::get_verification_dispatch(root, &dispatch.id).ok()
        .and_then(|live| crate::store::open_agent_store(root).ok()?.get(&live.owner_agent_id).ok())
        .is_some_and(|owner| owner.role == cas_types::AgentRole::Supervisor && owner.is_alive());
    owner_available.then(|| retry_call(root, dispatch))
}

/// The executable recovery after an automatic verifier could not finish.
pub(crate) fn recovery(root: &Path, dispatch: &VerificationDispatch) -> String {
    let Some(retry) = recovery_retry(root, dispatch) else {
        return format!("Dispatch {} needs its recorded supervisor handoff repaired. Inspect the retired owner's session-end claim and live successor before launching; ownership could not be established.", dispatch.id);
    };
    format!(
        "Retry {retry}; one replacement will claim this exact dispatch. {}",
        direct_verdict(dispatch)
    )
}

/// The call that starts this dispatch's verifier: the train merge that owns
/// the target holds single merges (G-101), so it is retried instead.
pub(crate) fn retry_call(root: &Path, dispatch: &VerificationDispatch) -> String {
    let prefix = crate::tools::core::guidance::supervisor_prefix();
    match candidate_for_dispatch(root, dispatch).ok().flatten() {
        Some(candidate) => format!(
            "{prefix}factory action=worktree_merge id={} task_id={}",
            candidate.source_branch, dispatch.task_id
        ),
        None => format!("{prefix}task action=close id={}", dispatch.task_id),
    }
}

/// The other supported route. A native Task/Agent child on the supervisor's
/// MCP connection shares its caller and cannot record this verdict.
pub fn direct_verdict(dispatch: &VerificationDispatch) -> String {
    format!(
        "For mechanical evidence only, the registered supervisor may record it directly: {}verification action=add task_id={} dispatch_id={} status=approved|rejected summary=\"<review and verdict>\". Do not spawn a native Task/Agent verifier; it shares your MCP caller and cannot record.",
        crate::tools::core::guidance::supervisor_prefix(),
        dispatch.task_id,
        dispatch.id,
    )
}

/// A dispatch that already holds a verdict, or whose task is terminal, needs no
/// supervisor notice when a second verifier finds it settled.
fn resolved(core: &CasCore, dispatch: &VerificationDispatch) -> bool {
    cas_store::get_verification_for_dispatch(&core.cas_root, &dispatch.id).is_ok_and(|v| v.is_some_and(|v| !matches!(v.status, VerificationStatus::Error | VerificationStatus::Pending))) || core
        .open_task_store()
        .ok()
        .and_then(|s| s.get(&dispatch.task_id).ok())
        .is_some_and(|t| t.is_terminal())
}

pub enum HarnessRun {
    Exited(std::process::Output),
    AccountsExhausted(String),
}

/// Read live Home Gateway provider quota only when verifier routing actually
/// resolved to Home Gateway (`gateway.is_some()`). Direct mode never consults
/// hub quota even when `[factory.gateway] dashboard` is configured.
fn verifier_live_quota_with(
    gateway: Option<&cas_mux::gateway::VerifierTransport>,
    read: impl FnOnce() -> crate::provider_quota::ProviderQuotaSnapshot,
) -> Option<crate::provider_quota::ProviderQuotaSnapshot> {
    gateway?;
    let snapshot = read();
    snapshot.is_ok().then_some(snapshot)
}

fn run_with_failover(
    root: &Path,
    worktree: &Path,
    delivery: cas_mux::SupervisorCli,
    dispatch: &VerificationDispatch,
    input: &Path,
    output: &mut PathBuf,
) -> Result<(HarnessRun, Option<String>), String> {
    let reviewer = reviewer_settings(root)?;
    if let Some(cli) = reviewer_cli(&reviewer)? {
        verifier_recipe(&reviewer, cli)?;
    }
    let gateway = cas_mux::gateway::resolve_for_verifier(root)?;
    let live_quota = verifier_live_quota_with(gateway.as_ref(), || {
        crate::provider_quota::read_for_root(Some(root), false)
    });
    let mut attempted = std::collections::HashSet::new();
    let mut agy_refusal: Option<(String, bool)> = None;
    let mut gateway_refusals: HashMap<cas_mux::SupervisorCli, (String, bool)> = HashMap::new();
    loop {
        let launch = match gateway.as_ref() {
            Some(gateway) => launch_gateway(&reviewer, delivery, gateway, &gateway_refusals, live_quota.as_ref()),
            None => launch_accounts(
                &reviewer,
                root,
                worktree,
                delivery,
                agy_refusal.as_ref().map(|(reason, spent)| (reason.as_str(), *spent)),
            ),
        };
        let Launch { cli, target, environment, model, notice } = match launch {
            Ok(candidate) => candidate,
            Err(LaunchFailure::Accounts { detail, exhausted }) if exhausted || !attempted.is_empty() => {
                return Ok((HarnessRun::AccountsExhausted(detail), None));
            }
            Err(LaunchFailure::Accounts { detail, .. } | LaunchFailure::Environment(detail)) => return Err(detail),
        };
        if !attempted.insert(target.key()) {
            return Ok((HarnessRun::AccountsExhausted(format!(
                "{} reported exhausted credits or usage and was selected again",
                target.label(),
            )), None));
        }
        if attempted.len() > 1 {
            *output = attempt_output(root, dispatch)?;
            std::fs::copy(input, output.with_file_name("prompt.txt")).map_err(|e| e.to_string())?;
        }
        let mut command = command(
            root,
            dispatch,
            &environment,
            worktree,
            input,
            output,
            cli,
            model.as_deref(),
            gateway.as_ref(),
        )?;
        // Codex streams its transcript to stderr; Claude prints nothing until
        // it exits, so its session transcript is the progress signal.
        let claude_dir = match (&cli, &target) {
            (cas_mux::SupervisorCli::Claude, LaunchTarget::Account(account)) => Some(account.folder.clone()),
            (cas_mux::SupervisorCli::Claude, LaunchTarget::Gateway(_)) => Some(output.with_file_name("claude-home")),
            _ => None,
        };
        let transcript = claude_dir.map(|folder| {
            let session = uuid::Uuid::new_v4().to_string();
            command.args(["--session-id", &session]);
            let cwd = worktree.canonicalize().unwrap_or_else(|_| worktree.to_path_buf());
            folder
                .join("projects")
                .join(crate::factory_context_reset::claude_project_slug(&cwd.to_string_lossy()))
                .join(format!("{session}.jsonl"))
        });
        let result = run_harness(root, dispatch, &mut command, input, output, transcript.as_deref())?;
        match target {
            LaunchTarget::Account(account) => {
                if !result.status.success()
                    && (transcript.as_deref().is_some_and(usage_refusal_recorded)
                        || [result.stderr.as_slice(), result.stdout.as_slice()].into_iter().any(quota_refusal))
                {
                    if let Err(error) = crate::account_selection::mark_exhausted(&account.folder, chrono::Utc::now()) {
                        return Ok((HarnessRun::AccountsExhausted(format!(
                            "{} account {} reported exhausted credits or usage, but could not be marked unavailable: {error}",
                            account.provider.name(), account.name,
                        )), None));
                    }
                    continue;
                }
            }
            LaunchTarget::Agy => {
                if let Some(refusal) = agy_failover_refusal(&result) {
                    match refusal {
                        AgyRefusal::Quota(detail) => {
                            if let Some(state_dir) = cas_pty::agy_state_dir() {
                                let _ = std::fs::create_dir_all(&state_dir);
                                let _ = crate::account_selection::mark_exhausted(&state_dir, chrono::Utc::now());
                            }
                            agy_refusal = Some((detail, true));
                        }
                        AgyRefusal::Auth(detail) => {
                            agy_refusal = Some((detail, false));
                        }
                    }
                    continue;
                }
            }
            LaunchTarget::Gateway(cli) => {
                if cli == cas_mux::SupervisorCli::Agy {
                    if let Some(refusal) = agy_failover_refusal(&result) {
                        let (detail, spent) = match refusal {
                            AgyRefusal::Quota(detail) => (detail, true),
                            AgyRefusal::Auth(detail) => (detail, false),
                        };
                        gateway_refusals.insert(cli, (detail, spent));
                        continue;
                    }
                } else if !result.status.success()
                    && (transcript.as_deref().is_some_and(usage_refusal_recorded)
                        || [result.stderr.as_slice(), result.stdout.as_slice()].into_iter().any(quota_refusal))
                {
                    gateway_refusals.insert(cli, ("quota or usage limit exhausted".to_string(), true));
                    continue;
                }
            }
        }
        return Ok((HarnessRun::Exited(result), notice));
    }
}

#[derive(Debug, PartialEq, Eq)]
enum AgyRefusal {
    Quota(String),
    Auth(String),
}

fn non_stream_lines(output: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(output)
        .lines()
        .filter(|line| {
            let trimmed = line.trim_start();
            !trimmed.starts_with(r#"{"event":"init""#) && !trimmed.starts_with(r#"{"event":"step_update""#)
        })
        .map(str::to_string)
        .collect()
}

fn first_nonempty_line(output: &[u8]) -> Option<String> {
    non_stream_lines(output)
        .into_iter()
        .map(|line| line.trim().to_string())
        .find(|line| !line.is_empty() && !line.starts_with(r#"{"event":"result""#))
}

fn agy_quota_refusal(output: &[u8]) -> bool {
    if quota_refusal(output) {
        return true;
    }
    non_stream_lines(output).into_iter().any(|line| {
        let lower = line.trim_start().to_ascii_lowercase();
        [
            "resource_exhausted",
            "resource exhausted",
            "quota exceeded",
            "quota exhausted",
            "out of quota",
            "insufficient quota",
            "quota limit",
            "weekly limit",
            "five hour limit",
            "5-hour limit",
            "usage limit reached",
            "usage_limit_reached",
            "rate limit exceeded",
        ]
        .into_iter()
        .any(|needle| lower.contains(needle))
    })
}

fn agy_auth_refusal(output: &[u8]) -> bool {
    non_stream_lines(output).into_iter().any(|line| {
        let lower = line.trim_start().to_ascii_lowercase();
        [
            "please sign in",
            "not signed in",
            "not logged in",
            "authentication required",
            "unauthenticated",
            "login required",
            "401 unauthorized",
            "no credentials",
            "invalid credentials",
            "auth required",
        ]
        .into_iter()
        .any(|needle| lower.contains(needle))
    })
}

fn agy_failover_refusal(result: &std::process::Output) -> Option<AgyRefusal> {
    let envelope_error = match agy_envelope(&result.stdout) {
        Some(AgyEnvelope::Error(detail)) => Some(detail),
        _ => None,
    };
    if result.status.success() && envelope_error.is_none() {
        return None;
    }
    let sources: [&[u8]; 3] = [
        envelope_error.as_deref().map(str::as_bytes).unwrap_or_default(),
        result.stderr.as_slice(),
        result.stdout.as_slice(),
    ];
    if sources.into_iter().any(agy_quota_refusal) {
        let detail = envelope_error
            .or_else(|| first_nonempty_line(&result.stderr))
            .or_else(|| first_nonempty_line(&result.stdout))
            .unwrap_or_else(|| "quota or usage limit exhausted".to_string());
        return Some(AgyRefusal::Quota(detail));
    }
    if sources.into_iter().any(agy_auth_refusal) {
        let detail = envelope_error
            .or_else(|| first_nonempty_line(&result.stderr))
            .or_else(|| first_nonempty_line(&result.stdout))
            .unwrap_or_else(|| "not signed in or unauthorized".to_string());
        return Some(AgyRefusal::Auth(detail));
    }
    None
}

/// cas-7323: Claude Code records a usage refusal as an API-error row in the
/// run's own session transcript, tagged `apiError: "usage_limit_reached"`
/// whatever wording the screen shows ("session", "5-hour", "weekly"). A
/// transient 429 carries `error: "rate_limit"` without that tag, so it keeps
/// its account. The run's last assistant row decides: a refusal the run later
/// recovered from is not why it exited.
fn usage_refusal_recorded(transcript: &Path) -> bool {
    let mut refused = false;
    crate::tools::service::worker_liveness::tail_records(transcript, |record| {
        if record.get("type").and_then(serde_json::Value::as_str) == Some("assistant") {
            refused = record.get("isApiErrorMessage").and_then(serde_json::Value::as_bool) == Some(true)
                && record.get("apiError").and_then(serde_json::Value::as_str) == Some("usage_limit_reached");
        }
    });
    refused
}

/// Fallback for a harness with no transcript signal (Codex prints its refusal
/// on stderr): a line that opens with the refusal. Claude names the window it
/// ran out of between "your" and "limit", so that word is not listed. A line
/// that only mentions the phrase mid-sentence is not a refusal.
fn quota_refusal(output: &[u8]) -> bool {
    String::from_utf8_lossy(output).lines().any(|line| {
        let line = line.trim_start().to_ascii_lowercase();
        let detail = line.strip_prefix("error: ").unwrap_or(&line);
        detail.strip_prefix("you've hit your ").is_some_and(|rest| {
            rest.split_whitespace().take(3).any(|word| word.trim_matches(|c: char| !c.is_alphabetic()) == "limit")
        }) || ["your workspace is out of credits", "usage_limit_reached"]
            .into_iter().any(|prefix| detail.starts_with(prefix))
    })
}

/// How often the harness wait checks for exit, progress and the live deadline.
const HARNESS_POLL: std::time::Duration = std::time::Duration::from_secs(1);
/// Transcript growth this recent is progress (the verifier-lane window, cas-d4b7).
const PROGRESS_WINDOW: chrono::Duration = chrono::Duration::minutes(5);

pub struct DispatchTiming {
    pub ceiling: chrono::Duration,
    pub extension: chrono::Duration,
    pub extension_lead: chrono::Duration,
}

/// cas-aeda (cas-bf95, Dec 4 3:48 PM ET): the review was killed at the deadline
/// read at launch while its transcript still grew. The harness now runs until
/// the dispatch's live deadline. While its transcript grows, the wait extends
/// that deadline like the daemon sweep does, never past the one ceiling; a
/// silent harness is still stopped at the deadline, and the sweep's one
/// expiry relay names why.
pub fn run_harness_with_timing(
    root: &Path,
    dispatch: &VerificationDispatch,
    command: &mut Command,
    input: &Path,
    output: &Path,
    transcript: Option<&Path>,
    timing: DispatchTiming,
) -> Result<std::process::Output, String> {
    // cas-2b80b: keep what the harness printed, so a refused response can be
    // diagnosed from the dispatch audit instead of rerunning the review. The
    // streams go straight to these files, so a stopped review keeps them too.
    let stderr = output.with_file_name("harness.log");
    let stdout = output.with_file_name("harness.stdout");
    let file = |path: &Path| std::fs::File::create(path).map_err(|e| e.to_string());
    command
        .stdin(Stdio::from(std::fs::File::open(input).map_err(|e| e.to_string())?))
        .stdout(file(&stdout)?)
        .stderr(file(&stderr)?);
    crate::bounded_process::configure_process_group(command);
    let revoked = |live: &VerificationDispatch| (!holds_claim(live, dispatch)).then(|| format!(
        "verifier_attempt_revoked: dispatch {} no longer holds this attempt's claim", dispatch.id));
    if let Some(error) = cas_store::get_verification_dispatch(root, &dispatch.id).ok().as_ref().and_then(revoked) {
        return Err(error);
    }
    let mut child = command.spawn().map_err(|e| format!("harness failed to start: {e}"))?;
    let written = || [Some(stderr.as_path()), Some(stdout.as_path()), transcript].into_iter().flatten()
        .filter_map(|path| std::fs::metadata(path).ok()).map(|metadata| metadata.len()).sum::<u64>();
    let (mut seen, mut progressed) = (0, None);
    let mut deadline = dispatch.deadline_at;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                crate::bounded_process::terminate_process_group(&mut child);
                return Err(format!("harness wait failed: {error}"));
            }
        }
        let now = chrono::Utc::now();
        let size = written();
        if size > seen {
            (seen, progressed) = (size, Some(now));
        }
        if let Ok(live) = cas_store::get_verification_dispatch(root, &dispatch.id) {
            if let Some(error) = revoked(&live) {
                crate::bounded_process::terminate_process_group(&mut child);
                return Err(error);
            }
            deadline = live.deadline_at;
        }
        if progressed.is_some_and(|at| now - at <= PROGRESS_WINDOW)
            && deadline - now <= timing.extension_lead
            && let Ok(Some(extended)) = cas_store::extend_verification_dispatch_deadline(
                root, &dispatch.id, now, now + timing.extension, timing.ceiling,
            )
        {
            if let Some(error) = revoked(&extended) {
                crate::bounded_process::terminate_process_group(&mut child);
                return Err(error);
            }
            deadline = extended.deadline_at;
        }
        if now >= deadline {
            crate::bounded_process::terminate_process_group(&mut child);
            return Err(format!("harness stopped at its deadline {}", deadline.to_rfc3339()));
        }
        std::thread::sleep(HARNESS_POLL);
    };
    let read = |path: &Path| std::fs::read(path).map_err(|e| e.to_string());
    Ok(std::process::Output { status, stdout: read(&stdout)?, stderr: read(&stderr)? })
}

/// GH #2930: an attempt runs only on its own live claim. Recovery releasing
/// it, a replacement claiming it, or proof drift retiring it (which keeps the
/// capability ID) ends the attempt instead of lending it another deadline.
fn holds_claim(live: &VerificationDispatch, attempt: &VerificationDispatch) -> bool {
    live.state == cas_types::VerificationDispatchState::Claimed
        && live.capability_id == attempt.capability_id
        && live.verifier_agent_id == attempt.verifier_agent_id
}

fn review(
    core: &CasCore,
    task: &Task,
    dispatch: &VerificationDispatch,
    child: &str,
    run: HarnessRun,
    output: &Path,
) -> Result<(), String> {
    let stderr_log = output.with_file_name("harness.log");
    let stdout_log = output.with_file_name("harness.stdout");
    // GH #2141: a provider safety refusal is this dispatch's infrastructure
    // ERROR, never a code verdict; the refused output stays in the logs.
    let (bytes, stderr, refused) = match run {
        HarnessRun::AccountsExhausted(detail) => {
            let detail = crate::tools::service::agent_search_system::system::redact_known_credentials(&detail);
            (serde_json::json!({
                "status": "supervisor_call", "summary": format!(
                    "{ACCOUNTS_EXHAUSTED_CODE}: No verifier account is available. {detail}. {}",
                    direct_verdict(dispatch),
                ),
            }).to_string().into_bytes(), Vec::new(), false)
        }
        HarnessRun::Exited(result) => {
            let refused = !result.status.success()
                && (provider_policy_refusal(&result.stderr) || provider_policy_refusal(&result.stdout));
            let bytes = if refused {
                serde_json::json!({"status": "error", "summary": format!(
                    "{PROVIDER_POLICY_CODE}: the provider's safety filter refused this review before any verdict; refused output kept at {}",
                    stderr_log.display(),
                )}).to_string().into_bytes()
            } else if !result.status.success() {
                let detail = match agy_envelope(&result.stdout) {
                    Some(AgyEnvelope::Error(error)) => format!("; error: {error}"),
                    _ => String::new(),
                };
                return Err(format!("harness exited {}{detail}; stderr tail ({}):\n{}", result.status, stderr_log.display(), tail(&result.stderr)));
            } else if output.exists() {
                std::fs::read(output).map_err(|e| e.to_string())?
            } else {
                result.stdout
            };
            (bytes, result.stderr, refused)
        }
    };
    let verdict_bytes = match agy_envelope(&bytes) {
        Some(AgyEnvelope::Error(error)) => {
            return Err(format!(
                "harness reported error: {error}; stdout tail ({}):\n{}",
                stdout_log.display(),
                tail(&bytes),
            ));
        }
        Some(AgyEnvelope::Success(response)) => response.into_bytes(),
        Some(AgyEnvelope::IncompleteStream) => Vec::new(),
        None => bytes.clone(),
    };
    let mut arguments = final_json_object(&verdict_bytes).ok_or_else(|| {
        format!(
            "invalid verifier response: no JSON object in {} bytes; stdout tail ({}):\n{}\nstderr tail ({}):\n{}",
            bytes.len(),
            stdout_log.display(),
            tail(&bytes),
            stderr_log.display(),
            tail(&stderr),
        )
    })?;
    arguments.insert("task_id".into(), serde_json::json!(dispatch.task_id));
    arguments.insert("dispatch_id".into(), serde_json::json!(dispatch.id));
    arguments.insert("verifier_capability".into(), serde_json::Value::Null);
    arguments.insert("duration_ms".into(), serde_json::Value::Null);
    let verification_type =
        crate::tools::core::task::lifecycle::close_ops::required_verification_type(task.task_type);
    arguments.insert(
        "verification_type".into(),
        serde_json::json!(verification_type.to_string()),
    );
    let request: crate::tools::VerificationAddRequest =
        serde_json::from_value(arguments.into())
            .map_err(|e| format!("invalid verifier response: {e}"))?;
    if !matches!(
        request.status.as_str(),
        "approved" | "rejected" | "supervisor_call" | "error"
    ) {
        return Err("invalid terminal verifier status".into());
    }
    std::fs::write(output, &verdict_bytes).map_err(|e| e.to_string())?;
    let verifier = CasCore::with_daemon(core.cas_root.clone(), None, core.daemon.clone());
    verifier
        .bind_agent_identity(
            child.into(),
            crate::AgentIdentitySource::ServerInternal,
        )
        .map_err(|e| e.to_string())?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let verdict = runtime
        .block_on(crate::async_runtime::heap_future(|| {
            verifier.cas_verification_add(rmcp::handler::server::wrapper::Parameters(request))
        }))
        .map_err(|e| e.to_string())?;
    if verdict.is_error == Some(true) {
        return Err(format!("verdict refused: {verdict:?}"));
    }
    let recorded = cas_store::get_verification_for_dispatch(&core.cas_root, &dispatch.id)
        .map_err(|e| e.to_string())?.ok_or("recorded verifier verdict missing")?;
    let evidence_hold = verdict.structured_content.as_ref().and_then(|data| data["evidence_hold"].as_str());
    let held = (recorded.status != VerificationStatus::Approved).then(|| if refused {
        format!("Automatic verifier recorded an infrastructure ERROR, not a code verdict: {}. {}", recorded.summary, direct_verdict(dispatch))
    } else if let Some(retry) = evidence_hold {
        format!("Automatic verifier stopped at owed epic QA evidence: {retry}")
    } else {
        format!("Automatic verifier recorded {}: {}. Findings: {}. The close stays held; answer or resolve this exact verdict on dispatch {}.",
            recorded.status, recorded.summary, serde_json::to_string(&recorded.issues).unwrap_or_default(), dispatch.id)
    });
    // A candidate verdict continues or holds its merge and notifies there.
    // A close dispatch's approval resumes its close; anything else needs
    // the owner, who would otherwise never see this daemon-recorded verdict.
    // A refusal holds either kind until the supervisor records the verdict.
    if let Some(held) = held
        && !verdict.structured_content.as_ref().is_some_and(|data| data["repeat_review_held"].as_bool() == Some(true))
        && (refused || candidate_for_dispatch(&core.cas_root, dispatch)?.is_none())
    {
        attention(core, dispatch, &held)?;
    }
    Ok(())
}

/// The provider's safety filter refused the review prompt itself (GH #2141,
/// Codex `exec`). It only decides that the run is infrastructure; it never
/// becomes a code verdict. Supervisor and worker turns share the matcher.
pub use cas_delivery::provider_refusal::PROVIDER_POLICY_REFUSAL;
pub const PROVIDER_POLICY_CODE: &str = "verifier_provider_policy";
const ACCOUNTS_EXHAUSTED_CODE: &str = "verifier_accounts_exhausted";

pub fn waiting_on_exhausted_accounts(verdict: &Verification) -> bool {
    verdict.status == VerificationStatus::SupervisorCall
        && refusal_code(&verdict.summary) == ACCOUNTS_EXHAUSTED_CODE
}

fn provider_policy_refusal(output: &[u8]) -> bool {
    String::from_utf8_lossy(output).lines()
        .any(|line| line.trim_start().starts_with("ERROR:")
            && cas_delivery::provider_refusal::is_provider_policy_refusal(line))
}

/// The final eight lines within a 2 KiB window, redacted. The full output
/// stays on disk, so an echoed prompt cannot flood the owner's notice.
fn tail(bytes: &[u8]) -> String {
    let window = String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(2048)..]);
    let mut lines = window.lines().rev().take(8).collect::<Vec<_>>();
    lines.reverse();
    let tail = crate::tools::service::agent_search_system::system::redact_known_credentials(
        &lines.join("\n"),
    );
    if tail.trim().is_empty() { "(empty)".into() } else { tail }
}

enum AgyEnvelope {
    Success(String),
    Error(String),
    IncompleteStream,
}

fn agy_envelope(bytes: &[u8]) -> Option<AgyEnvelope> {
    let object = last_json_object(bytes)?;
    if let Some(event) = object.get("event").and_then(serde_json::Value::as_str) {
        if event == "result" {
            let result = object.get("result")?.as_object()?;
            let status = result.get("status").and_then(serde_json::Value::as_str)?;
            if status == "ERROR" {
                let detail = result
                    .get("error")
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("agy result reported status ERROR");
                return Some(AgyEnvelope::Error(detail.to_string()));
            }
            if status == "SUCCESS" {
                let response = result.get("response").and_then(serde_json::Value::as_str)?;
                return Some(AgyEnvelope::Success(response.to_string()));
            }
        }
        if matches!(event, "init" | "step_update") {
            return Some(AgyEnvelope::IncompleteStream);
        }
        return None;
    }
    if object.contains_key("conversation_id")
        && let Some(status) = object.get("status").and_then(serde_json::Value::as_str)
    {
        if status == "ERROR" {
            let detail = object
                .get("error")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("agy result reported status ERROR");
            return Some(AgyEnvelope::Error(detail.to_string()));
        }
        if status == "SUCCESS"
            && let Some(response) = object.get("response").and_then(serde_json::Value::as_str)
        {
            return Some(AgyEnvelope::Success(response.to_string()));
        }
    }
    None
}

fn last_json_object(bytes: &[u8]) -> Option<serde_json::Map<String, serde_json::Value>> {
    let mut found = None;
    let mut start = 0;
    while let Some(offset) = bytes[start..].iter().position(|byte| *byte == b'{') {
        let at = start + offset;
        let mut stream = serde_json::Deserializer::from_slice(&bytes[at..])
            .into_iter::<serde_json::Map<String, serde_json::Value>>();
        match stream.next() {
            Some(Ok(object)) => {
                found = Some(object);
                start = at + stream.byte_offset();
            }
            _ => start = at + 1,
        }
    }
    found
}

/// The last top-level JSON object a harness printed, unwrapping an Antigravity
/// (`agy`) `stream-json` or `json` result envelope when present.
fn final_json_object(bytes: &[u8]) -> Option<serde_json::Map<String, serde_json::Value>> {
    match agy_envelope(bytes) {
        Some(AgyEnvelope::Success(response)) => last_json_object(response.as_bytes()),
        Some(AgyEnvelope::Error(_) | AgyEnvelope::IncompleteStream) => None,
        None => last_json_object(bytes),
    }
}

// gate[N-16 notice]: Automatic verifier could not start
pub fn attention(
    core: &CasCore,
    dispatch: &VerificationDispatch,
    detail: &str,
) -> Result<(), String> {
    notice(core, dispatch, detail, &format!("{}:{detail}", dispatch.id), "decision", None)
}

/// Notifies the owner once per `occurrence`, whatever the `delivery_status`.
/// `reason` is the hold's machine reason: the store classifier decides from it
/// whether the notice wakes the supervisor or is readable state.
pub fn notice(
    core: &CasCore,
    dispatch: &VerificationDispatch,
    detail: &str,
    occurrence: &str,
    delivery_status: &str,
    reason: Option<&str>,
) -> Result<(), String> {
    let rows = core
        .open_agent_store()
        .map_err(|e| e.to_string())?
        .list(None)
        .map_err(|e| e.to_string())?;
    let recipient = crate::supervisor_notices::resolve(&rows, Some(&dispatch.owner_agent_id), None);
    crate::supervisor_notices::enqueue_once(
        &core.cas_root,
        &recipient,
        "premerge_verification",
        &format!(
            "Task {} dispatch {}: {detail}",
            dispatch.task_id, dispatch.id
        ),
        occurrence,
        Some(serde_json::json!({"task_id":dispatch.task_id, "dispatch_id":dispatch.id,
            "delivery_status":delivery_status, "reason":reason})),
    )
    .map_err(|e| e.to_string())
}

/// Only the crown holder merges to the default branch (G-177). An approval that
/// completes on another supervisor's machine asks the holder instead of
/// attempting the merge: one durable peer message per dispatch and holder,
/// whichever live supervisor `actor` sends it. `None` when the merge is this
/// supervisor's to make. `Ok` names the holder asked.
fn hand_to_crown_holder(
    core: &CasCore,
    dispatch: &VerificationDispatch,
    actor: &str,
    candidate: &Candidate,
) -> Option<Result<String, String>> {
    use crate::cloud::peer_mailbox::{MERGE_READY_KEY_PREFIX, PeerScope, PeerSend, attach_message_intent, enqueue_feedback};
    let git = crate::worktree::GitOperations::new(candidate.repository.clone());
    if !crate::tools::core::workflow::worktree_ops::merge_target::lead_only_branch(&git, &candidate.target_branch) {
        return None;
    }
    let holder = crate::cloud::crown::other_holder(&core.cas_root, actor)?;
    let label = format!("{}@{}", holder.name, holder.machine);
    let ask = || -> Result<(), String> {
        let body = format!(
            "Pre-merge verification approved task {task} on {machine}. Merge branch {branch} at {tip} into {target}: factory action=worktree_merge id={branch} task_id={task}.",
            task = dispatch.task_id, machine = holder.machine, branch = candidate.source_branch,
            tip = candidate.source_sha, target = candidate.target_branch,
        );
        enqueue_feedback(&core.cas_root, PeerSend {
            project_id: crate::cloud::resolve_canonical_id(&core.cas_root).ok_or("project has no canonical id")?,
            sender_agent_id: actor.to_string(),
            recipient_agent_id: holder.agent_id.clone(),
            body: attach_message_intent(&body, Some("ready"), false)?,
            summary: Some(format!("Approved delivery ready to merge: {}", dispatch.task_id)),
            in_reply_to: None,
            dedupe_key: format!("{MERGE_READY_KEY_PREFIX}{}:{}", dispatch.task_id, dispatch.id),
            scope: PeerScope::Project,
            recipient_project_id: None,
        }, &label).map(|_| ()).map_err(|error| error.to_string())
    };
    Some(ask().map(|()| label.clone()).map_err(|error| format!("{label}: {error}")))
}

/// cas-89f0: the supervisor an approved merge runs as. A context respawn can
/// retire the owner while its review runs (Dec 16, 11:33 AM ET: G-113 refused
/// the merge although the respawned supervisor was live). The dispatch records
/// the owner's factory session and machine when it takes the dispatch; only
/// that binding is trusted. The owner runs the merge while it is live (status
/// and heartbeat, as G-113 checks it) in that session on that machine; else
/// the newest live supervisor of exactly that binding, preferring the owner's
/// name. A dispatch with no recorded session runs as its live owner. `Err` is
/// the G-113 refusal when no such supervisor is live.
fn merge_executor(root: &Path, dispatch: &VerificationDispatch) -> Result<String, String> {
    use crate::supervisor_notices::is_live;
    let owner_id = dispatch.owner_agent_id.as_str();
    let Some(agents) = crate::store::open_agent_store(root).ok().and_then(|agents| agents.list(None).ok()) else {
        return Ok(owner_id.to_string());
    };
    let session = dispatch.owner_factory_session.as_deref();
    let bound = |agent: &cas_types::Agent| is_live(agent)
        && session.is_none_or(|session| agent.factory_session.as_deref() == Some(session)
            && agent.machine_id == dispatch.owner_machine_id);
    let owner = agents.iter().find(|agent| agent.id == owner_id);
    if owner.is_some_and(bound) {
        return Ok(owner_id.to_string());
    }
    let refusal = |scope: &str| crate::gates::tag("G-113", format!(
        "Approved merges run as a live registered supervisor; owner {owner_id} is not live{scope}"));
    let Some(session) = session else { return Err(refusal("")) };
    agents.iter()
        .filter(|&agent| bound(agent))
        .max_by_key(|agent| (owner.is_some_and(|owner| owner.name == agent.name), agent.registered_at))
        .map(|successor| successor.id.clone())
        .ok_or_else(|| refusal(&format!(" in factory session {session}, which has no live supervisor")))
}

/// cas-6eb5: once the task's delivery anchor advances past an approved
/// candidate's tip, retire the stale approval and any armed CI-retry for that
/// superseded tip, emit one notice naming the superseded tip, and never
/// attempt a merge or claim "The approval stands".
pub(super) fn retire_superseded_approval(
    core: &CasCore,
    dispatch: &VerificationDispatch,
    candidate: &Candidate,
) -> Option<String> {
    let task = core.open_task_store().ok()?.get(&dispatch.task_id).ok()?;
    let current_anchor = task.deliverables.factory_branch_anchor.as_deref()?;
    if !crate::factory_ci_retry::tip_superseded_by_anchor(
        Some(&candidate.repository),
        &task,
        &candidate.source_sha,
        current_anchor,
    ) {
        return None;
    }
    Some(crate::factory_ci_retry::retire_superseded_approved_dispatch(
        &core.cas_root,
        dispatch,
        &candidate.source_sha,
        current_anchor,
    ))
}

pub(super) fn retire_superseded_approval_for_dispatch(
    core: &CasCore,
    dispatch: &VerificationDispatch,
) -> Result<Option<String>, String> {
    let Some(candidate) = candidate_for_dispatch(&core.cas_root, dispatch)? else {
        return Ok(None);
    };
    Ok(retire_superseded_approval(core, dispatch, &candidate))
}

pub async fn approved(
    core: &CasCore,
    dispatch: &VerificationDispatch,
) -> Result<String, McpError> {
    let candidate = candidate_for_dispatch(&core.cas_root, dispatch)
        .map_err(fail)?
        .ok_or_else(|| fail("approved candidate missing"))?;
    if let Some(superseded) = retire_superseded_approval(core, dispatch, &candidate) {
        return Ok(superseded);
    }
    if let Some(retired) = notify_retired(core, dispatch) {
        return Ok(retired);
    }
    let executor = match merge_executor(&core.cas_root, dispatch) {
        Ok(executor) => executor,
        Err(refusal) => return refused(core, dispatch, &candidate, None, &refusal),
    };
    if let Some(handed) = hand_to_crown_holder(core, dispatch, &executor, &candidate) {
        return match handed {
            Ok(holder) => approval_receipt(core, dispatch, &executor, true,
                format!("Approved; {holder} holds the project crown and was asked to merge it.")),
            Err(error) => {
                let detail = format!("Approved; the crown holder could not be asked to merge it: {error}");
                attention(core, dispatch, &detail).map_err(fail)?;
                Ok(detail)
            }
        };
    }
    let owner = CasCore::with_daemon(core.cas_root.clone(), None, core.daemon.clone());
    owner.bind_agent_identity(executor.clone(), crate::AgentIdentitySource::ServerInternal)?;
    let _phase = crate::tools::service::mutation_receipt::phase("verification_auto_merge");
    let result = crate::async_runtime::heap_future(|| {
        owner.worktree_merge(
            &candidate.source_branch,
            false,
            Some(&dispatch.task_id),
            held_allows_trunk(&core.cas_root, &dispatch.task_id),
            Some(false),
            false,
            None,
        )
    })
    .await;
    let landed = matches!(&result, Ok(result) if result.is_error != Some(true));
    let detail = match result {
        // cas-25ad: a crown taken from a holder that was not live says so.
        Ok(result) if result.is_error != Some(true) => match result
            .structured_content
            .as_ref()
            .and_then(|content| content["crown_takeover"].as_str())
        {
            Some(takeover) => format!("Approved; the merge continued automatically.\n{takeover}"),
            None => "Approved; the merge continued automatically.".to_string(),
        },
        Err(error) if error.message.contains("TRAIN MERGE ACTIVE") => {
            "Approved; the train queue continues this merge.".to_string()
        }
        other => {
            if let Some(superseded) = retire_superseded_approval(core, dispatch, &candidate) {
                return Ok(superseded);
            }
            // cas-e4d3: this merge attempt retired the approval (a replacement
            // review, or a conflict that returned the delivery to its worker).
            // The approval no longer stands; say what retired it.
            if let Some(retired) = notify_retired(core, dispatch) {
                return Ok(retired);
            }
            let detail = format!("Approved; automatic merge held: {other:?}");
            let reason = other.as_ref().err().and_then(|error| error.data.as_ref())
                .and_then(|data| data["reason"].as_str());
            if let Some(reason) = reason.filter(|reason| crate::supervisor_notices::hold_continues_automatically(reason)) {
                notice(core, dispatch, &detail, &format!("{}:approved", dispatch.id), "approved", Some(reason)).map_err(fail)?;
                return Ok(detail);
            }
            // GH #2837: any other outcome refused the merge. A Debug dump in an
            // "Approved" verification notice read as success for 45 minutes;
            // report it as the manual merge does, refusal first.
            let refusal = match &other {
                Err(error) => error.message.to_string(),
                Ok(result) => result.content.iter().filter_map(|block| block.as_text())
                    .map(|text| text.text.as_str()).collect::<Vec<_>>().join("\n"),
            };
            return refused(core, dispatch, &candidate, Some(executor.as_str()), &refusal);
        }
    };
    // GH #2365: this merge runs from the verdict, inside no supervisor tool
    // call, so no merge receipt reports it. Its landing opens the supervisor's
    // next step (promotion, notes, dependents): one wake per dispatch.
    if landed {
        let current = core.open_task_store().ok().and_then(|tasks| tasks.get(&dispatch.task_id).ok());
        let status = current.as_ref().map_or_else(|| "unknown".to_string(), |task| task.status.to_string());
        let occurrence = current.as_ref().and_then(crate::supervisor_notices::merge_outcome_occurrence)
            .unwrap_or_else(|| format!("automatic-approval:{}", dispatch.id));
        let woke = crate::supervisor_notices::publish_merge_outcome(&core.cas_root, Some(&executor),
            &format!("Task {} dispatch {}: approved; the merge landed automatically and the task status is now `{status}`.",
                dispatch.task_id, dispatch.id),
            &occurrence, serde_json::json!({"task_id":dispatch.task_id, "dispatch_id":dispatch.id, "task_status":status,
                "landed":true, "requested_by":dispatch.requester_agent_id, "executed_by":executor}));
        if let Err(error) = woke {
            tracing::warn!(task = %dispatch.task_id, %error, "automatic merge landed; supervisor wake not recorded");
        }
    }
    approval_receipt(core, dispatch, &executor, false, detail)
}

/// Reports a refused approved merge as the manual merge does, refusal first.
/// `executor` is the supervisor that attempted it; `None` when none could.
fn refused(core: &CasCore, dispatch: &VerificationDispatch, candidate: &Candidate, executor: Option<&str>,
    refusal: &str) -> Result<String, McpError> {
    if let Some(superseded) = retire_superseded_approval(core, dispatch, candidate) {
        return Ok(superseded);
    }
    if let Some(retired) = notify_retired(core, dispatch) {
        return Ok(retired);
    }
    let status = core.open_task_store().ok().and_then(|tasks| tasks.get(&dispatch.task_id).ok())
        .map_or_else(|| "unknown".to_string(), |task| task.status.to_string());
    let detail = format!("Merge refused for {branch} after dispatch {} approved it; task status now `{status}`. \
        Refusal: {refusal}. The approval stands: resolve the refusal, then retry {}factory action=worktree_merge id={branch} task_id={}.",
        dispatch.id, crate::tools::core::guidance::supervisor_prefix(), dispatch.task_id,
        branch = candidate.source_branch);
    crate::supervisor_notices::publish_merge_outcome(&core.cas_root, Some(executor.unwrap_or(dispatch.owner_agent_id.as_str())), &detail,
        &format!("automatic-approval:{}:{refusal}", dispatch.id),
        serde_json::json!({"task_id":dispatch.task_id, "dispatch_id":dispatch.id, "task_status":status, "refusal":refusal,
            "requested_by":dispatch.requester_agent_id, "executed_by":executor}))
        .map_err(fail)?;
    Ok(detail)
}

/// A readable receipt without a prompt; a landed merge already woke the supervisor.
/// It names the review's requester and `actor`: `handed_off_by` when it asked
/// the crown holder to merge, else `executed_by`. Each step keeps its own
/// receipt per dispatch, so a hand-off a later local merge follows shows both.
fn approval_receipt(core: &CasCore, dispatch: &VerificationDispatch, actor: &str, handed_off: bool, detail: String)
    -> Result<String, McpError> {
    let (attribution, step) = if handed_off { ("handed_off_by", "handed-off") } else { ("executed_by", "approved") };
    let queue = crate::store::open_supervisor_queue_store(&core.cas_root).map_err(fail)?;
    let mut payload = serde_json::json!({"task_id":dispatch.task_id,"dispatch_id":dispatch.id,"detail":detail,
        "requested_by":dispatch.requester_agent_id});
    payload[attribution] = serde_json::json!(actor);
    let notification = queue.notify_idempotent(actor, "verification_approved", &payload.to_string(),
        cas_store::NotificationPriority::Normal, &format!("automatic-verifier-{step}:{}", dispatch.id)).map_err(fail)?;
    let id = match notification {
        cas_store::NotifyIdempotentResult::Created(id)
        | cas_store::NotifyIdempotentResult::AlreadyExists { id, .. } => id,
    };
    queue.mark_prompt_delivered(id).map_err(fail)?;
    Ok(detail)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_dispatch(id: &str, task_id: &str) -> VerificationDispatch {
        let now = chrono::Utc::now();
        VerificationDispatch {
            id: id.into(),
            task_id: task_id.into(),
            receipt_id: None,
            delivery_transaction_id: None,
            repository: None,
            requester_agent_id: "worker".into(),
            owner_agent_id: "owner".into(),
            owner_factory_session: None,
            owner_machine_id: None,
            verifier_agent_id: None,
            capability_id: None,
            state: cas_types::VerificationDispatchState::Pending,
            requested_at: now,
            deadline_at: now + chrono::Duration::minutes(10),
            resolved_at: None,
            recovery_action: Default::default(),
        }
    }

    #[test]
    fn a_reviewer_model_in_settings_runs_the_next_review_cas_010f0() {
        use cas_mux::SupervisorCli::{Agy, Claude, Codex};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(
            root.join("config.toml"),
            "[llm]\nmodel = \"claude-opus-5\"\n[llm.reviewer]\nmodel = \"claude-nova-7\"\nreasoning_effort = \"low\"\n",
        )
        .unwrap();
        let reviewer = reviewer_settings(root).unwrap();
        assert_eq!(
            reviewer_first(reviewer_cli(&reviewer).unwrap(), verifier_order(Codex).to_vec()),
            [Claude, Codex, Agy],
            "the configured reviewer goes first even on a Codex delivery"
        );
        let stock = cas_factory::reviewer_recipe_for_cli(Codex).unwrap();
        assert_eq!(verifier_recipe(&reviewer, Codex).unwrap(), *stock);

        let env = LaunchEnvironment { executable: "claude".into(), set: Vec::new(), remove: Vec::new() };
        let prompt = root.join("prompt.txt");
        let output = root.join("verdict.json");
        let dispatch = fixture_dispatch("vdispatch-nova", "cas-010f0");
        let built = command(root, &dispatch, &env, root, &prompt, &output, Claude, None, None).unwrap();
        let args: Vec<_> = built.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
        assert_eq!(args[..5], ["-p", "--model", "claude-nova-7", "--effort", "low"]);

        let gateway = cas_mux::gateway::VerifierTransport::new_for_test(
            "http://127.0.0.1:8317".into(), "k".into(), vec![stock.model.clone()],
        );
        let Err(LaunchFailure::Environment(refused)) = launch_gateway(&reviewer, Codex, &gateway, &HashMap::new(), None) else {
            panic!("an unserved reviewer model must refuse, not fall back");
        };
        assert!(refused.contains("claude-nova-7") && refused.contains("llm.reviewer.model"), "{refused}");
    }

    #[test]
    fn agy_verifier_order_recipe_and_command_contract_cas_3c8b() {
        use cas_mux::SupervisorCli::{Agy, Claude, Codex, Grok, OpenCode};
        assert_eq!(verifier_order(Agy), [Agy, Claude, Codex]);
        assert_eq!(verifier_order(Codex), [Codex, Claude, Agy]);
        assert_eq!(verifier_order(Claude), [Claude, Codex, Agy]);
        assert_eq!(verifier_order(Grok), [Claude, Codex, Agy]);
        assert_eq!(verifier_order(OpenCode), [Claude, Codex, Agy]);

        let recipe = verifier_recipe(&LlmRoleConfig::default(), Agy).expect("agy_default recipe");
        assert_eq!(recipe.model, "gemini-4-neon-xhigh");

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let worktree = dir.path().join("candidate");
        let state_dir = dir.path().join("agy-state");
        let artifacts_base = dir.path().join("artifacts");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(
            root.join("config.toml"),
            format!("[factory]\nartifacts_root = {:?}\n", artifacts_base.display().to_string()),
        )
        .unwrap();
        let dispatch = fixture_dispatch("vdispatch-agy-1", "cas-3c8b");
        let run_dir = root.join("verification-runs").join(&dispatch.id);
        let attempt_dir = run_dir.join("attempt-1");
        std::fs::create_dir_all(&attempt_dir).unwrap();
        let prompt_file = attempt_dir.join("prompt.txt");
        let output = attempt_dir.join("verdict.json");
        let env = LaunchEnvironment {
            executable: PathBuf::from("/usr/local/bin/agy"),
            set: vec![("PATH".into(), "/usr/local/bin".into())],
            remove: vec!["CAS_ROOT".into()],
        };
        let built = command_with_agy_state(
            &root,
            &dispatch,
            &env,
            &worktree,
            &prompt_file,
            &output,
            Agy,
            None,
            None,
            Some(&state_dir),
        )
        .expect("agy verifier command");

        let args: Vec<String> = built
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(args.windows(2).any(|pair| pair == ["--model", "gemini-4-neon-xhigh"]), "{args:?}");
        assert!(!args.iter().any(|arg| arg == "--effort" || arg.starts_with("--effort=")), "{args:?}");
        assert!(!args.windows(2).any(|pair| pair == ["--mode", "plan"]), "{args:?}");
        assert!(args.iter().any(|arg| arg == "--sandbox"), "{args:?}");
        assert!(args.iter().any(|arg| arg == "--disable-slash-commands"), "{args:?}");
        assert!(args.windows(2).any(|pair| pair == ["--output-format", "stream-json"]), "{args:?}");
        let settings = args
            .windows(2)
            .find(|pair| pair[0] == "--settings")
            .map(|pair| pair[1].as_str())
            .expect("agy settings");
        let parsed_settings: serde_json::Value = serde_json::from_str(settings).unwrap();
        assert!(parsed_settings.get("mcpServers").is_none(), "{parsed_settings}");
        assert_eq!(parsed_settings["permissions"]["allow"], serde_json::json!(["command(*)"]));

        let add_dirs: Vec<&str> = args
            .windows(2)
            .filter(|pair| pair[0] == "--add-dir")
            .map(|pair| pair[1].as_str())
            .collect();
        let expected_artifacts = crate::config::project_factory_artifacts_root(&root, &artifacts_base);
        assert!(add_dirs.contains(&run_dir.to_string_lossy().as_ref()), "{add_dirs:?}");
        assert!(add_dirs.contains(&expected_artifacts.to_string_lossy().as_ref()), "{add_dirs:?}");
        assert_eq!(add_dirs.len(), 2, "nested attempt dir deduplicates under dispatch dir: {add_dirs:?}");

        let prompt_arg = args
            .iter()
            .find(|arg| arg.starts_with("-p="))
            .expect("non-empty -p=<prompt>");
        assert!(prompt_arg.contains(&prompt_file.display().to_string()), "{prompt_arg}");
        assert_ne!(prompt_arg, "-p=");

        let envs: std::collections::HashMap<String, Option<String>> = built
            .get_envs()
            .map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned())))
            .collect();
        for stripped in AGY_COMMON_STRIPPED_ENV.into_iter().chain(AGY_DIRECT_STRIPPED_ENV) {
            assert_eq!(envs.get(stripped), Some(&None), "{stripped} must be removed");
        }
        assert_eq!(envs.get("AGY_CLI_DISABLE_AUTO_UPDATE"), Some(&Some("true".to_string())));

        let trust: serde_json::Value =
            serde_json::from_slice(&std::fs::read(state_dir.join("settings.json")).unwrap()).unwrap();
        let trusted: Vec<&str> = trust["trustedWorkspaces"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect();
        assert!(trusted.contains(&worktree.to_string_lossy().as_ref()), "{trusted:?}");
        let onboarding: serde_json::Value =
            serde_json::from_slice(&std::fs::read(state_dir.join("cache/onboarding.json")).unwrap()).unwrap();
        assert_eq!(onboarding["onboardingComplete"], serde_json::json!(true));

        let gateway = cas_mux::gateway::VerifierTransport::new_for_test(
            "http://127.0.0.1:8317".into(),
            "secret-gateway-token".into(),
            vec![
                "claude-opus-5-6".into(),
                "gpt-6.3-astra".into(),
                "gemini-4-neon".into(),
                "gemini-4-neon-xhigh".into(),
                "gemini-3-flash".into(),
            ],
        );
        let debug = format!("{gateway:?}");
        assert!(!debug.contains("127.0.0.1") && !debug.contains("secret-gateway-token"), "{debug}");

        let agy_gw = command_with_agy_state(
            &root,
            &dispatch,
            &env,
            &worktree,
            &prompt_file,
            &output,
            Agy,
            None,
            Some(&gateway),
            Some(&state_dir),
        )
        .expect("agy gateway verifier command");
        let agy_gw_envs: std::collections::HashMap<String, Option<String>> = agy_gw
            .get_envs()
            .map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned())))
            .collect();
        assert_eq!(agy_gw_envs.get("AGY_LLM_GATEWAY_URL"), Some(&Some("http://127.0.0.1:8317".into())));
        assert_eq!(
            agy_gw_envs.get(cas_pty::gateway_key::AGY_GATEWAY_KEY_ENV),
            Some(&Some("secret-gateway-token".into()))
        );
        assert_eq!(
            agy_gw_envs.get("AGY_LLM_GATEWAY_MODELS"),
            Some(&Some("gemini-4-neon-xhigh,gemini-3-flash,gemini-4-neon".into()))
        );

        let claude_gw = command_with_agy_state(
            &root,
            &dispatch,
            &env,
            &worktree,
            &prompt_file,
            &output,
            Claude,
            None,
            Some(&gateway),
            None,
        )
        .expect("claude gateway verifier command");
        let claude_gw_envs: std::collections::HashMap<String, Option<String>> = claude_gw
            .get_envs()
            .map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned())))
            .collect();
        assert_eq!(claude_gw_envs.get("ANTHROPIC_BASE_URL"), Some(&Some("http://127.0.0.1:8317".into())));
        assert_eq!(claude_gw_envs.get("ANTHROPIC_AUTH_TOKEN"), Some(&Some("secret-gateway-token".into())));
        assert_eq!(
            claude_gw_envs.get("CLAUDE_CONFIG_DIR"),
            Some(&Some(output.with_file_name("claude-home").to_string_lossy().into_owned()))
        );
        for stripped in CLAUDE_GATEWAY_STRIPPED_ENV {
            assert_eq!(claude_gw_envs.get(stripped), Some(&None), "{stripped}");
        }

        let codex_gw_args = gateway.codex_provider_args();
        assert!(codex_gw_args.iter().any(|arg| arg == r#"model_provider="cas_gateway""#), "{codex_gw_args:?}");
        assert!(
            codex_gw_args.iter().any(|arg| arg.contains("CAS_GATEWAY_API_KEY") && !arg.contains("secret-gateway-token")),
            "{codex_gw_args:?}"
        );
    }

    #[test]
    fn agy_verdict_extraction_and_failover_classification_cas_3c8b() {
        let verdict_json = r#"{"status":"approved","summary":"All criteria met","confidence":0.95,"files_reviewed":"automatic.rs","issues":"[]"}"#;
        let stream_bare = format!(
            "{{\"event\":\"init\",\"conversation_id\":\"c1\",\"init\":{{}}}}\n\
             {{\"event\":\"step_update\",\"step_update\":{{\"step_index\":1}}}}\n\
             {{\"event\":\"result\",\"result\":{{\"conversation_id\":\"c1\",\"status\":\"SUCCESS\",\"response\":{}}}}}\n",
            serde_json::to_string(&format!("{verdict_json}\n")).unwrap()
        );
        let parsed = final_json_object(stream_bare.as_bytes()).expect("stream-json bare verdict");
        assert_eq!(parsed["status"], "approved");
        assert_eq!(parsed["summary"], "All criteria met");

        let stream_fenced = format!(
            "{{\"event\":\"result\",\"result\":{{\"conversation_id\":\"c2\",\"status\":\"SUCCESS\",\"response\":{}}}}}\n",
            serde_json::to_string(&format!("Review finished.\n\n```json\n{verdict_json}\n```\n")).unwrap()
        );
        let parsed = final_json_object(stream_fenced.as_bytes()).expect("stream-json fenced verdict");
        assert_eq!(parsed["status"], "approved");

        let plain_text = format!("Verdict:\n```json\n{verdict_json}\n```\n");
        let parsed = final_json_object(plain_text.as_bytes()).expect("plain text verdict");
        assert_eq!(parsed["status"], "approved");

        let stream_error = r#"{"event":"result","result":{"conversation_id":"c3","status":"ERROR","response":"","error":"RESOURCE_EXHAUSTED: weekly limit reached"}}"#;
        assert!(final_json_object(stream_error.as_bytes()).is_none());

        let stream_empty = r#"{"event":"result","result":{"conversation_id":"c4","status":"SUCCESS","response":"","denied_actions":[{"action":"command"}]}}"#;
        assert!(final_json_object(stream_empty.as_bytes()).is_none());

        let truncated = r#"{"event":"step_update","step_update":{"step_index":1,"state":"ACTIVE"}}"#;
        assert!(final_json_object(truncated.as_bytes()).is_none());

        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            let output = |code: i32, stdout: &str, stderr: &str| std::process::Output {
                status: std::process::ExitStatus::from_raw(code << 8),
                stdout: stdout.as_bytes().to_vec(),
                stderr: stderr.as_bytes().to_vec(),
            };
            assert!(matches!(
                agy_failover_refusal(&output(1, stream_error, "")),
                Some(AgyRefusal::Quota(_))
            ));
            assert!(matches!(
                agy_failover_refusal(&output(0, stream_error, "")),
                Some(AgyRefusal::Quota(_))
            ));
            assert!(matches!(
                agy_failover_refusal(&output(1, "", "Error: Please sign in to Antigravity")),
                Some(AgyRefusal::Auth(_))
            ));
            let unrelated_step = "{\"event\":\"step_update\",\"step_update\":{\"output\":\"quota_refusal helper\"}}\n";
            assert_eq!(
                agy_failover_refusal(&output(1, unrelated_step, "internal server error")),
                None
            );
            assert_eq!(agy_failover_refusal(&output(0, &stream_bare, "")), None);
        }
    }

    /// cas-df20e: daemon pre-merge verifier backend selection orders by live
    /// quota headroom (skipping exhausted or hub-cooled-down providers),
    /// breaks ties by reset proximity then delivery harness, and falls back to
    /// static `verifier_order` when hub quota is off or unreachable.
    #[test]
    fn quota_aware_verifier_order_prefers_highest_headroom_and_skips_exhausted_or_cooldown_cas_df20e() {
        use crate::account_registry::UsageWindow;
        use crate::provider_quota::{
            HubAccountQuotaInput, ProviderQuotaSnapshot, ProviderQuotaSource, QuotaProvider,
            score_hub_accounts,
        };
        use cas_mux::SupervisorCli::{Agy, Claude, Codex};

        let now = chrono::Utc::now();
        let entry = |provider, used, reset_hours, cooldown: Option<chrono::DateTime<chrono::Utc>>, model_cd: Vec<(&str, chrono::DateTime<chrono::Utc>)>| {
            HubAccountQuotaInput {
                provider,
                routable: true,
                disabled: false,
                cooldown_until: cooldown,
                model_cooldowns: model_cd.into_iter().map(|(m, u)| (m.to_string(), u)).collect(),
                windows: vec![UsageWindow {
                    name: "weekly".into(),
                    used_percent: Some(used),
                    resets_at: Some(now + chrono::Duration::hours(reset_hours)),
                }],
                observed_at: Some(now),
                source: ProviderQuotaSource::Hub,
            }
        };

        // Claude delivery: Agy has most headroom (80% left), Codex 45%, Claude 15% -> Agy first!
        let agy_best = score_hub_accounts(
            &[
                entry(QuotaProvider::Claude, 85.0, 24, None, vec![]),
                entry(QuotaProvider::Codex, 55.0, 24, None, vec![]),
                entry(QuotaProvider::Agy, 20.0, 24, None, vec![]),
            ],
            90,
            now,
        );
        let (ordered, excluded) = quota_aware_verifier_order(&LlmRoleConfig::default(), Claude, Some(&agy_best), now);
        assert_eq!(ordered, vec![Agy, Codex, Claude]);
        assert!(excluded.is_empty(), "{excluded:?}");

        // Exhausted Codex (92%) + Agy model cooldown on gemini-4-neon-xhigh -> only Claude eligible.
        let only_claude = score_hub_accounts(
            &[
                entry(QuotaProvider::Claude, 30.0, 24, None, vec![]),
                entry(QuotaProvider::Codex, 92.0, 12, None, vec![]),
                entry(
                    QuotaProvider::Agy,
                    10.0,
                    24,
                    None,
                    vec![("gemini-4-neon", now + chrono::Duration::minutes(20))],
                ),
            ],
            90,
            now,
        );
        let (ordered, excluded) = quota_aware_verifier_order(&LlmRoleConfig::default(), Codex, Some(&only_claude), now);
        assert_eq!(ordered, vec![Claude]);
        assert_eq!(excluded.len(), 2, "{excluded:?}");
        assert!(excluded.iter().any(|(cli, _)| *cli == Codex));
        assert!(excluded.iter().any(|(cli, _)| *cli == Agy));

        // Equal headroom tie breaks by sooner reset (Codex resets in 2h vs Claude 48h).
        let tie_reset = score_hub_accounts(
            &[
                entry(QuotaProvider::Claude, 40.0, 48, None, vec![]),
                entry(QuotaProvider::Codex, 40.0, 2, None, vec![]),
                entry(QuotaProvider::Agy, 60.0, 1, None, vec![]),
            ],
            90,
            now,
        );
        let (ordered, _) = quota_aware_verifier_order(&LlmRoleConfig::default(), Claude, Some(&tie_reset), now);
        assert_eq!(ordered, vec![Codex, Claude, Agy]);

        // Strict weak ordering: 50.00%, 50.04%, 50.08% with increasing resets
        // must sort transitively (50.08% > 50.00% == 50.04% broken by reset)
        // regardless of input delivery permutation.
        let transitive = score_hub_accounts(
            &[
                entry(QuotaProvider::Claude, 50.00, 1, None, vec![]),
                entry(QuotaProvider::Codex, 49.96, 2, None, vec![]),
                entry(QuotaProvider::Agy, 49.92, 3, None, vec![]),
            ],
            90,
            now,
        );
        for delivery in [Claude, Codex, Agy] {
            let (ordered, _) = quota_aware_verifier_order(&LlmRoleConfig::default(), delivery, Some(&transitive), now);
            assert_eq!(ordered, vec![Agy, Claude, Codex], "{delivery:?}");
        }

        // All three exhausted / in cooldown -> empty ordered list; launch_gateway reports exhausted.
        let all_spent = score_hub_accounts(
            &[
                entry(QuotaProvider::Claude, 95.0, 24, None, vec![]),
                entry(QuotaProvider::Codex, 91.0, 24, None, vec![]),
                entry(QuotaProvider::Agy, 10.0, 24, Some(now + chrono::Duration::minutes(10)), vec![]),
            ],
            90,
            now,
        );
        let (ordered, excluded) = quota_aware_verifier_order(&LlmRoleConfig::default(), Claude, Some(&all_spent), now);
        assert!(ordered.is_empty());
        assert_eq!(excluded.len(), 3);
        let gateway = cas_mux::gateway::VerifierTransport::new_for_test(
            "http://127.0.0.1:8317".into(),
            "k".into(),
            vec!["claude-opus-5-6".into(), "gpt-6.3-astra".into(), "gemini-4-neon-xhigh".into()],
        );
        let err = launch_gateway(&LlmRoleConfig::default(), Claude, &gateway, &HashMap::new(), Some(&all_spent))
            .err()
            .expect("all-exhausted gateway verifier must fail");
        assert!(matches!(err, LaunchFailure::Accounts { exhausted: true, .. }));

        // Off or Unreachable hub quota falls back to static delivery-based order.
        for fallback in [
            None,
            Some(ProviderQuotaSnapshot::off(90)),
            Some(ProviderQuotaSnapshot::unreachable(90, "down".into(), None)),
        ] {
            let (ordered, excluded) = quota_aware_verifier_order(&LlmRoleConfig::default(), Codex, fallback.as_ref(), now);
            assert_eq!(ordered, vec![Codex, Claude, Agy]);
            assert!(excluded.is_empty());
        }

        // cas-bd5e0: direct mode (`gateway = None`) MUST NOT consult hub
        // provider quota even when `[factory.gateway] dashboard` is set.
        assert!(
            verifier_live_quota_with(None, || {
                panic!("direct-mode verification must never read hub provider quota")
            })
            .is_none()
        );
        assert!(
            verifier_live_quota_with(Some(&gateway), || all_spent.clone())
                .is_some_and(|snap| snap.is_ok())
        );

        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        env.remove(cas_mux::gateway::ROUTE_ENV);
        let project = tempfile::tempdir().unwrap();
        let root = project.path().join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(env.home().join(".cas")).unwrap();
        std::fs::write(
            env.home().join(".cas/config.toml"),
            "[factory.gateway]\nenabled = false\ndashboard = \"http://127.0.0.1:18317\"\ndashboard_key_file = \"/tmp/key\"\n",
        )
        .unwrap();
        let resolved_global_off = cas_mux::gateway::resolve_for_verifier(&root).unwrap();
        assert!(resolved_global_off.is_none());
        assert!(
            verifier_live_quota_with(resolved_global_off.as_ref(), || {
                panic!("enabled=false with dashboard must not read hub quota")
            })
            .is_none()
        );

        // Project `enabled = false` overriding user `enabled = true` also stays in direct mode.
        std::fs::write(
            env.home().join(".cas/config.toml"),
            "[factory.gateway]\nenabled = true\nendpoint = \"http://127.0.0.1:18317\"\nkey_file = \"/tmp/key\"\ndashboard = \"http://127.0.0.1:18317\"\ndashboard_key_file = \"/tmp/key\"\n",
        )
        .unwrap();
        std::fs::write(
            root.join("config.toml"),
            "[factory.gateway]\nenabled = false\n",
        )
        .unwrap();
        let resolved_project_off = cas_mux::gateway::resolve_for_verifier(&root).unwrap();
        assert!(resolved_project_off.is_none());
        assert!(
            verifier_live_quota_with(resolved_project_off.as_ref(), || {
                panic!("project enabled=false override must not read hub quota")
            })
            .is_none()
        );
    }

    /// cas-0a65: automatic daemon verifier derives `verification_type` from the
    /// dispatched task's `TaskType` (`VerificationType::Epic` for epics,
    /// `VerificationType::Task` otherwise) instead of hardcoding `"task"`,
    /// allowing epic close to succeed without opening a duplicate dispatch.
    #[cfg(unix)]
    #[test]
    fn automatic_verifier_derives_verification_type_from_task_type_and_satisfies_epic_close_cas_0a65()
    {
        use std::os::unix::process::ExitStatusExt;
        use cas_types::{
            Agent, AgentRole, Dependency, DependencyType, TaskRisk, TaskStatus, TaskType,
            VerificationType,
        };

        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let bare = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let run_git = |cwd: &Path, args: &[&str]| {
            let status = Command::new("git")
                .args(args)
                .current_dir(cwd)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@test")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@test")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .status()
                .expect("git");
            assert!(status.success(), "git {args:?} failed");
        };
        run_git(bare.path(), &["init", "-q", "--bare"]);
        run_git(repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("seed.txt"), "seed\n").unwrap();
        run_git(repo, &["add", "seed.txt"]);
        run_git(repo, &["commit", "-q", "-m", "seed"]);
        run_git(repo, &["remote", "add", "origin", bare.path().to_str().unwrap()]);
        run_git(repo, &["push", "-q", "origin", "main"]);
        run_git(repo, &["checkout", "-q", "-b", "factory/alpha"]);
        std::fs::write(repo.join("delivery.rs"), "// shipped\n").unwrap();
        run_git(repo, &["add", "delivery.rs"]);
        run_git(repo, &["commit", "-q", "-m", "feat: delivery"]);
        let anchor = String::from_utf8(
            Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(repo)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_string();
        run_git(repo, &["checkout", "-q", "main"]);
        run_git(repo, &["merge", "-q", "--no-ff", "-m", "ship alpha", "factory/alpha"]);
        run_git(repo, &["push", "-q", "origin", "main"]);
        run_git(repo, &["branch", "-D", "factory/alpha"]);

        let cas_dir = repo.join(".cas");
        std::fs::create_dir_all(&cas_dir).unwrap();
        std::fs::write(
            cas_dir.join("config.toml"),
            "[project]\ncanonical_id = \"cas-0a65-fixture\"\n[verification]\nenabled = true\n",
        )
        .unwrap();
        let cas_dir = crate::store::init_cas_dir(repo).unwrap();
        env.set("CAS_ROOT", &cas_dir);
        env.set("XDG_CONFIG_HOME", env.home().join(".config"));
        let tasks = crate::store::open_task_store(&cas_dir).unwrap();
        let agents = crate::store::open_agent_store(&cas_dir).unwrap();

        let supervisor_id = "cas-0a65-supervisor";
        let mut supervisor =
            Agent::new_with_role(supervisor_id.into(), "live-sup".into(), AgentRole::Supervisor);
        supervisor.pid = Some(std::process::id());
        crate::daemon::stamp_pid_fingerprint(&mut supervisor, std::process::id());
        agents.register(&supervisor).unwrap();

        let core = CasCore::with_daemon(cas_dir.clone(), None, None);
        core.bind_agent_identity(
            supervisor_id.into(),
            crate::AgentIdentitySource::ServerInternal,
        )
        .unwrap();

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dispatch_count = |task_id: &str| -> i64 {
            let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
            conn.query_row(
                "SELECT COUNT(*) FROM verification_dispatches WHERE task_id = ?1",
                [task_id],
                |row| row.get(0),
            )
            .unwrap()
        };
        let run_verdict = |task: &Task, dispatch: &VerificationDispatch, body: serde_json::Value| {
            let out_dir = cas_dir.join("verification-runs").join(&dispatch.id);
            std::fs::create_dir_all(&out_dir).unwrap();
            let payload = body.to_string().into_bytes();
            launch_with_runner(
                &core,
                task,
                dispatch,
                out_dir.join("verdict.json"),
                move |_, _, _| {
                    Ok((
                        HarnessRun::Exited(std::process::Output {
                            status: std::process::ExitStatus::from_raw(0),
                            stdout: payload.clone(),
                            stderr: Vec::new(),
                        }),
                        None,
                    ))
                },
            )
            .unwrap()
            .unwrap()
            .join()
            .unwrap();
            let failure_log = out_dir.join("failure.log");
            assert!(
                !failure_log.exists(),
                "automatic verifier failed: {}",
                std::fs::read_to_string(&failure_log).unwrap_or_default()
            );
        };
        let close_epic = |id: &str| {
            runtime
                .block_on(core.cas_task_close(rmcp::handler::server::wrapper::Parameters(
                    crate::tools::TaskCloseRequest {
                        id: id.into(),
                        reason: Some("All child tasks are closed and shipped to main.".into()),
                        commit_receipt: None,
                        supervisor_override: None,
                        no_delivery: None,
                        stranded_branch_override: None,
                        search_manifest: None,
                    },
                )))
                .unwrap()
        };

        // Case 1 (exact cas-e7ad incident): epic close opens a verification dispatch,
        // automatic verifier approves with `"verification_type": "epic"`, verdict
        // persists as `VerificationType::Epic`, and epic closes with 1 dispatch.
        let epic = Task {
            id: "cas-0a65-epic".into(),
            title: "Finished epic".into(),
            task_type: TaskType::Epic,
            status: TaskStatus::Open,
            branch: Some("epic/gone".into()),
            epic_verification_owner: Some(supervisor_id.into()),
            risk: vec![TaskRisk::None],
            ..Default::default()
        };
        tasks.add(&epic).unwrap();
        let mut child = Task {
            id: "cas-0a65-child".into(),
            title: "Shipped child".into(),
            status: TaskStatus::Closed,
            assignee: Some("alpha".into()),
            ..Default::default()
        };
        child.deliverables.factory_branch_anchor = Some(anchor.clone());
        child.deliverables.parked_branch = Some("factory/alpha".into());
        tasks.add(&child).unwrap();
        tasks
            .add_dependency(&Dependency::new(
                child.id.clone(),
                epic.id.clone(),
                DependencyType::ParentChild,
            ))
            .unwrap();

        let first_close = close_epic(&epic.id);
        assert_eq!(first_close.is_error, Some(true), "{first_close:?}");
        let epic_dispatch = cas_store::get_latest_verification_dispatch(&cas_dir, &epic.id)
            .unwrap()
            .expect("epic close must open a verification dispatch");
        assert_eq!(dispatch_count(&epic.id), 1);

        let pending_epic = tasks.get(&epic.id).unwrap();
        run_verdict(
            &pending_epic,
            &epic_dispatch,
            serde_json::json!({
                "status": "approved",
                "verification_type": "epic",
                "summary": "All epic criteria verified on main.",
                "confidence": 0.95,
                "files_reviewed": "delivery.rs",
                "issues": "[]",
            }),
        );
        let recorded_epic = cas_store::get_verification_for_dispatch(&cas_dir, &epic_dispatch.id)
            .unwrap()
            .expect("automatic verifier verdict recorded");
        assert_eq!(recorded_epic.status, VerificationStatus::Approved);
        assert_eq!(recorded_epic.verification_type, VerificationType::Epic);
        if tasks.get(&epic.id).unwrap().status != TaskStatus::Closed {
            let retry_close = close_epic(&epic.id);
            assert_ne!(retry_close.is_error, Some(true), "{retry_close:?}");
        }
        assert_eq!(tasks.get(&epic.id).unwrap().status, TaskStatus::Closed);
        assert_eq!(dispatch_count(&epic.id), 1);
        assert_eq!(
            cas_store::get_latest_verification_dispatch(&cas_dir, &epic.id)
                .unwrap()
                .unwrap()
                .id,
            epic_dispatch.id
        );

        // Case 2 (explicit close retry + server-derived override): even when the
        // harness emits `"verification_type": "task"` on an epic dispatch and
        // auto-close is inactive, the daemon persists `VerificationType::Epic`
        // and retrying `task action=close` closes the epic without a duplicate dispatch.
        let manual_epic = Task {
            id: "cas-0a65-epic-manual".into(),
            title: "Manual retry epic".into(),
            task_type: TaskType::Epic,
            status: TaskStatus::Open,
            branch: Some("epic/gone".into()),
            epic_verification_owner: Some(supervisor_id.into()),
            risk: vec![TaskRisk::None],
            ..Default::default()
        };
        tasks.add(&manual_epic).unwrap();
        let mut child2 = Task {
            id: "cas-0a65-child-2".into(),
            title: "Shipped child 2".into(),
            status: TaskStatus::Closed,
            assignee: Some("alpha".into()),
            ..Default::default()
        };
        child2.deliverables.factory_branch_anchor = Some(anchor);
        child2.deliverables.parked_branch = Some("factory/alpha".into());
        tasks.add(&child2).unwrap();
        tasks
            .add_dependency(&Dependency::new(
                child2.id.clone(),
                manual_epic.id.clone(),
                DependencyType::ParentChild,
            ))
            .unwrap();

        let manual_first = close_epic(&manual_epic.id);
        assert_eq!(manual_first.is_error, Some(true), "{manual_first:?}");
        let manual_dispatch =
            cas_store::get_latest_verification_dispatch(&cas_dir, &manual_epic.id)
                .unwrap()
                .expect("manual epic dispatch");
        let mut cleared = tasks.get(&manual_epic.id).unwrap();
        cleared.pending_verification = false;
        tasks.update(&cleared).unwrap();

        run_verdict(
            &cleared,
            &manual_dispatch,
            serde_json::json!({
                "status": "approved",
                "verification_type": "task",
                "summary": "Epic verified; harness mislabelled type as task.",
                "confidence": 0.95,
                "files_reviewed": "delivery.rs",
                "issues": "[]",
            }),
        );
        let recorded_manual =
            cas_store::get_verification_for_dispatch(&cas_dir, &manual_dispatch.id)
                .unwrap()
                .expect("manual epic verdict recorded");
        assert_eq!(recorded_manual.verification_type, VerificationType::Epic);
        assert_eq!(tasks.get(&manual_epic.id).unwrap().status, TaskStatus::Open);

        let retry_close = close_epic(&manual_epic.id);
        assert_ne!(retry_close.is_error, Some(true), "{retry_close:?}");
        assert_eq!(tasks.get(&manual_epic.id).unwrap().status, TaskStatus::Closed);
        assert_eq!(dispatch_count(&manual_epic.id), 1);
        assert_eq!(
            cas_store::get_latest_verification_dispatch(&cas_dir, &manual_epic.id)
                .unwrap()
                .unwrap()
                .id,
            manual_dispatch.id
        );

        // Case 3 (negative control): non-epic `TaskType::Task` persists
        // `VerificationType::Task` even if the harness output claims `"epic"`.
        let non_epic = Task {
            id: "cas-0a65-task".into(),
            title: "Regular non-epic task".into(),
            task_type: TaskType::Task,
            status: TaskStatus::InProgress,
            ..Default::default()
        };
        tasks.add(&non_epic).unwrap();
        let task_dispatch = cas_store::create_verification_dispatch_bound(
            &cas_dir,
            &non_epic.id,
            supervisor_id,
            supervisor_id,
            &cas_types::VerificationProofBoundary::default(),
            chrono::Utc::now() + chrono::Duration::minutes(10),
            false,
        )
        .unwrap();
        run_verdict(
            &non_epic,
            &task_dispatch,
            serde_json::json!({
                "status": "approved",
                "verification_type": "epic",
                "summary": "Regular task verified.",
                "confidence": 0.95,
                "files_reviewed": "delivery.rs",
                "issues": "[]",
            }),
        );
        let recorded_task = cas_store::get_verification_for_dispatch(&cas_dir, &task_dispatch.id)
            .unwrap()
            .expect("non-epic verdict recorded");
        assert_eq!(recorded_task.status, VerificationStatus::Approved);
        assert_eq!(recorded_task.verification_type, VerificationType::Task);
    }
}
