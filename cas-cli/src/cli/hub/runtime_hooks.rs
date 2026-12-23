//! Bind the hub to the same services used by the command line and MCP.
use axum::response::IntoResponse;

use crate::cli::{factory, ledger, limits};
use crate::hub::{EndSessionReceiptOutcome, HubRuntimeHooks, UsageReading};
use crate::mcp::tools::service::agent_liveness;

pub(super) fn application_hooks() -> HubRuntimeHooks {
    HubRuntimeHooks {
        worker_stale_secs: agent_liveness::WORKER_STALE_SECS,
        quality_reports: ledger::quality_reports,
        end_session: |birth| {
            Ok(match factory::end_supervisor_session(birth)? {
                factory::EndSessionOutcome::NotFound => None,
                factory::EndSessionOutcome::Ended => Some(EndSessionReceiptOutcome::Ended),
                factory::EndSessionOutcome::CleanedStale => {
                    Some(EndSessionReceiptOutcome::CleanedStale)
                }
            })
        },
        summarize_account: limits::summarize_account_at,
        check_usage: |home, provider, dir| {
            axum::Json(limits::check_account_usage(home, provider, dir)).into_response()
        },
        gateway_reason: limits::gateway_reason,
        account_usage: |provider, dir| limits::account_usage(provider, dir).into(),
        grok_usage: |home| limits::grok_usage(home).into(),
        antigravity_usage: || limits::antigravity_usage().into(),
        opencode_usage,
    }
}

/// The context an OpenCode supervisor's last model call used, as the plugin recorded it.
fn opencode_usage(root: &std::path::Path, session: &str) -> UsageReading {
    use cas_observe::context_usage::read_context_usage_from_tail_for_cli;
    let usage = cas_observe::opencode_liveness::transcript_path(root, session)
        .and_then(|path| read_context_usage_from_tail_for_cli(&path, cas_mux::SupervisorCli::OpenCode));
    let window = usage.and_then(|usage| usage.model_context_window).filter(|window| *window > 0);
    UsageReading {
        observed_at: usage.map(|_| chrono::Utc::now()),
        windows: usage.zip(window).into_iter().map(|(usage, window)| crate::account_registry::UsageWindow {
            name: "Context".into(),
            used_percent: Some((usage.input_tokens as f64 * 100.0 / window as f64).min(100.0)),
            resets_at: None,
        }).collect(),
        rejected: false,
        note: match (usage, window) {
            (None, _) => Some("OpenCode has not finished a model call in this session yet.".into()),
            (Some(usage), None) => Some(format!("The context holds {} tokens. OpenCode gives no limit for this model.", usage.input_tokens)),
            _ => None,
        },
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn opencode_usage_is_the_share_of_context_the_last_model_call_used() {
        let dir = tempfile::tempdir().unwrap();
        let read = |rows: &str| {
            let path = dir.path().join("opencode/sessions/s1.jsonl");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, rows).unwrap();
            let usage = super::opencode_usage(dir.path(), "s1");
            (usage.windows.first().and_then(|window| window.used_percent), usage.note)
        };
        // Rows as the plugin wrote them on OpenCode 2.6.7.
        let step = |input: u64, window: &str| format!(r#"{{"type":"step_usage","id":"m","model":{{"id":"stand-in","providerID":"p"}},"tokens":{{"input":{input},"output":24,"reasoning":7,"cache":{{"read":2300,"write":700}}}}{window}}}"#);
        let limit = r#","window":100000"#;
        let ended = r#"{"type":"turn_ended","outcome":"succeeded","text":"Done."}"#;
        assert_eq!(read(&format!("{}\n{}\n{ended}\n", step(50_000, limit), step(17_000, limit))), (Some(20.0), None));
        assert!(matches!(read(&format!("{}\n", step(17_000, ""))), (None, Some(note)) if note.contains("20000 tokens")));
        assert!(matches!(read(&format!("{ended}\n")), (None, Some(note)) if note.contains("not finished a model call")));
    }
}
