//! Bind QA workflows to factory sessions and delivery gates.
use std::collections::HashSet;
use std::path::Path;

use cas_types::Agent;
use chrono::{DateTime, Utc};

use super::workflow_host::Host;
use crate::hooks::handlers::handlers_events::{codemap, docs_freshness::Measurement};
use crate::mcp::tools::service::{factory_ops, worker_liveness};
use crate::qa_impact::io::ImpactHooks;
use crate::qa_walk_progress::{WalkHooks, WorkerActivity};
use crate::quality_ledger::QualityHooks;
use crate::ui::factory;

impl QualityHooks for Host {
    fn backfill_quality_turns(&self, root: &Path, since: DateTime<Utc>) -> anyhow::Result<usize> {
        factory::daemon::runtime::backfill_quality_turns(root, since)
    }
}

impl WalkHooks for Host {
    fn session_scope(&self, session: &str) -> (Option<String>, Option<HashSet<String>>) {
        let focus = factory::preferred_epic_focus_from_session_metadata_named(session).epic_id;
        let held = factory::session_progress_named(session).held_workers;
        (focus, held)
    }

    fn worker_activity(
        &self,
        root: &Path,
        agent: &Agent,
        now: DateTime<Utc>,
        stall_secs: i64,
    ) -> WorkerActivity {
        use worker_liveness::Liveness;
        let observed = factory_ops::worker_liveness_for_agent(root, agent, now, stall_secs);
        match observed.state {
            Liveness::AwaitingFirstPrompt => WorkerActivity::AwaitingFirstPrompt,
            Liveness::Executing => WorkerActivity::Executing,
            Liveness::WaitingForInput => WorkerActivity::WaitingForInput,
            Liveness::Stalled
                if observed.evidence.contains("cpu unsampled")
                    && !observed.evidence.contains("fatal provider error") => WorkerActivity::Unconfirmed,
            Liveness::Stalled | Liveness::Dead | Liveness::BudgetAborted => WorkerActivity::Stalled,
        }
    }
}

impl ImpactHooks for Host {
    fn codemap_drift(&self, repo: &Path, head: Option<&str>) -> Option<(usize, String)> {
        let measurement = match head {
            Some(head) => Measurement {
                root: repo.to_path_buf(),
                store: repo.join(".cas"),
                reference: head.to_owned(),
            },
            // A linked worktree's shared store names its task's integration ref.
            None => Measurement::at(
                repo,
                &cas_project::store::find_cas_root_ignoring_env(repo)
                    .unwrap_or_else(|_| repo.join(".cas")),
            ),
        };
        let count = codemap::evaluate_codemap_freshness_at(&measurement)
            .and_then(|evaluation| evaluation.structural_change_count());
        count.zip(measurement.last_commit(".claude/CODEMAP.md"))
    }
}

/// Application calls the QA workflows' relocated tests drive.
#[cfg(test)]
pub(crate) mod test_hooks {
    use std::path::Path;

    use cas_core::hooks::types::HookInput;
    use cas_types::Task;

    use crate::hooks::handlers;
    use crate::mcp::tools::core::task::lifecycle;
    use crate::qa_ledger::Application;

    pub(crate) trait QaTestHooks {
        fn run_cli<'a>(&self, args: impl IntoIterator<Item = &'a str>) -> anyhow::Result<()>;
        fn pre_tool_use(&self, root: &Path, input: &HookInput) -> serde_json::Value;
        fn evidence_notes(
            &self,
            root: &Path,
            task: &Task,
            repo: &Path,
            head: &str,
            paths: &[String],
        ) -> Result<Vec<String>, String>;
    }

    impl QaTestHooks for Application {
        fn run_cli<'a>(&self, args: impl IntoIterator<Item = &'a str>) -> anyhow::Result<()> {
            crate::cli::run(crate::cli::try_parse_from_with_wordmark(args)?)
        }

        fn pre_tool_use(&self, root: &Path, input: &HookInput) -> serde_json::Value {
            let out = handlers::handle_pre_tool_use(input, Some(root)).unwrap();
            serde_json::to_value(out.hook_specific_output.unwrap()).unwrap()
        }

        fn evidence_notes(
            &self,
            root: &Path,
            task: &Task,
            repo: &Path,
            head: &str,
            paths: &[String],
        ) -> Result<Vec<String>, String> {
            lifecycle::qa_evidence_gate::qa_evidence_close_gate_for_paths(
                root,
                task,
                repo,
                head,
                Some(head),
                Some(paths),
                None,
            )
            .map(|pass| pass.notes)
        }
    }
}
