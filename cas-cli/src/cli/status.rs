//! Status command

use std::path::Path;

use clap::Parser;

use crate::config::Config;
use crate::store::{open_code_store, open_rule_store, open_store};
use crate::ui::components::Formatter;
use crate::ui::theme::ActiveTheme;
use cas_core::Syncer;

use crate::cli::Cli;

#[derive(Parser)]
pub struct StatusArgs {
    /// Verbose output
    #[arg(short, long)]
    pub verbose: bool,
}

pub fn execute(args: &StatusArgs, cli: &Cli, cas_root: &Path) -> anyhow::Result<()> {
    let store = open_store(cas_root)?;
    let rule_store = open_rule_store(cas_root)?;
    let config = Config::load(cas_root)?;

    let entries = store.list()?;
    let archived = store.list_archived()?;
    let rules = rule_store.list()?;

    // Get code stats (optional - may not have indexed code)
    let (code_files, code_symbols) = if let Ok(code_store) = open_code_store(cas_root) {
        let symbols = code_store
            .search_symbols("%", None, None, 100000)
            .unwrap_or_default();
        let files = code_store.count_files().unwrap_or(0);
        (files, symbols.len())
    } else {
        (0, 0)
    };
    let project_root = crate::daemon::indexing::code_project_root(cas_root);
    let (repo_root, repository) = crate::daemon::indexing::resolve_repository(&project_root);
    let vector_store = cas_store::SqliteCodeVectorStore::open(cas_root).ok();
    // Same coverage source as `cas doctor` (cas-73e7): queue-row counts made
    // `cas status --json` and the doctor line disagree with each other, and both
    // disagree with the symbols that actually lack vectors.
    let code_vectors = vector_store
        .as_ref()
        .and_then(|store| store.coverage().ok())
        .unwrap_or_default();
    let code_scan = vector_store
        .as_ref()
        .and_then(|store| store.index_state(&crate::daemon::indexing::code_scan_key(&project_root)).ok().flatten());
    let current_head = repo_root
        .as_deref()
        .and_then(crate::daemon::indexing::head_commit);
    let head_lag = code_scan.as_ref().and_then(|scan| {
        current_head
            .as_ref()
            .zip(scan.last_head.as_ref())
            .map(|(current, indexed)| current != indexed)
    });
    let code_config = config.code();
    let (eligible, _) = crate::daemon::indexing::checkout_source_files(
        &project_root, &code_config.extensions, &code_config.exclude_patterns,
    );
    let eligible_files = eligible.len();
    let indexed_files = open_code_store(cas_root).ok().map(|store| {
        let files = store.list_files(&repository, None).unwrap_or_default();
        crate::daemon::indexing::checkout_indexed_file_count(&files, &eligible)
    }).unwrap_or(0);
    let failed_files = code_scan
        .as_ref()
        .map(|scan| scan.failed_files)
        .unwrap_or(0);
    let file_lag = eligible_files.saturating_sub(indexed_files);

    let total_entries = entries.len();
    let total_archived = archived.len();
    let total_rules = rules.len();

    // Count high-value entries
    let high_value = entries.iter().filter(|e| e.feedback_score() > 0).count();

    // Count proven rules
    let syncer = Syncer::new(
        project_root.join(&config.sync.target),
        config.sync.min_helpful,
    );
    let proven_rules = rules.iter().filter(|r| syncer.is_proven(r)).count();

    if cli.json {
        let status = serde_json::json!({
            "entries": total_entries,
            "archived": total_archived,
            "high_value": high_value,
            "rules": total_rules,
            "proven_rules": proven_rules,
            "code_files": code_files,
            "code_symbols": code_symbols,
            "code_index": {
                "repository": repository,
                "eligible_files": eligible_files,
                "indexed_files": indexed_files,
                "failed_files": failed_files,
                "file_lag": file_lag,
                "last_head": code_scan.as_ref().and_then(|scan| scan.last_head.clone()),
                "head_lag": head_lag,
                "last_scan_at": code_scan.as_ref().map(|scan| scan.last_scan_at.clone()),
                "last_error": code_scan.as_ref().and_then(|scan| scan.last_error.clone()),
                "vector_eligible": code_vectors.eligible,
                "vectorized": code_vectors.vectorized,
                "pending": code_vectors.pending,
                "failed": code_vectors.failed,
                "unqueued": code_vectors.unqueued,
                "orphaned_queue_rows": code_vectors.orphaned,
            },
            "sync_enabled": config.sync.enabled && !Config::is_sync_disabled()
        });
        println!("{}", serde_json::to_string(&status)?);
    } else if args.verbose || cli.verbose {
        let theme = ActiveTheme::default();
        let mut out = std::io::stdout();
        let mut fmt = Formatter::stdout(&mut out, theme);

        fmt.subheading("cas status")?;
        section_rule(&mut fmt)?;
        fmt.field(
            "  Entries",
            &format!("{total_entries} ({total_archived} archived)"),
        )?;
        fmt.field("  High-value", &format!("{high_value} (positive feedback)"))?;
        fmt.field("  Rules", &format!("{total_rules} ({proven_rules} proven)"))?;
        if code_files > 0 || code_symbols > 0 {
            fmt.field(
                "  Code",
                &format!("{code_files} files, {code_symbols} symbols"),
            )?;
            fmt.field(
                "  Code coverage",
                &format!(
                    "{indexed_files}/{eligible_files} files, {file_lag} lagging, {failed_files} failed, HEAD {}",
                    match head_lag {
                        Some(true) => "behind",
                        Some(false) => "current",
                        None => "unknown",
                    }
                ),
            )?;
            fmt.field(
                "  Code vectors",
                &format!(
                    "{}/{} vectorized, {} pending, {} failed{}",
                    code_vectors.vectorized,
                    code_vectors.eligible,
                    code_vectors.pending,
                    code_vectors.failed,
                    // Pending that nothing has asked for is a different fact
                    // from pending that is queued and waiting its turn.
                    if code_vectors.unqueued > 0 {
                        format!(" ({} never queued)", code_vectors.unqueued)
                    } else {
                        String::new()
                    }
                ),
            )?;
        }
        fmt.newline()?;
        fmt.subheading("Configuration")?;
        section_rule(&mut fmt)?;
        fmt.field("  Sync enabled", &config.sync.enabled.to_string())?;
        fmt.field("  Sync target", &config.sync.target)?;
        fmt.field("  Min helpful", &config.sync.min_helpful.to_string())?;

        if Config::is_sync_disabled() {
            fmt.newline()?;
            fmt.warning("Sync disabled via environment")?;
        }

        // cas-e477: supervisors of this repo on any machine, via Cassy Cloud.
        // Verbose only: the one-line summary and --json stay offline.
        fmt.newline()?;
        fmt.subheading("Peers")?;
        section_rule(&mut fmt)?;
        // cas-f707: never list the session running this command as its own peer.
        let self_id = crate::cloud::peers::cli_self_id(cas_root);
        for line in crate::cloud::peers::peers_section(cas_root, self_id.as_deref()).lines() {
            fmt.write_raw(&format!("  {line}"))?;
            fmt.newline()?;
        }

        // Show recent entries
        if !entries.is_empty() {
            fmt.newline()?;
            fmt.subheading("Recent entries")?;
            section_rule(&mut fmt)?;
            for entry in entries.iter().take(5) {
                let score = entry.feedback_score();
                let score_str = if score > 0 {
                    format!("+{score}")
                } else {
                    score.to_string()
                };
                let line = format!("{} [{}] {}", entry.id, score_str, entry.preview(40));
                if score > 0 {
                    let color = fmt.theme().palette.status_success;
                    fmt.write_colored(&format!("  {line}"), color)?;
                } else if score < 0 {
                    let color = fmt.theme().palette.status_error;
                    fmt.write_colored(&format!("  {line}"), color)?;
                } else {
                    fmt.write_raw(&format!("  {line}"))?;
                }
                fmt.newline()?;
            }
        }
    } else {
        // One-line summary
        let code_part = if code_symbols > 0 {
            format!(", {code_symbols} code symbols")
        } else {
            String::new()
        };
        println!(
            "cas: {total_entries} entries, {total_rules} rules ({proven_rules} proven), {high_value} high-value{code_part}"
        );
    }

    Ok(())
}

