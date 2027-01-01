//! Bind the factory app's callbacks to Cassy's production services.
use std::path::Path;

use cas_types::Task;

use super::app::services::{self, Host, SpawnAdoption};
use super::director::{self, DirectorHost};
use crate::hooks::{self, handlers::session_budget::SessionContextAssembler};
use crate::mcp::tools::core::{
    self,
    task::{self, lifecycle::close_ops},
    workflow,
};

struct CliHost;

static HOST: CliHost = CliHost;

pub(crate) fn ensure_app_host_installed() {
    services::install(&HOST);
    director::install(&HOST);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod load_time_install {
    // The loader calls this before `main` and before the test harness starts
    // any test thread.
    #[used]
    #[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
    #[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
    static INIT: extern "C" fn() = install;

    extern "C" fn install() {
        super::ensure_app_host_installed();
    }
}

impl DirectorHost for CliHost {
    #[cfg(test)]
    fn assert_codex_rollout(&self, root: &tempfile::TempDir, worker: &cas_types::Agent, rollout: &Path) {
        crate::cli::director_integration_tests::assert_codex_rollout(root, worker, rollout);
    }

    #[cfg(test)]
    fn route_qa_rejection(
        &self,
        root: &Path,
        rejected: &cas_types::QaPass,
        reviewer: &str,
    ) -> String {
        crate::cli::director_integration_tests::route_qa_rejection(root, rejected, reviewer)
    }

    #[cfg(test)]
    fn for_each_terminal_notice(
        &self,
        check: &dyn Fn(director::DirectorData, Task, &str, bool),
    ) {
        crate::cli::director_integration_tests::for_each_terminal_notice(check);
    }
}

impl Host for CliHost {
    fn claim_fallback(&self, root: &Path, session: &str) -> bool {
        hooks::session_start_fallback::claim(root, session)
    }

    fn session_context(
        &self,
        input: &cas_core::hooks::HookInput,
        limit: usize,
        root: &Path,
    ) -> Option<String> {
        hooks::build_context(input, limit, root).ok()
    }

    fn queued_context(&self, prompt: &str, context: String) -> String {
        // Preserve section budgets and the handoff pointer during compaction.
        let mut assembler = SessionContextAssembler::new(context)
            .with_budget(crate::builtins::SUPERVISOR_GUIDANCE_SOFT_CAP_BYTES);
        assembler.prepend_protected(format!("{prompt}\n\n<cas-queued-session-start>"));
        assembler.append_protected("</cas-queued-session-start>".to_string());
        assembler.render()
    }

    fn adopt_delivery(
        &self,
        root: &Path,
        id: &str,
        worker: &str,
        cwd: &Path,
        supervisor: &str,
    ) -> anyhow::Result<Option<SpawnAdoption>> {
        use crate::mcp::tools::core::agent_coordination::branch_adoption::SpawnAdoptionError;

        let outcome = match core::adopt_delivery_at_spawn(root, id, worker, cwd, supervisor) {
            Ok(None) => return Ok(None),
            Err(SpawnAdoptionError::Deferred(reason)) => {
                anyhow::bail!("Delivery adoption deferred for {worker}: {reason}. Retry the spawn.")
            }
            Ok(Some(core::Adoption::Adopted(adopted))) => SpawnAdoption {
                brief: format!(
                    "\n\nDelivery adopted: your worktree is on {} at {}, this task's latest delivery. Build on it.",
                    adopted.branch, adopted.tip,
                ),
                notice: format!("DELIVERY ADOPTED: {} at {}", adopted.branch, adopted.tip),
                branch: Some(adopted.branch),
            },
            Ok(Some(core::Adoption::Landed { target, delivery })) => SpawnAdoption {
                branch: None,
                brief: format!(
                    "\n\nDelivery already landed: {delivery} is in {target}, so there is nothing to adopt. \
                     Check the task against {target} instead of redoing the delivery."
                ),
                notice: format!("DELIVERY ALREADY LANDED on {target} at {delivery}: nothing adopted"),
            },
            Err(SpawnAdoptionError::Refused(reason)) => SpawnAdoption {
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
        };
        Ok(Some(outcome))
    }

    fn ci_pending(&self, root: &Path, branch: &str, target: &str, repo: &Path) -> bool {
        workflow::standing_ci_reads(|| {
            workflow::delivery_ci_pending(Some(root), branch, target, repo)
        })
    }

    fn tag_ships_delivery(&self, repo: &Path, task: &Task, tag_sha: &str) -> bool {
        task::tag_ships_delivery(repo, task, tag_sha)
    }

    fn delivery_merged(&self, record: &Task, target: &str, repo: &Path) -> Option<bool> {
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
    }
}
