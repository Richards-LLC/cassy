//! Daemon-owned transport for the existing task verifier. Only the final
//! verdict arguments cross the harness boundary; authority stays server-side.
use super::*;
use std::process::Stdio;

use crate::accounts::FinalRootCleanupHooks as _;
use crate::tools::core::workflow_bindings::run_harness;

use super::super::verification_tools::INVALID_VERIFICATION_ISSUES;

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
            "task_id":record.task_id, "artifact_id":record.id, "path":path, "sha256":record.sha256,
            "frame_review_evidence":frame_review_evidence,
        }));
    }
    artifacts.extend(materialize_parent_plan_artifacts(&core.cas_root, task)?);
    let candidate = candidate_for_dispatch(&core.cas_root, dispatch)?;
    let inherited = candidate.as_ref().and_then(|candidate| candidate.inherited_supervisor_call.as_ref());
    use crate::tools::core::task::lifecycle::qa_evidence_gate as evidence_gate;
    let evidence_dir = evidence_gate::task_evidence_dir(&core.cas_root, task)?;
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
    let verification_tier = dispatch.repository.as_ref()
        .and_then(|proof| review_tier::tier_for_delivery(task, Path::new(&proof.repository_root)))
        .map(|decision| decision.tier.number());
    let inputs = serde_json::json!({
        "task": task_input, "parent": parent_input, "dispatch": dispatch, "review":review,
        "verification_tier": verification_tier,
        "inherited_supervisor_call": inherited,
        "qa": {"mode": qa.mode, "evidence_gate": qa.evidence_gate, "visual_gate": qa.visual_gate, "rendered_surface": rendered_surface, "visual_evidence_present": visual_evidence_present, "visual_waiver": visual_waiver, "production_walk_owns_visual_evidence": walk_owned,
            "frame_review_evidence": crate::qa_batch::frame_review::for_task(&core.cas_root, &task.id),
            "batch_receipts": crate::qa_batch::production::task_receipts(&core.cas_root, &task.id)},
        "supervisor_calls": supervisor_calls,
        "supervisor_decisions": supervisor_decisions,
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
        "{}\n\n{}\n\nDaemon-owned task-verifier invocation. The task and parent below include acceptance criteria, receipts and supervisor adversarial notes. Review the bound candidate using read-only filesystem commands. When review.mode=delta, review only prior_blocking_findings, the supplied diff since prior_reviewed_sha, and its direct consumers. review.known_limits are reproduced correctness or safety findings recorded without blocking: never raise one again. Report every line in the bound candidate's coordinates. consumer_symbols and consumer_candidates are hints, not the full set: they name exported declarations whose parsed span the diff touches and added, removed or renamed module stems, and they can omit changed declarations such as Rust type aliases, ordinary TypeScript constants and private or re-exported items. From the supplied diff itself, check both sides of every renamed or removed declaration and find the callers each changed declaration affects, even when the hints omit it. Resolve the hints to actual callers and read them; candidate matches alone are not proof of a call. consumer_search_complete reports only the search for the supplied consumer_symbols: when false, that search hit its symbol or time bound, so search those names yourself; when true, it says nothing about declarations the hints omit. Do not repeat the original full review or reload task/parent history. Full review is selected when criteria or module scope changes; review.reason names why. A full review of a correction also carries prior_verdict and prior_blocking_findings: confirm each prior finding is resolved, but they are context, and the current acceptance criteria and supervisor_decisions stay authoritative. Apply this scope before the general full-file/plan-discovery instructions above. Do not edit, register, close, spawn agents, or call MCP. Return exactly one JSON object containing the arguments to verification action=add: status (approved, rejected, supervisor_call, or error), summary, confidence, files_reviewed (comma-separated), issues (JSON-encoded array). Omit task_id, dispatch_id and verifier_capability: the daemon supplies the immutable dispatch identity and records your verdict through the existing sealed handoff. This daemon-owned transport replaces the MCP identity check and recording steps above; the daemon authenticates your distinct child and exact dispatch. Use qa.mode in the structured review context below. In batch mode, only the NOT EXERCISED journey walk may be assigned solely to release batch QA. Before approving, verify every other criterion and record each deferred row and its owner. In batch mode with qa.evidence_gate enabled, a delivery with qa.rendered_surface=true requires qa.visual_evidence_present (a published strict batch-walk bundle that saw this delivery's rendered surface) or an existing logged supervisor waiver for the delivery. A non-null qa.visual_waiver is that waiver for this exact tip (carried from an earlier tip when the delivery changes no rendered-surface path of its own); accept it and do not ask the supervisor again. When qa.production_walk_owns_visual_evidence is true, the merge gate for this delivery's target branch demands the strict production walk of the exact merge candidate only after approval (PRODUCTION_BATCH_QA_REQUIRED), so no bundle can exist yet: that walk is the visual evidence, a missing bundle or waiver is satisfied by the gate, do not call the supervisor about it, and state in the verdict that rendered evidence is owned by the post-approval production walk. A false or null qa.rendered_surface owes no visual evidence; never ask for screenshots or a waiver then. When qa.visual_gate is release, the release batch walk is the single visual check: missing visual evidence, walks or waivers are never a reason to call the supervisor or reject, so judge the code against the acceptance criteria. {} Test results and lane CI status are never missing evidence: worktree_merge's green-tip gate alone judges execution, so judge the code against the acceptance criteria, approve when they are met, and never call the supervisor for pending, absent or unread test receipts. Never waive rejection conditions or treat a deferred walk as PASS.\nAn inherited supervisor call is present only when inherited_supervisor_call is not null. It carries a prior answer for an unchanged delivery and must be applied only to that exact NOT EXERCISED row/question. Cite that inherited answer in your verdict; if the current question is different, make a new supervisor_call.\nTask evidence directory (LEDGER.md, logs and captures; read this exact path instead of deriving <project-key>): {}. If evidence is absent there, name this absolute path in the verdict.\nReview inputs:\n{}\nIf review_input_file is set, read that exact JSON file before reviewing; it contains the complete task, parent, dispatch, inherited answer and review context. Read large histories in sections as needed. The file replaces inline context, without dropping criteria or proof.\n",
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

/// A verifier launch: the account, the model when it is not the recipe's, and
/// the notice naming any fallback (a Claude account or a fallback model).
struct Launch {
    cli: cas_mux::SupervisorCli,
    account: crate::account_registry::Account,
    environment: LaunchEnvironment,
    model: Option<String>,
    notice: Option<String>,
}

pub fn codex_verifier_model(
    account: &crate::account_registry::Account,
    installed: &dyn Fn() -> Option<String>,
) -> Result<(String, Option<String>), String> {
    use crate::factory_auth_health::{CodexModelSupport, codex_account_model_support, codex_model_for_account};
    let recipe = verifier_recipe(cas_mux::SupervisorCli::Codex)?;
    let now = chrono::Utc::now();
    if !matches!(codex_account_model_support(&account.folder, &recipe.model, now, installed), CodexModelSupport::Unsupported { .. }) {
        return Ok((recipe.model.clone(), None));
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

/// Operator decision #597615 (2026-12-16): the verifier runs on the delivery's
/// own provider and falls back to the other provider only when its own cannot
/// run it. This reverts the cross-provider order of decision #8070.
pub fn verifier_order(delivery: cas_mux::SupervisorCli) -> [cas_mux::SupervisorCli; 2] {
    use cas_mux::SupervisorCli::{Claude, Codex};
    if delivery == Codex { [Codex, Claude] } else { [Claude, Codex] }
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

fn launch_accounts(root: &Path, worktree: &Path, delivery: cas_mux::SupervisorCli) -> Result<Launch, LaunchFailure> {
    use crate::accounts::Provider;
    use cas_mux::SupervisorCli;
    let mut refusals = Vec::new();
    let mut exhausted = false;
    for cli in verifier_order(delivery) {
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
                match codex_verifier_model(&account, &installed) {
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
            return Ok(Launch { cli, account, environment, model, notice });
        }
    }
    Err(LaunchFailure::Accounts { detail: refusals.join("; "), exhausted })
}

fn verifier_recipe(cli: cas_mux::SupervisorCli) -> Result<&'static cas_factory::RouteRecipe, String> {
    let recipe_name = match cli {
        cas_mux::SupervisorCli::Codex => "codex_astra_6_3_high",
        cas_mux::SupervisorCli::Claude => "claude_opus_5_5_xhigh",
        other => return Err(format!("unsupported verifier harness: {other:?}")),
    };
    cas_factory::registry()
        .map_err(|e| e.to_string())?
        .recipes
        .get(recipe_name)
        .ok_or_else(|| format!("verifier recipe {recipe_name} missing"))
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

fn command(
    environment: &LaunchEnvironment,
    worktree: &Path,
    output: &Path,
    cli: cas_mux::SupervisorCli,
    model: Option<&str>,
) -> Result<Command, String> {
    let recipe = verifier_recipe(cli)?;
    let model = model.unwrap_or(&recipe.model);
    let effort = recipe.default_effort;
    let mut command = verifier_process(environment, worktree);
    match cli {
        cas_mux::SupervisorCli::Codex => {
            sandbox_preflight()?;
            command.args(codex_exec_args(model, effort.as_str(), output));
        }
        cas_mux::SupervisorCli::Claude => {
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
        _ => unreachable!(),
    }
    Ok(command)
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
            match review(&worker, &live, &child.id, result, &output) {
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
                    review(&worker, &live, &child.id, result, &output)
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
        let repairing = core.open_task_store().ok().and_then(|tasks| tasks.get(&dispatch.task_id).ok())
            .and_then(|task| task.deliverables.premerge_repair)
            .is_some_and(|repair| repair.dispatch_id == *id);
        let next = if repairing {
            "Cassy returned it to its worker for one automatic repair; its next park gets a new review, so no merge retry is needed."
        } else {
            "Its next park gets a new review; no merge retry is needed."
        };
        // cas-9402: a rejection can coincide with a real move; say both, then what it found.
        let moved = original_candidate_for_dispatch(&core.cas_root, dispatch).ok().flatten()
            .map(|candidate| moved_since_review(&candidate)).unwrap_or_default();
        let moved = if moved.is_empty() { String::new() } else { format!(" Since the review, {}.", moved.join(" and ")) };
        let blocking: Vec<String> = rejection.issues.iter()
            .filter(|issue| issue.severity == cas_types::IssueSeverity::Blocking)
            .map(|issue| format!("{}: {}", issue.location(), issue.problem)).collect();
        let blocking = if blocking.is_empty() { String::new() } else { format!("\nBlocking findings: {}", blocking.join("; ")) };
        format!("Review {id} rejected the delivery, so its queued merge was dropped; nothing landed.{moved} {next}\nVerdict: {}{blocking}",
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

fn run_with_failover(
    root: &Path,
    worktree: &Path,
    delivery: cas_mux::SupervisorCli,
    dispatch: &VerificationDispatch,
    input: &Path,
    output: &mut PathBuf,
) -> Result<(HarnessRun, Option<String>), String> {
    let mut attempted = std::collections::HashSet::new();
    loop {
        let Launch { cli, account, environment, model, notice } = match launch_accounts(root, worktree, delivery) {
            Ok(candidate) => candidate,
            Err(LaunchFailure::Accounts { detail, exhausted }) if exhausted || !attempted.is_empty() => {
                return Ok((HarnessRun::AccountsExhausted(detail), None));
            }
            Err(LaunchFailure::Accounts { detail, .. } | LaunchFailure::Environment(detail)) => return Err(detail),
        };
        if !attempted.insert(account.folder.clone()) {
            return Ok((HarnessRun::AccountsExhausted(format!(
                "{} account {} reported exhausted credits or usage and was selected again",
                account.provider.name(), account.name,
            )), None));
        }
        if attempted.len() > 1 {
            *output = attempt_output(root, dispatch)?;
            std::fs::copy(input, output.with_file_name("prompt.txt")).map_err(|e| e.to_string())?;
        }
        let mut command = command(&environment, worktree, output, cli, model.as_deref())?;
        // Codex streams its transcript to stderr; Claude prints nothing until
        // it exits, so its session transcript is the progress signal.
        let transcript = matches!(cli, cas_mux::SupervisorCli::Claude).then(|| {
            let session = uuid::Uuid::new_v4().to_string();
            command.args(["--session-id", &session]);
            let cwd = worktree.canonicalize().unwrap_or_else(|_| worktree.to_path_buf());
            account.folder.join("projects")
                .join(crate::factory_context_reset::claude_project_slug(&cwd.to_string_lossy()))
                .join(format!("{session}.jsonl"))
        });
        let result = run_harness(root, dispatch, &mut command, input, output, transcript.as_deref())?;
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
        return Ok((HarnessRun::Exited(result), notice));
    }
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
                return Err(format!("harness exited {}; stderr tail ({}):\n{}", result.status, stderr_log.display(), tail(&result.stderr)));
            } else if output.exists() {
                std::fs::read(output).map_err(|e| e.to_string())?
            } else {
                result.stdout
            };
            (bytes, result.stderr, refused)
        }
    };
    let mut arguments = final_json_object(&bytes).ok_or_else(|| {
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
    arguments.insert("verification_type".into(), serde_json::json!("task"));
    let request: crate::tools::VerificationAddRequest =
        serde_json::from_value(arguments.into())
            .map_err(|e| format!("invalid verifier response: {e}"))?;
    if !matches!(
        request.status.as_str(),
        "approved" | "rejected" | "supervisor_call" | "error"
    ) {
        return Err("invalid terminal verifier status".into());
    }
    std::fs::write(output, &bytes).map_err(|e| e.to_string())?;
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

/// The last top-level JSON object a harness printed. `claude -p` returns the
/// model's final text, which may put prose or a Markdown fence around it.
fn final_json_object(bytes: &[u8]) -> Option<serde_json::Map<String, serde_json::Value>> {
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
                "requested_by":dispatch.requester_agent_id, "executed_by":executor}));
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
