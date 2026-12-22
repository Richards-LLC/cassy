//! Report a harness usage limit without changing its account or restarting it.
use std::path::Path;

use cas_factory_ops::worker_cli::{supervisor_cli_from_agent, worker_cli_from_agent};

use super::transcripts::{
    normalized_worker_account_path, resolve_worker_transcript_path_for_account,
    worker_transcript_path_for_agent,
};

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

/// Account health read from the worker's own transcript.
///
/// The sibling of [`worker_usage_limit_evidence`] for the failure that hides
/// even better than an exhausted account: a harness that cannot authenticate
/// ends its first turn in about a second and then heartbeats forever, so the
/// worker reads as live, assigned and merely slow (cas-8a55).
pub fn worker_auth_failure_evidence(
    cas_root: &std::path::Path,
    agent: &cas_types::Agent,
) -> crate::factory_auth_health::AuthFailureEvidence {
    auth_failure_evidence_at(
        worker_transcript_path_for_agent(cas_root, agent).as_deref(),
        worker_cli_from_agent(agent),
    )
}

/// GH #1319: account health of a supervisor's own harness, read from its
/// transcript. A logged-out supervisor heartbeats like a healthy one while
/// every turn it is given ends in "Login expired · Please run /login".
pub fn supervisor_auth_failure_evidence(
    cas_root: &std::path::Path,
    agent: &cas_types::Agent,
) -> crate::factory_auth_health::AuthFailureEvidence {
    let cli = supervisor_cli_from_agent(agent);
    let project = agent
        .metadata
        .get("clone_path")
        .filter(|path| !path.trim().is_empty())
        .cloned()
        .or_else(|| cas_root.parent().map(|path| path.to_string_lossy().into_owned()));
    let transcript = resolve_worker_transcript_path_for_account(
        project.as_deref(),
        agent.cc_session_id.as_deref().unwrap_or(&agent.id),
        cli,
        agent.metadata.get("supervisor_account_dir").map(String::as_str),
    );
    // cas-2db0: this runs on every presence heartbeat. Re-read the tail only
    // when the transcript's mtime or size moved since the last beat.
    type Seen = (std::time::SystemTime, u64, crate::factory_auth_health::AuthFailureEvidence);
    static SCANS: std::sync::LazyLock<
        std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, Seen>>,
    > = std::sync::LazyLock::new(Default::default);
    let Some(path) = transcript else {
        return auth_failure_evidence_at(None, cli);
    };
    let stamp = std::fs::metadata(&path)
        .ok()
        .and_then(|meta| Some((meta.modified().ok()?, meta.len())));
    if let Some((modified, len)) = stamp
        && let Some((seen_modified, seen_len, evidence)) =
            SCANS.lock().ok().and_then(|scans| scans.get(&path).cloned())
        && (seen_modified, seen_len) == (modified, len)
    {
        return evidence;
    }
    let evidence = auth_failure_evidence_at(Some(&path), cli);
    if let (Some((modified, len)), Ok(mut scans)) = (stamp, SCANS.lock()) {
        // cas-ceeb: one entry per supervisor transcript this process has
        // seen; a session churn past the bound starts the cache afresh.
        const MAX_SCANS: usize = 64;
        if scans.len() >= MAX_SCANS && !scans.contains_key(&path) {
            scans.clear();
        }
        scans.insert(path, (modified, len, evidence.clone()));
    }
    evidence
}

pub fn auth_failure_evidence_at(
    transcript: Option<&std::path::Path>,
    cli: cas_mux::SupervisorCli,
) -> crate::factory_auth_health::AuthFailureEvidence {
    use crate::factory_auth_health::AuthFailureEvidence;
    let Some(tail) = transcript.and_then(read_transcript_tail) else {
        return AuthFailureEvidence::Unavailable;
    };
    match cli {
        cas_mux::SupervisorCli::Codex => {
            crate::factory_auth_health::codex_rollout_auth_failure(&tail)
        }
        cas_mux::SupervisorCli::Claude => {
            crate::factory_auth_health::claude_transcript_auth_failure(&tail)
        }
        cas_mux::SupervisorCli::Agy => {
            crate::factory_auth_health::agy_transcript_auth_failure(&tail)
        }
        // Harnesses without a transcript reader must not be reported as
        // failing on evidence nobody collected.
        _ => AuthFailureEvidence::Unavailable,
    }
}

/// Bounded tail read shared by the transcript scanners. A transcript can grow
/// without limit; the terminal records that matter are always at its end.
pub fn read_transcript_tail(path: &std::path::Path) -> Option<String> {
    crate::worker_liveness::read_jsonl_tail(path, 256 * 1024).map(|(_, tail)| tail)
}