/// The rule under a `cas status --verbose` section heading: box drawing on a
/// UTF-8 locale, ASCII hyphens otherwise (`LC_ALL=C`), so a C-locale
/// terminal never receives bytes it cannot show (cas-867a).
fn section_rule(fmt: &mut Formatter<'_>) -> std::io::Result<()> {
    let mark = if fmt.unicode() { "\u{2500}" } else { "-" };
    fmt.write_muted(&mark.repeat(40))?;
    fmt.newline()
}

mod workflow_hooks {
    use std::path::{Path, PathBuf};

    use cas_types::{Task, WorkTarget};

    use crate::mcp::tools::core::task::{
        lifecycle::{merge_close::{self, CassyMergeClose}, review_loop, review_tier},
        repo_context, resolve_agent_identity,
    };
    use crate::ui::factory::{OperatorReplyPayload, OperatorTurnKind};
    use crate::{
        fast_lane, fast_lane_walk, finding_triage, github_issue_attach, issue_reconcile,
        peer_ask_gate,
    };

    impl peer_ask_gate::PeerAskHooks for peer_ask_gate::Application {
        fn is_local_agent(&self, store: &dyn cas_store::AgentStore, token: &str) -> bool {
            resolve_agent_identity(store, token).is_some()
        }
    }

    impl issue_reconcile::IssueReconcileHooks for issue_reconcile::Application {
        type DeliveryClose = CassyMergeClose;

