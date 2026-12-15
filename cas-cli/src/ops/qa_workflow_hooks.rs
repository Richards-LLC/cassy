//! Bind QA workflows to factory sessions, delivery gates and Commander usage.
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use cas_types::{Agent, Task, VerificationDispatch};
use chrono::{DateTime, NaiveDate, Utc};

use super::workflow_host::Host;
use crate::hooks::handlers::handlers_events::{codemap, docs_freshness::Measurement};
use crate::hub::usage;
use crate::mcp::tools::core::task::{close_refusal, lifecycle};
use crate::mcp::tools::service::{factory_ops, worker_liveness};
use crate::qa_impact::io::ImpactHooks;
use crate::qa_ledger::Application;
use crate::qa_post_release::PostReleaseHooks;
use crate::qa_traffic::TrafficHooks;
use crate::qa_walk_progress::WalkHooks;
use crate::quality_ledger::QualityHooks;
use crate::ui::factory;

impl PostReleaseHooks for Host {
    fn batch_close_rule(&self) -> &'static str {
        lifecycle::close_ops::gate_text::BATCH_CLOSE_RULE
    }

    fn refusal_key(
        &self,
        tasks: &dyn cas_store::TaskStore,
        task: &Task,
    ) -> anyhow::Result<Option<String>> {
        Ok(close_refusal::current(tasks, task)?
            .as_ref()
            .map(close_refusal::key))
    }
}

impl QualityHooks for Host {
    fn receipt_cycle(
        &self,
        connection: &rusqlite::Connection,
        dispatch: &VerificationDispatch,
    ) -> Result<Option<String>, String> {
        crate::mcp::tools::core::workflow::premerge_verification::cycle::receipt_cycle(
            connection, dispatch,
        )
    }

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

    fn waiting_for_input(
        &self,
        root: &Path,
        agent: &Agent,
        now: DateTime<Utc>,
        stall_secs: i64,
    ) -> bool {
        use worker_liveness::Liveness;
        let observed = factory_ops::worker_liveness_for_agent(root, agent, now, stall_secs);
        matches!(
            observed.state,
            Liveness::WaitingForInput | Liveness::AwaitingFirstPrompt
        )
    }
}

impl TrafficHooks for Application {
    type Ledger = usage::UsageLedger;

    fn journey_totals(
        &self,
        ledger: &Self::Ledger,
        today: NaiveDate,
        window_days: u32,
    ) -> BTreeMap<String, u64> {
        usage::journey_totals(ledger, today, window_days)
    }

    #[cfg(test)]
    fn record_usage(
        &self,
        ledger: &mut Self::Ledger,
        device: &str,
        day: &str,
        counts: &[(&str, &str, u64)],
    ) {
        let actions = counts
            .iter()
            .map(|&(action, journey, count)| {
                (
                    action.to_owned(),
                    usage::UsageCount {
                        journey: journey.to_owned(),
                        count,
                    },
                )
            })
            .collect();
        ledger
            .devices
            .insert(device.to_owned(), [(day.to_owned(), actions)].into());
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
        let count = codemap::evaluate_codemap_at(&measurement)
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
