//! Report a harness usage limit without changing its account or restarting it.
use std::path::Path;

use cas_factory_ops::worker_cli::worker_cli_from_agent;

use super::transcripts::normalized_worker_account_path;

/// The episode survives registration changes when the same transcript resumes.
pub fn episode_key(session: &str, worker: &str, first_evidence: &str) -> String {
    serde_json::json!([session, worker, first_evidence]).to_string()
}

/// Called on the store worker. Only the exhausted account is read: there is no
/// replacement selection, recipe mutation, transcript copy or lifecycle request.
pub fn record_usage_limit(
    root: &Path,
    agent_id: &str,
    occurrence: &str,
) -> anyhow::Result<String> {
    // A repeated report replays the notice the supervisor already received,
    // without reading provider usage again. A legacy row with a request id
    // recorded an obsolete 'queued switch' decision, so it is re-described
    // under the current report-only policy instead.
    let episodes = crate::store::open_spawn_queue_store(root)?;
    if let Some((None, stored)) = episodes.limit_episode(occurrence)? {
        return Ok(stored);
    }
    let agent = crate::store::open_agent_store(root)?.get(agent_id)?;
    anyhow::ensure!(agent.role == cas_types::AgentRole::Worker, "not a worker");
    // Grok has no reader: `grok usage` prints the plan's limit only on Grok's
    // background-service route, and Cassy's workers run its shell route, where it
    // exits 1 (docs/notes/grok-changelog-diary.md). The notice says so.
    // Antigravity (`agy`) has no per-account folder; use any fresh in-process
    // cached reading without blocking the store worker on a live CLI spawn.
    let (who, windows, none_why) = match worker_cli_from_agent(&agent) {
        cas_mux::SupervisorCli::Claude => {
            provider_usage_context(&agent, crate::accounts::Provider::Claude)?
        }
        cas_mux::SupervisorCli::Codex => {
            provider_usage_context(&agent, crate::accounts::Provider::Codex)?
        }
        cas_mux::SupervisorCli::Grok => ("grok".to_owned(), Vec::new(), "not reported by Grok"),
        cas_mux::SupervisorCli::Agy => {
            let now = chrono::Utc::now();
            let windows = crate::account_registry::usage::usage_cache()
                .lock()
                .ok()
                .and_then(|cache| {
                    cache
                        .get(&("antigravity", std::path::PathBuf::new()))
                        .cloned()
                })
                .filter(|usage| {
                    usage.observed_at.is_some_and(|at| {
                        (0..crate::account_registry::usage::CLAUDE_SNAPSHOT_MAX_AGE)
                            .contains(&now.signed_duration_since(at).num_seconds())
                    })
                })
                .map(|usage| usage.windows)
                .unwrap_or_default();
            let gateway = agent
                .metadata
                .get("worker_transport")
                .is_some_and(|route| route == "gateway");
            let who = if gateway {
                "antigravity (Home Gateway)".to_owned()
            } else {
                "antigravity".to_owned()
            };
            let none_why = if gateway {
                "Home Gateway / Antigravity usage unavailable"
            } else {
                "Antigravity usage unavailable"
            };
            (who, windows, none_why)
        }
        _ => anyhow::bail!("unsupported usage-limit provider"),
    };
    let task_ids: Vec<_> = crate::store::open_task_store(root)?
        .list(None)?
        .into_iter()
        .filter(|task| cas_types::task_assignee_matches(task.assignee.as_deref(), &agent.id, &agent.name) && !task.is_terminal())
        .map(|task| task.id)
        .collect();
    let tasks = if task_ids.is_empty() {
        "none held".to_owned()
    } else {
        task_ids.join(", ")
    };
    let mut detail = crate::cloud::presence::wrap_line(&format!(
        "Worker {} ({who}), task {tasks}: usage limit; waiting for reset. No restart queued.",
        agent.name
    ));
    let now = chrono::Utc::now();
    if windows.is_empty() {
        detail.push_str(&format!("reset time unavailable ({none_why}).\n"));
    }
    for window in windows {
        detail.push_str(&crate::account_registry::usage::window_summary(&window, now));
        detail.push('\n');
        match window.resets_at {
            Some(reset) => detail.push_str(&format!(
                "{} reset: {}\n",
                window.name,
                reset
                    .with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %I:%M %p %Z")
            )),
            None => detail.push_str(&format!("{} reset time unavailable.\n", window.name)),
        }
    }
    let detail = detail.trim_end().to_owned();
    // A concurrent writer may have stored this occurrence first; its text wins.
    Ok(match episodes.record_limit_episode(occurrence, &detail)? {
        (None, stored) => stored,
        (Some(_), _) => detail,
    })
}

