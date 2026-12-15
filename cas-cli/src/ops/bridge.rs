//! Compose the bridge with the command line and the same status evidence as MCP.

use std::path::Path;
use std::sync::LazyLock;

use anyhow::Result;

use crate::bridge::server::ServerOptions;
use crate::bridge::server::session::{DeliveryBudget, RepoContext, StatusServices, read_status};
use crate::bridge::server::types::StatusJson;
use crate::cli::Cli;
use crate::cli::bridge::ServeArgs;
use crate::mcp::tools::core::task::{lifecycle::close_ops, repo_context};
use crate::mcp::tools::service::factory_ops;
pub(crate) use close_ops::effective_close_work_target;
use crate::ui::factory::SessionInfo;

pub fn serve(args: &ServeArgs, cli: &Cli) -> Result<()> {
    ServerOptions {
        bind: args.bind.clone(),
        port: args.port,
        cas_root: args.cas_root.clone(),
        token: args.token.clone(),
        no_auth: args.no_auth,
        cors_allow_origin: args.cors_allow_origin.clone(),
        json: cli.json,
    }
    .serve()
}

pub(crate) fn build_status_json_within(
    session: &SessionInfo,
    cas_root: &Path,
    activity_limit: usize,
    budget: DeliveryBudget,
) -> Result<StatusJson> {
    static SERVICES: LazyLock<StatusServices<close_ops::RefTips>> =
        LazyLock::new(|| StatusServices {
            dedupe_agents: factory_ops::dedupe_authoritative_agents,
            worker_liveness: |root, agent, now, stall_secs| {
                factory_ops::worker_liveness_for_agent(root, agent, now, stall_secs)
                    .state
                    .as_str()
            },
            resolve_repo: |root, target| {
                repo_context::resolve_repo_context(root, target).map(|context| RepoContext {
                    repo_root: context.repo_root,
                    target_branch: context.target_branch,
                })
            },
            tip_cache: Default::default(),
            read_tips: close_ops::RefTips::read,
            fingerprint: close_ops::RefTips::fingerprint,
            ancestry_merges: close_ops::collect_epic_ancestry_merges,
            commit_landed: close_ops::commit_landed,
            commit_time: close_ops::commit_time,
            standalone_verdict: |record, context, budget| {
                let collection = close_ops::collect_epic_branch_statuses_with_options(
                    std::slice::from_ref(record),
                    &context.target_branch,
                    &context.repo_root,
                    close_ops::EpicStatusOptions {
                        offset: 0,
                        limit: Some(1),
                        summary: false,
                        budget,
                    },
                );
                let row = collection.statuses.first()?;
                if row.content_check_error.is_some() {
                    return None;
                }
                let checked = !row.refs_unresolved;
                let merged = checked
                    && (row.recorded_anchor.is_some() || row.factory_branch.is_some())
                    && row.unmerged_count == 0
                    && row.dropped_paths.is_empty();
                Some((checked, merged))
            },
        });
    read_status(session, cas_root, activity_limit, budget, &SERVICES)
}
