//! Report a harness usage limit without changing its account or restarting it.
use super::*;
use std::path::Path;

/// The episode survives registration changes when the same transcript resumes.
pub(crate) fn episode_key(session: &str, worker: &str, first_evidence: &str) -> String {
    serde_json::json!([session, worker, first_evidence]).to_string()
}

/// Called on the store worker. Only the exhausted account is read: there is no
/// replacement selection, recipe mutation, transcript copy or lifecycle request.
pub(crate) fn record_usage_limit(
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
    let provider = match worker_cli_from_agent(&agent) {
        cas_mux::SupervisorCli::Claude => Some(crate::accounts::Provider::Claude),
        cas_mux::SupervisorCli::Codex => Some(crate::accounts::Provider::Codex),
        cas_mux::SupervisorCli::Grok => None,
        _ => anyhow::bail!("unsupported usage-limit provider"),
    };
    let (who, windows, none_why) = match provider {
        Some(provider) => {
            let home =
                dirs::home_dir().ok_or_else(|| anyhow::anyhow!("account home unavailable"))?;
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
                    None => crate::cli::limits::account_usage(provider, &account.folder).windows,
                };
            (
                format!("{} account {account_name}", provider.name()),
                windows,
                "provider usage unavailable",
            )
        }
        None => ("grok".to_owned(), Vec::new(), "not reported by Grok"),
    };
    let task_ids: Vec<_> = crate::store::open_task_store(root)?
        .list(None)?
        .into_iter()
        .filter(|task| task.assignee.as_deref() == Some(&agent.name) && !task.is_terminal())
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
        detail.push_str(&crate::cli::limits::window_summary(&window, now));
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

#[cfg(test)]
mod tests {
    use super::*;

    /// cas-3c50: a Grok worker's limit used to fail with "unsupported usage-limit
    /// provider", so the supervisor got a bare error instead of a notice.
    #[test]
    fn grok_worker_notice_says_usage_is_not_reported_by_grok() {
        let _env = crate::test_support::TestEnvGuard::temp_home();
        let temp = tempfile::TempDir::new().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let mut worker = cas_types::Agent::new_with_role(
            "grok-id".into(),
            "grok-worker".into(),
            cas_types::AgentRole::Worker,
        );
        worker.metadata.insert("worker_cli".into(), "grok".into());
        crate::store::open_agent_store(&root)
            .unwrap()
            .register(&worker)
            .unwrap();
        let mut task = cas_types::Task::new("cas-held".into(), "held task".into());
        task.assignee = Some("grok-worker".into());
        crate::store::open_task_store(&root)
            .unwrap()
            .add(&task)
            .unwrap();

        let notice = record_usage_limit(
            &root,
            "grok-id",
            &episode_key("session", "grok-worker", "first"),
        )
        .unwrap();
        let notice = notice.split_whitespace().collect::<Vec<_>>().join(" ");
        assert_eq!(
            notice,
            "Worker grok-worker (grok), task cas-held: usage limit; waiting for reset. No restart queued. reset time unavailable (not reported by Grok).",
        );
    }
}