        fn blocks_issue_close(&self, close: &Self::DeliveryClose) -> bool {
            matches!(close, CassyMergeClose::Held(_) | CassyMergeClose::NotEligible)
        }
    }

    impl fast_lane::FastLaneHooks for fast_lane::Application {
        const FINDING_LABEL: &'static str = review_loop::FINDING_LABEL;

        fn adversarial_tier_reason(&self, paths: &[String]) -> Option<String> {
            match review_tier::tier_for_paths(paths) {
                Some((review_tier::VerificationTier::Adversarial, reason)) => Some(reason),
                _ => None,
            }
        }
    }

    impl fast_lane_walk::FastLaneWalkHooks for fast_lane_walk::Application {
        fn operator_ask_payload(
            &self,
            message: String,
            summary: String,
            options: Vec<String>,
        ) -> serde_json::Result<String> {
            serde_json::to_string(&OperatorReplyPayload {
                schema_version: 2,
                reply_to: None,
                message,
                summary,
                device_id: "*".into(),
                operator_label: None,
                kind: OperatorTurnKind::Ask,
                options,
                attachments: Vec::new(),
                reply_to_session: None,
                task_id: None,
            })
        }

        fn delivery_repo_target(
            &self,
            root: &Path,
            target: &WorkTarget,
        ) -> Result<(PathBuf, String), String> {
            let context = repo_context::resolve_repo_context(root, target)?;
            Ok((context.repo_root, context.target_branch))
        }

        fn return_delivery_for_source_fix(
            &self,
            root: &Path,
            owner: &str,
            task: &Task,
            repo: &Path,
            target: &str,
            reason: &str,
        ) -> Result<String, String> {
            merge_close::return_merged_delivery_for_source_fix(root, owner, task, repo, target, reason)
        }
    }

    impl github_issue_attach::IssueAttachmentHooks for github_issue_attach::Application {
        fn redact_known_credentials(&self, input: &str) -> String {
            crate::mcp::tools::service::agent_search_system::system::redact_known_credentials(input)
        }
    }

    impl finding_triage::FindingTriageHooks for finding_triage::Application {
        fn task_metadata_repo(&self, root: &Path, task: &Task) -> Result<PathBuf, String> {
            repo_context::resolve_task_metadata_repo(root, task)
        }
    }

