//! Bind the factory app's callbacks to Cassy's production services.
use super::app::services::{AppServices, Host, SpawnAdoption};
use crate::cli::factory::wedged;
use crate::hooks::{self, handlers::session_budget::SessionContextAssembler};
use crate::mcp::tools::{
    self,
    core::{
        self,
        task::{
            self,
            lifecycle::{close_ops, merge_close},
            repo_context,
        },
        workflow,
    },
    service,
};

pub(crate) struct CliHost;

impl super::model_catalog::ModelSource for CliHost {
    fn agy_models_text() -> Option<String> {
        crate::cli::limits::agy_models_text()
    }
}

impl Host for CliHost {
    type Observation = service::worker_liveness::Observation;

    const SERVICES: AppServices = AppServices {
        claim_fallback: hooks::session_start_fallback::claim,
        session_context: |input, limit, root| hooks::build_context(input, limit, root).ok(),
        queued_context: |prompt, context| {
            // Preserve section budgets and the handoff pointer during compaction.
            let mut assembler = SessionContextAssembler::new(context)
                .with_budget(crate::builtins::SUPERVISOR_GUIDANCE_SOFT_CAP_BYTES);
            assembler.prepend_protected(format!("{prompt}\n\n<cas-queued-session-start>"));
            assembler.append_protected("</cas-queued-session-start>".to_string());
            assembler.render()
        },
        supervisor_prefix: core::guidance::supervisor_prefix,

        epic_branch_name: tools::epic_branch_name,
        repo_answers_to: repo_context::repo_answers_to,
        resolve_repo_root: |root, target| {
            repo_context::resolve_repo_context(root, target).map(|context| context.repo_root)
        },
        default_child_target: repo_context::default_child_work_target_from_epic,
        adopt_delivery: |root, id, worker, cwd, supervisor| {
            let adoption = core::adopt_delivery_at_spawn(root, id, worker, cwd, supervisor)?;
            Some(match adoption {
                Ok(core::Adoption::Adopted(adopted)) => SpawnAdoption {
                    brief: format!(
                        "\n\nDelivery adopted: your worktree is on {} at {}, this task's latest delivery. Build on it.",
                        adopted.branch, adopted.tip,
                    ),
                    notice: format!("DELIVERY ADOPTED: {} at {}", adopted.branch, adopted.tip),
                    branch: Some(adopted.branch),
                },
                Ok(core::Adoption::Landed { target, delivery }) => SpawnAdoption {
                    branch: None,
                    brief: format!(
                        "\n\nDelivery already landed: {delivery} is in {target}, so there is nothing to adopt. \
                         Check the task against {target} instead of redoing the delivery."
                    ),
                    notice: format!(
                        "DELIVERY ALREADY LANDED on {target} at {delivery}: nothing adopted"
                    ),
                },
                Err(reason) => SpawnAdoption {
                    branch: None,
                    brief: core::refusal_brief(&reason),
                    notice: if core::replay_conflict(&reason) {
                        format!(
                            "DELIVERY ADOPTION REFUSED: {reason}; the worker was told to merge it by hand and ask you for rebind_branch"
                        )
                    } else {
                        format!("DELIVERY ADOPTION REFUSED: {reason}; the worker was told to block")
                    },
                },
            })
        },
        require_review: |root, id| {
            task::repeat_review::require_review(root, id)
                .map_err(|error| error.message.into_owned())
        },
        block_hold: task::block_hold::read,
        answered_blocker: task::block_hold::worker_has_answered_blocker,
        reset_note: task::audit::reset_note,

        background_active: |pid| wedged::background_processes_for(pid).is_active(),
        retire_dead_worker: service::factory_ops::retire_dead_worker_for_shutdown,
        shutdown_guards: |root, agents| {
            service::close_continuation::shutdown_guards(
                root,
                agents.iter().map(|agent| agent.id.as_str()),
            )
        },
        recover_retired: |root, store, agent, held, reason| {
            service::orphan_recovery::recover_worker_retired_on_request(
                root, store, agent, held, reason,
            )
            .recovered_task_ids
        },

        assembly_proof_line: close_ops::assembly_proof_line,
        delivery_belongs: merge_close::delivery_tip_belongs_to_task,
        pushed_delivery: merge_close::pushed_delivery_tip,
        tip_ci: |tip, repo| {
            workflow::standing_ci_reads(|| workflow::delivery_tip_ci_reading(tip, repo))
        },
        ci_pending: |root, branch, target, repo| {
            workflow::standing_ci_reads(|| {
                workflow::delivery_ci_pending(Some(root), branch, target, repo)
            })
        },
        delivery_merged: |record, target, repo| {
            let collection = close_ops::collect_epic_branch_statuses_with_options(
                std::slice::from_ref(record),
                target,
                repo,
                close_ops::EpicStatusOptions {
                    offset: 0,
                    limit: Some(1),
                    summary: false,
                    budget: std::time::Duration::from_secs(2),
                },
            );
            let row = collection.statuses.first()?;
            if row.refs_unresolved || row.content_check_error.is_some() {
                return None;
            }
            Some(row.unmerged_count == 0 && row.dropped_paths.is_empty())
        },
    };
}
