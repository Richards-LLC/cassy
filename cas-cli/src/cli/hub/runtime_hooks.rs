//! Bind the hub to the same services used by the command line and MCP.
use axum::response::IntoResponse;

use crate::cli::{account_picker, factory, ledger, limits};
use crate::hub::{EndSessionReceiptOutcome, HubRuntimeHooks};
use crate::mcp::tools::service::{agent_liveness, factory_ops};

pub(super) fn application_hooks() -> HubRuntimeHooks {
    HubRuntimeHooks {
        #[cfg(unix)]
        socket_path: crate::mcp::socket::socket_path,
        authoritative_agents: |agents| factory_ops::dedupe_authoritative_agents(agents).0,
        supervisor_live: |agent| {
            agent_liveness::evaluate_supervision_liveness_with(
                agent,
                false,
                agent_liveness::WORKER_STALE_SECS,
            )
            .is_live()
        },
        worker_stale_secs: agent_liveness::WORKER_STALE_SECS,
        quality_reports: ledger::quality_reports,
        end_session: |name| {
            Ok(match factory::end_session_by_name(name)? {
                factory::EndSessionOutcome::NotFound => None,
                factory::EndSessionOutcome::Ended => Some(EndSessionReceiptOutcome::Ended),
                factory::EndSessionOutcome::CleanedStale => {
                    Some(EndSessionReceiptOutcome::CleanedStale)
                }
            })
        },
        validate_profile: account_picker::validate_new_profile_name,
        summarize_account: limits::summarize_account_at,
        check_usage: |home, provider, dir| {
            axum::Json(limits::check_account_usage(home, provider, dir)).into_response()
        },
        gateway_reason: limits::gateway_reason,
        account_usage: |provider, dir| limits::account_usage(provider, dir).into(),
        grok_usage: |home| limits::grok_usage(home).into(),
        antigravity_usage: || limits::antigravity_usage().into(),
    }
}