fn provider_usage_context(
    agent: &cas_types::Agent,
    provider: crate::accounts::Provider,
) -> anyhow::Result<(String, Vec<crate::account_registry::UsageWindow>, &'static str)> {
    let home = dirs::home_dir().ok_or_else(|| anyhow::anyhow!("account home unavailable"))?;
    let folder = agent
        .metadata
        .get("worker_account_dir")
        .map(|raw| normalized_worker_account_path(raw))
        .unwrap_or_else(|| {
            home.join(if provider == crate::accounts::Provider::Claude {
                ".claude"
            } else {
                ".codex"
            })
        });
    let account = crate::account_registry::account(provider, &home, folder);
    let account_name = if account.display_name == account.name {
        account.name.clone()
    } else {
        format!("{} ({})", account.display_name, account.name)
    };
    // The same reader as spawn selection: the home gateway's, when it's on.
    let windows =
        match crate::account_registry::gateway_reading(&home, provider, &account.folder) {
            Some(read) => read.windows,
            None => crate::account_registry::usage::account_usage(provider, &account.folder).windows,
        };
    Ok((
        format!("{} account {account_name}", provider.name()),
        windows,
        "provider usage unavailable",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// cas-3c50 & cas-e8ac: Grok and Antigravity (`agy`) workers used to fail
    /// with "unsupported usage-limit provider", giving the supervisor a bare
    /// error instead of a durable notice naming their held task.
    #[test]
    fn grok_and_agy_worker_limits_are_reported_with_held_tasks() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = tempfile::TempDir::new().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        for (id, name, cli, transport, expected_who) in [
            ("grok-id", "grok-worker", "grok", None, "(grok)"),
            ("agy-id", "agy-worker", "agy", None, "(antigravity)"),
            (
                "agy-gw-id",
                "agy-gw-worker",
                "agy",
                Some("gateway"),
                "(antigravity (Home Gateway))",
            ),
        ] {
            let mut worker = cas_types::Agent::new_with_role(
                id.into(),
                name.into(),
                cas_types::AgentRole::Worker,
            );
            worker.metadata.insert("worker_cli".into(), cli.into());
            if let Some(route) = transport {
                worker.metadata.insert("worker_transport".into(), route.into());
            }
            crate::store::open_agent_store(&root)
                .unwrap()
                .register(&worker)
                .unwrap();
            let task_id = format!("cas-held-{id}");
            let mut task = cas_types::Task::new(task_id.clone(), "held task".into());
            task.assignee = Some(name.into());
            crate::store::open_task_store(&root)
                .unwrap()
                .add(&task)
                .unwrap();

            let occurrence = episode_key("session", name, "first");
            let notice = record_usage_limit(&root, id, &occurrence).unwrap();
            assert!(
                notice.contains(name) && notice.contains(&task_id) && notice.contains(expected_who),
                "{cli}: {notice}"
            );
            assert!(notice.contains("No restart queued."), "{cli}: {notice}");
            assert_eq!(
                record_usage_limit(&root, id, &occurrence).unwrap(),
                notice
            );
        }
    }
}
