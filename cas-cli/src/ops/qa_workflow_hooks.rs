//! Bind QA workflows to factory sessions, delivery gates and Commander usage.
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use cas_types::{Agent, Task, VerificationDispatch};
use chrono::{DateTime, NaiveDate, Utc};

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

impl PostReleaseHooks for Application {
    const BATCH_CLOSE_RULE: &'static str = lifecycle::close_ops::gate_text::BATCH_CLOSE_RULE;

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

impl QualityHooks for Application {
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

impl WalkHooks for Application {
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

    #[cfg(test)]
    fn busy_summary(&self, transcript: &Path, now: DateTime<Utc>) -> String {
        worker_liveness::observe(
            cas_mux::SupervisorCli::Codex,
            Some(transcript),
            worker_liveness::ProcessEvidence {
                alive: Some(true),
                cpu_busy: Some(true),
                detail: "native tool execution".into(),
            },
            now,
            300,
        )
        .summary("walk")
    }

    #[cfg(test)]
    fn session_writer(
        &self,
        session: &str,
        workers: &[String],
    ) -> impl FnMut(Option<String>, Vec<String>) {
        let mut metadata =
            factory::create_metadata(session, 1, "supervisor", workers, None, None, None);
        let path = factory::metadata_path(session);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        move |focus, held| {
            metadata.pinned_epic_id = focus;
            metadata.held_workers = held;
            std::fs::write(&path, serde_json::to_vec(&metadata).unwrap()).unwrap();
        }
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

impl ImpactHooks for Application {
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

    #[cfg(test)]
    fn codemap_counts(&self, repo: &Path, store: &Path) -> (Option<usize>, Option<usize>) {
        use crate::hooks::handlers::handlers_events::docs_freshness::UpkeepReport;
        let status = match codemap::evaluate_codemap_at(&Measurement::at(repo, store))
            .unwrap()
            .staleness
        {
            None => Some(0),
            Some(codemap::CodemapStaleness::Stale { total_changes, .. }) => Some(total_changes),
            other => panic!("unexpected status {other:?}"),
        };
        let journeys = UpkeepReport::at(
            &Measurement::integration_at(repo, store),
            &cas_runtime::config::QaConfig::default(),
        )
        .codemap
        .drift_count;
        (status, journeys)
    }

    #[cfg(test)]
    fn render_impact(&self, report: &serde_json::Value) -> String {
        lifecycle::qa_impact::render(report)
    }

    #[cfg(test)]
    fn parse_qa(&self, args: &[&str]) -> (bool, bool) {
        use clap::Parser;
        let cli = crate::cli::Cli::try_parse_from(args.iter().copied()).unwrap();
        (
            matches!(cli.command, Some(crate::cli::Commands::Qa(_))),
            cli.json,
        )
    }
}

#[cfg(test)]
mod test_hooks {
    use super::*;
    use crate::hooks::handlers;
    use crate::mcp::{CasCore, CasService};
    use crate::qa_ledger::{QaTestHooks, Report};
    use crate::qa_post_release::{PostReleaseTestHooks, QaService};
    use cas_core::hooks::types::HookInput;
    use rmcp::{ErrorData, handler::server::wrapper::Parameters, model::CallToolResult};

    impl QaTestHooks for Application {
        fn run_cli<'a>(&self, args: impl IntoIterator<Item = &'a str>) -> anyhow::Result<()> {
            crate::cli::run(crate::cli::try_parse_from_with_wordmark(args)?)
        }

        fn check_ledger(&self, path: &Path, task: Option<&Task>) -> Report {
            crate::cli::qa_ledger::check(path, task)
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

    impl PostReleaseTestHooks for Application {
        fn stale_claim(&self, root: &Path, session: &str, row: i64, worker: &str) -> bool {
            use factory::daemon::runtime::prompt_queue_jobs::{ClaimOutcome, run_claim_for_inject};
            run_claim_for_inject(root, session, row, worker, worker, 1).outcome
                == ClaimOutcome::Stale
        }

        fn service(&self, root: &Path, agent: &str) -> impl QaService {
            let core = CasCore::with_daemon(root.to_owned(), None, None);
            core.set_agent_id_for_testing(agent.into());
            CasService::new(
                core,
                #[cfg(feature = "mcp-proxy")]
                None,
            )
        }

        fn surface_inbox(&self, root: &Path, input: &HookInput) -> Option<String> {
            handlers::handlers_middle::factory_inbox::surface_factory_inbox(Some(root), input)
        }

        fn record_refusal(
            &self,
            root: &Path,
            id: &str,
            code: &str,
            next_action: &str,
            message: &str,
        ) -> anyhow::Result<()> {
            let reply = close_refusal::gate(code, next_action, message);
            close_refusal::record(root, id, &Ok(reply))
        }
    }

    impl QaService for CasService {
        async fn verify(
            &self,
            request: cas_mcp::VerificationRequest,
        ) -> Result<CallToolResult, ErrorData> {
            self.verification(Parameters(request)).await
        }

        async fn coordinate(
            &self,
            request: cas_mcp::CoordinationRequest,
        ) -> Result<CallToolResult, ErrorData> {
            self.coordination(Parameters(request)).await
        }

        async fn close_covered(&self, receipt: &cas_store::QaBatchReceipt) {
            self.inner.close_release_covered_deliveries(receipt).await;
        }
    }
}