    #[cfg(test)]
    mod test_hooks {
        use super::*;
        use crate::epic_design_review::{self, DesignReviewTestHooks, TestCore, TestStaffingService};
        use crate::mcp::{CasCore, CasService, tools::TaskStartRequest};
        use crate::peer_ask_gate::{OperatorNotice, PeerAskTestHooks, TestMerge};
        use rmcp::{ErrorData, handler::server::wrapper::Parameters, model::CallToolResult};
        use serde_json::Value;
        use std::sync::Arc;

        impl PeerAskTestHooks for peer_ask_gate::Application {
            fn operator_notice(&self, prompt: &str) -> serde_json::Result<OperatorNotice> {
                let payload: OperatorReplyPayload = serde_json::from_str(prompt)?;
                Ok(OperatorNotice {
                    kind: payload.kind.as_str(),
                    summary: payload.summary,
                    message: payload.message,
                })
            }

            fn merge_core(&self, root: &Path, supervisor: String) -> impl TestMerge {
                let core = CasCore::with_daemon(root.to_path_buf(), None, None);
                core.set_agent_id_for_testing(supervisor);
                core
            }
        }

        impl TestMerge for CasCore {
            async fn merge(&self, branch: &str, task: &str) -> Result<CallToolResult, ErrorData> {
                self.worktree_merge(branch, false, Some(task), false, Some(false), false, None)
                    .await
            }
        }

        impl DesignReviewTestHooks for epic_design_review::Application {
            fn core(&self, root: &Path) -> impl TestCore {
                CasCore::with_daemon(root.to_path_buf(), None, None)
            }

            fn staffing_service(&self, root: &Path) -> impl TestStaffingService {
                let core = CasCore::with_daemon(root.to_path_buf(), None, None);
                CasService::new(
                    core,
                    #[cfg(feature = "mcp-proxy")]
                    None,
                )
            }
        }

        impl TestCore for CasCore {
            fn open_task_store(&self) -> Result<Arc<dyn cas_store::TaskStore>, ErrorData> {
                CasCore::open_task_store(self)
            }

            fn open_agent_store(&self) -> Result<Arc<dyn cas_store::AgentStore>, ErrorData> {
                CasCore::open_agent_store(self)
            }

            fn set_agent_id_for_testing(&self, agent: String) {
                CasCore::set_agent_id_for_testing(self, agent);
            }

            async fn start(&self, id: &str) -> Result<(), ErrorData> {
                self.cas_task_start_with_options(Parameters(TaskStartRequest {
                    id: id.into(),
                    brief: Some(true),
                    force: None,
                }))
                .await
                .map(drop)
            }

            async fn create(&self, request: Value) -> Result<(), ErrorData> {
                self.cas_task_create(Parameters(serde_json::from_value(request).unwrap()))
                    .await
                    .map(drop)
            }

            async fn update(&self, request: Value) -> Result<(), ErrorData> {
                self.cas_task_update(Parameters(serde_json::from_value(request).unwrap()))
                    .await
                    .map(drop)
            }
        }

        impl TestStaffingService for CasService {
            async fn spawn_workers(&self, session: &str, request: Value) -> Result<(), ErrorData> {
                self.factory_spawn_workers_in(
                    &crate::ops::fleet::FleetContext::operator(session),
                    serde_json::from_value(request).unwrap(),
                )
                .await
                .map(drop)
            }
        }
    }
}

#[cfg(test)]
mod cas_867a_tests {
    use super::*;
    use crate::test_env_guard::TestEnvGuard;

    fn rule_under(locale: &str) -> String {
        let _env = TestEnvGuard::with_vars(&[("LC_ALL", locale)]);
        let mut buf = Vec::new();
        {
            let mut fmt = Formatter::plain(&mut buf);
            section_rule(&mut fmt).unwrap();
        }
        String::from_utf8(buf).unwrap()
    }

    #[test]
    fn cas_867a_section_rules_fall_back_to_ascii_under_a_c_locale() {
        let c = rule_under("C");
        assert!(c.is_ascii(), "{c:?}");
        assert_eq!(c.trim_end(), "-".repeat(40));

        let utf8 = rule_under("en_US.UTF-8");
        assert_eq!(utf8.trim_end(), "\u{2500}".repeat(40));
    }
}
