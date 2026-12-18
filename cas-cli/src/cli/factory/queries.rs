use std::io;

use crate::cli::{Cli, ListArgs};
use crate::store::{find_cas_root_from, open_agent_store, open_prompt_queue_store};
use crate::ui::components::{Formatter, Renderable, StatusLine, Verdict};
use crate::ui::factory::{SessionInfo, SessionManager, list_sessions};
use crate::ui::theme::{ActiveTheme, Icons};
use anyhow::{Result, anyhow, bail};
use cas_factory::{DirectorData, SessionType};
use cas_types::{AgentStatus, Event};
use serde::Serialize;

/// List running factory sessions
pub fn execute_list(cli: &Cli, args: &ListArgs) -> Result<()> {
    let mut sessions = list_sessions()?;

    if args.running_only {
        sessions.retain(|s| s.is_running);
    }
    if args.attachable_only {
        sessions.retain(|s| s.can_attach());
    }
    if let Some(ref name) = args.name {
        sessions.retain(|s| &s.name == name);
    }
    if let Some(ref project_dir) = args.project_dir {
        let project_dir = project_dir.to_string_lossy();
        sessions.retain(|s| {
            s.metadata
                .project_dir
                .as_ref()
                .map(|p| p == project_dir.as_ref())
                .unwrap_or(false)
        });
    }

    if sessions.is_empty() {
        if cli.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&SessionListJson::new(vec![]))?
            );
            return Ok(());
        }

        let theme = ActiveTheme::default();
        let mut stdout = io::stdout();
        let mut fmt = Formatter::stdout(&mut stdout, theme);
        StatusLine::info("No factory sessions found.").render(&mut fmt)?;
        fmt.newline()?;
        fmt.info("Start a new session with: cas")?;
        return Ok(());
    }

    if cli.json {
        let json_sessions: Vec<SessionJson> = sessions
            .iter()
            .map(|s| SessionJson::from_session_info(s, cli.full))
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&SessionListJson::new(json_sessions))?
        );
        return Ok(());
    }

    let theme = ActiveTheme::default();
    let mut stdout = io::stdout();
    let mut fmt = Formatter::stdout(&mut stdout, theme);

    fmt.heading("Factory sessions")?;
    fmt.newline()?;

    let mut has_orphaned = false;

    for session in sessions {
        let is_orphaned = session.is_running && !session.socket_exists;
        if is_orphaned {
            has_orphaned = true;
        }

        let status_label = session.status_label();

        let summary = session.to_session_summary();
        let type_badge = session_type_badge_plain(summary.session_type);

        fmt.bullet(&format!(
            "{status_label} {type_badge} {} (workers: {}, pid: {})",
            session.name,
            session.worker_count(),
            session.metadata.daemon_pid
        ))?;

        if let Some(ref project_dir) = session.metadata.project_dir {
            let short_path: String = std::path::Path::new(project_dir)
                .iter()
                .rev()
                .take(2)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .map(|s| s.to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            fmt.write_muted(&format!("      {short_path}"))?;
            fmt.newline()?;
        }

        if let Some(ref epic) = session.metadata.epic_id {
            fmt.write_muted(&format!("      Epic: {epic}"))?;
            fmt.newline()?;
        }
    }

    fmt.newline()?;
    fmt.info("Attach with: cas attach <name>")?;
    fmt.info("Kill with:   cas kill <name>")?;
    fmt.info("Kill all:    cas kill-all")?;

    if has_orphaned {
        fmt.newline()?;
        StatusLine::warning("Orphaned sessions will be auto-cleaned on next `cas` start.")
            .render(&mut fmt)?;
    }

    Ok(())
}

pub(super) fn execute_sessions(cli: &Cli, attachable_only: bool) -> Result<()> {
    let mut sessions = list_sessions()?;
    if attachable_only {
        sessions.retain(|s| s.can_attach());
    }

    if cli.json {
        let json_sessions: Vec<SessionJson> = sessions
            .iter()
            .map(|s| SessionJson::from_session_info(s, cli.full))
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&SessionListJson::new(json_sessions))?
        );
        return Ok(());
    }

    execute_list(
        cli,
        &ListArgs {
            attachable_only,
            ..Default::default()
        },
    )
}

pub(super) fn execute_agents(
    cli: &Cli,
    session_name: Option<&str>,
    project_dir: Option<&std::path::Path>,
    all: bool,
    cas_root_override: Option<&std::path::Path>,
) -> Result<()> {
    let project_dir = resolve_project_dir(project_dir)?;
    let session = resolve_session(session_name, &project_dir)?;
    let cas_root = cas_root_override
        .map(std::path::Path::to_path_buf)
        .map(Ok)
        .unwrap_or_else(|| cas_root_for_session(&session))?;

    let store = open_agent_store(&cas_root)?;
    let agents = store.list(Some(AgentStatus::Active))?;

    let allowed_names = session_agent_name_set(&session);
    let now = chrono::Utc::now();
    let mut out: Vec<AgentJson> = agents
        .into_iter()
        .filter(|a| all || allowed_names.contains(&a.name))
        .map(|a| AgentJson {
            id: a.id.clone(),
            name: a.name.clone(),
            role: format!("{:?}", a.role).to_lowercase(),
            status: format!("{:?}", a.status).to_lowercase(),
            last_heartbeat_rfc3339: a.last_heartbeat.to_rfc3339(),
            seconds_since_heartbeat: (now - a.last_heartbeat).num_seconds(),
            metadata: a.metadata.clone(),
        })
        .collect();

    out.sort_by(|a, b| a.name.cmp(&b.name));

    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&AgentsJson {
                schema_version: 1,
                session: SessionJson::from_session_info(&session, cli.full),
                agents: out,
            })?
        );
        return Ok(());
    }

    let theme = ActiveTheme::default();
    let mut stdout = io::stdout();
    let mut fmt = Formatter::stdout(&mut stdout, theme);

    fmt.heading(&format!("Agents for session: {}", session.name))?;
    fmt.field(
        "Project",
        &session.metadata.project_dir.clone().unwrap_or_default(),
    )?;
    fmt.newline()?;

    for agent in out {
        fmt.bullet(&format!(
            "{} ({}, heartbeat: {}s ago)",
            agent.name, agent.role, agent.seconds_since_heartbeat
        ))?;
    }

    Ok(())
}

pub(super) fn execute_activity(
    cli: &Cli,
    session_name: Option<&str>,
    project_dir: Option<&std::path::Path>,
    all: bool,
    limit: usize,
    cas_root_override: Option<&std::path::Path>,
) -> Result<()> {
    use cas_store::{EventStore, SqliteEventStore};

    let project_dir = resolve_project_dir(project_dir)?;
    let session = resolve_session(session_name, &project_dir)?;
    let cas_root = cas_root_override
        .map(std::path::Path::to_path_buf)
        .map(Ok)
        .unwrap_or_else(|| cas_root_for_session(&session))?;

    let event_store = SqliteEventStore::open(&cas_root)?;
    event_store.init()?;

    let mut events = event_store.list_recent(limit)?;
    if !all {
        let allowed_names = session_agent_name_set(&session);
        filter_events_for_session_agents(&mut events, &allowed_names);
    }

    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&ActivityJson {
                schema_version: 1,
                session: SessionJson::from_session_info(&session, cli.full),
                events,
            })?
        );
        return Ok(());
    }

    let theme = ActiveTheme::default();
    let mut stdout = io::stdout();
    let mut fmt = Formatter::stdout(&mut stdout, theme);

    fmt.heading(&format!("Activity for session: {}", session.name))?;
    fmt.field(
        "Project",
        &session.metadata.project_dir.clone().unwrap_or_default(),
    )?;
    fmt.newline()?;

    for event in events {
        fmt.bullet(&format!(
            "{} [{}] {}",
            event.created_at.to_rfc3339(),
            format!("{:?}", event.event_type).to_lowercase(),
            event.summary
        ))?;
    }

    Ok(())
}

pub(super) fn execute_targets(
    cli: &Cli,
    session_name: Option<&str>,
    project_dir: Option<&std::path::Path>,
) -> Result<()> {
    let project_dir = resolve_project_dir(project_dir)?;
    let session = resolve_session(session_name, &project_dir)?;

    let supervisor_actual = session.metadata.supervisor.name.clone();
    let workers: Vec<String> = session
        .metadata
        .workers
        .iter()
        .map(|w| w.name.clone())
        .collect();

    let mut aliases = std::collections::HashMap::new();
    aliases.insert("supervisor".to_string(), supervisor_actual.clone());
    aliases.insert("all_workers".to_string(), "all_workers".to_string());

    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&TargetsJson {
                schema_version: 1,
                session: SessionJson::from_session_info(&session, cli.full),
                supervisor: supervisor_actual,
                workers,
                aliases,
            })?
        );
        return Ok(());
    }

    let theme = ActiveTheme::default();
    let mut stdout = io::stdout();
    let mut fmt = Formatter::stdout(&mut stdout, theme);

    fmt.heading(&format!("Targets for session: {}", session.name))?;
    fmt.field(
        "Project",
        &session.metadata.project_dir.clone().unwrap_or_default(),
    )?;
    fmt.newline()?;
    fmt.field("supervisor", &supervisor_actual)?;
    fmt.field("all_workers", "all_workers")?;
    for worker in workers {
        fmt.bullet(&worker)?;
    }

    Ok(())
}

pub(super) fn execute_worker_status(
    cli: &Cli,
    session: Option<&str>,
    cas_root: Option<&std::path::Path>,
    summary: bool,
) -> Result<()> {
    let root = cas_root
        .map(std::path::Path::to_path_buf)
        .or_else(|| find_cas_root_from(&std::env::current_dir().ok()?).ok())
        .ok_or_else(|| anyhow!("No Cassy root; pass --cas-root <path>"))?;
    let store = open_agent_store(&root)?;
    let env_session = std::env::var("CAS_FACTORY_SESSION").ok();
    let rows = crate::mcp::tools::service::factory_ops::worker_liveness_rows(
        &root,
        store.as_ref(),
        session.or(env_session.as_deref()),
        chrono::Utc::now(),
    )
    .map_err(anyhow::Error::msg)?;
    let binary_versions = crate::factory_binary_skew::snapshot(&root).ok();
    if cli.json {
        let rows: Vec<_> = rows.iter().map(|(name, observation)| serde_json::json!({
            "name": name, "liveness": observation.state.as_str(), "evidence": observation.evidence,
            "installed_version": binary_versions.as_ref().map(|snapshot| snapshot.installed.as_str()),
            "mcp_version": binary_versions.as_ref().and_then(|snapshot| snapshot.servers.iter().find(|server| &server.name == name)).and_then(|server| server.version.as_deref()),
            "mcp_older_than_installed": binary_versions.as_ref().and_then(|snapshot| snapshot.servers.iter().find(|server| &server.name == name)).map(|server| server.older),
        })).collect();
        println!("{}", serde_json::to_string(&rows)?);
    } else if summary {
        println!(
            "{}",
            crate::mcp::tools::service::factory_ops::render_worker_liveness_summary(&rows)
        );
        if let Some(snapshot) = &binary_versions { println!("{}", crate::factory_binary_skew::render(snapshot, session.or(env_session.as_deref()))); }
    } else {
        for (name, observation) in rows {
            println!("{}", observation.summary(&name));
            let mut line = String::from("  evidence:");
            for word in observation.evidence.split_whitespace() {
                if line.len() + word.len() + 1 > 80 {
                    println!("{line}");
                    line = String::from(" ");
                }
                line.push(' ');
                line.push_str(word);
            }
            println!("{line}");
        }
        if let Some(snapshot) = &binary_versions { println!("{}", crate::factory_binary_skew::render(snapshot, session.or(env_session.as_deref()))); }
    }
    Ok(())
}

pub(super) fn execute_status(
    cli: &Cli,
    session_name: Option<&str>,
    project_dir: Option<&std::path::Path>,
    activity_limit: usize,
    cas_root_override: Option<&std::path::Path>,
) -> Result<()> {
    let project_dir = resolve_project_dir(project_dir)?;
    let session = resolve_session(session_name, &project_dir)?;
    let cas_root = cas_root_override
        .map(std::path::Path::to_path_buf)
        .map(Ok)
        .unwrap_or_else(|| cas_root_for_session(&session))?;

    let allowed_names = session_agent_name_set(&session);

    let mut data = DirectorData::load_for_project(
        &cas_root,
        None,
        false,
        crate::cloud::resolve_canonical_id(&cas_root).as_deref(),
    )?;
    data.agents.retain(|a| allowed_names.contains(&a.name));
    filter_events_for_session_agents(&mut data.activity, &allowed_names);

    if data.activity.len() > activity_limit {
        data.activity.truncate(activity_limit);
    }

    let queue = open_prompt_queue_store(&cas_root)?;
    let pending = queue.pending_count()?;
    let peek = queue.peek_all(10)?;
    let prompt_queue_peek: Vec<QueuedPromptJson> = peek
        .into_iter()
        .map(|p| QueuedPromptJson {
            id: p.id,
            source: p.source,
            target: p.target,
            created_at_rfc3339: p.created_at.to_rfc3339(),
        })
        .collect();

    let tasks_ready: Vec<TaskSummaryJson> = data
        .ready_tasks
        .into_iter()
        .map(|t| TaskSummaryJson {
            id: t.id,
            title: t.title,
            status: format!("{:?}", t.status).to_lowercase(),
            priority: t.priority.0,
            assignee: t.assignee,
            task_type: format!("{:?}", t.task_type).to_lowercase(),
            epic: t.epic,
            branch: t.branch,
        })
        .collect();
    let tasks_in_progress: Vec<TaskSummaryJson> = data
        .in_progress_tasks
        .into_iter()
        .map(|t| TaskSummaryJson {
            id: t.id,
            title: t.title,
            status: format!("{:?}", t.status).to_lowercase(),
            priority: t.priority.0,
            assignee: t.assignee,
            task_type: format!("{:?}", t.task_type).to_lowercase(),
            epic: t.epic,
            branch: t.branch,
        })
        .collect();
    let epics: Vec<TaskSummaryJson> = data
        .epic_tasks
        .into_iter()
        .map(|t| TaskSummaryJson {
            id: t.id,
            title: t.title,
            status: format!("{:?}", t.status).to_lowercase(),
            priority: t.priority.0,
            assignee: t.assignee,
            task_type: format!("{:?}", t.task_type).to_lowercase(),
            epic: t.epic,
            branch: t.branch,
        })
        .collect();

    let agents: Vec<AgentSummaryJson> = data
        .agents
        .into_iter()
        .map(|a| AgentSummaryJson {
            id: a.id,
            name: a.name,
            status: format!("{:?}", a.status).to_lowercase(),
            current_task: a.current_task,
            latest_activity: a
                .latest_activity
                .map(|(summary, ts)| AgentLatestActivityJson {
                    summary,
                    created_at_rfc3339: ts.to_rfc3339(),
                }),
            last_heartbeat_rfc3339: a.last_heartbeat.map(|ts| ts.to_rfc3339()),
        })
        .collect();

    let violet_status = crate::ui::factory::daemon::runtime::violet_activity::watch_status(
        &cas_root,
        chrono::Utc::now(),
    );
    // cas-ef94: the running daemon's own consumer receipt, never PATH's build.
    let violet_consumer = crate::ui::factory::daemon::runtime::violet_consumer::observe(
        &cas_root,
        &session.metadata,
        session.is_running,
    );
    let pipeline_estimates:Vec<_>=crate::quality_ledger::estimates::PIPELINES.iter().filter_map(|stage|
        crate::quality_ledger::estimates::estimate(&cas_root,"pipeline",stage,None,"operator",20,false).ok()).collect();
    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&StatusJson {
                schema_version: 1,
                pipeline_estimates,
                violet: violet_status.clone(),
                violet_consumer: violet_consumer.clone(),
                session: SessionJson::from_session_info(&session, cli.full),
                prompt_queue_pending: pending,
                prompt_queue_peek,
                tasks_ready,
                tasks_in_progress,
                epics,
                agents,
                activity: data.activity,
            })?
        );
        return Ok(());
    }

    let theme = ActiveTheme::default();
    let mut stdout = io::stdout();
    let mut fmt = Formatter::stdout(&mut stdout, theme);
    let idle_minutes = session
        .metadata
        .actionable_idle_minutes_at(chrono::Utc::now());
    render_status(
        &mut fmt,
        &StatusView {
            session: &session.name,
            project: session.metadata.project_dir.as_deref().unwrap_or_default(),
            pending,
            ready: tasks_ready.len(),
            in_progress: tasks_in_progress.len(),
            epics: epics.len(),
            idle_minutes,
            agents: &agents,
            full: cli.full,
            violet: violet_status
                .as_ref()
                .map(|status| (status.summary(chrono::Utc::now()), status.watch_rows())),
            violet_consumer: violet_consumer.as_ref().map(|status| status.rows()),
        },
        chrono::Utc::now(),
    )?;
    fmt.flush()?;
    for estimate in pipeline_estimates { println!("{}",estimate.render()); }
    Ok(())
}

/// Everything the human status screen shows, gathered so the render is a pure
/// function of data and can be pinned at a fixed width (cas-cli-craft).
struct StatusView<'a> {
    pub session: &'a str,
    pub project: &'a str,
    pub pending: usize,
    pub ready: usize,
    pub in_progress: usize,
    pub epics: usize,
    pub idle_minutes: u64,
    pub agents: &'a [AgentSummaryJson],
    /// `--full`: never truncate a cell.
    pub full: bool,
    /// cas-a897: Violet push-wake watch summary and one row per active watch,
    /// when this project has a watch book.
    pub violet: Option<(String, Vec<String>)>,
    /// cas-ef94: the session daemon's Violet consumer, one evidence row each.
    pub violet_consumer: Option<Vec<String>>,
}

/// Verdict → grouped rows → agents ledger. The first line answers "is the
/// session moving"; everything under the rule is evidence.
fn render_status(
    fmt: &mut Formatter<'_>,
    view: &StatusView<'_>,
    now: chrono::DateTime<chrono::Utc>,
) -> io::Result<()> {
    let dot = Icons::separator_dot(fmt.unicode());
    let active = view
        .agents
        .iter()
        .filter(|agent| agent.status == "active")
        .count();
    let (verdict, word) = if view.agents.is_empty() {
        (Verdict::Warning, "no agents".to_string())
    } else if view.idle_minutes > 0 {
        (
            Verdict::Warning,
            format!("idle {} min", view.idle_minutes),
        )
    } else {
        (Verdict::Ok, "active".to_string())
    };
    let agents_word = if view.agents.len() == 1 { "agent" } else { "agents" };
    fmt.verdict(
        verdict,
        &word,
        &format!(
            "{} {dot} {} {agents_word} {dot} {} ready {dot} {} in progress",
            view.session,
            view.agents.len(),
            view.ready,
            view.in_progress
        ),
    )?;
    fmt.rule()?;

    let width = fmt.width().max(40) as usize;
    let row = |fmt: &mut Formatter<'_>, label: &str, value: String| -> io::Result<()> {
        let label = format!("{label:<10}");
        let available = width.saturating_sub(label.len()).max(1);
        fmt.write_bold_plain(&label)?;
        if view.full {
            fmt.write_text(&value)?;
        } else {
            let unicode = fmt.unicode();
            fmt.write_text(&truncate_cell(&value, available, unicode))?;
        }
        fmt.newline()
    };
    row(fmt, "Project", view.project.to_string())?;
    row(
        fmt,
        "Queue",
        format!(
            "{} pending {}",
            view.pending,
            if view.pending == 1 { "prompt" } else { "prompts" }
        ),
    )?;
    row(
        fmt,
        "Tasks",
        format!(
            "{} ready {dot} {} in progress {dot} {} epics open",
            view.ready, view.in_progress, view.epics
        ),
    )?;
    row(
        fmt,
        "Agents",
        format!(
            "{active} active {dot} {} other {dot} {} actionable-idle min",
            view.agents.len().saturating_sub(active),
            view.idle_minutes
        ),
    )?;

    if let Some((summary, watches)) = &view.violet {
        row(fmt, "Violet", summary.clone())?;
        for watch in watches {
            row(fmt, "", watch.clone())?;
        }
    }
    if let Some(rows) = &view.violet_consumer {
        // Evidence rows wrap rather than truncate: the explanation is the point.
        let available = width.saturating_sub(10).max(20);
        let mut label = "Consumer";
        for value in rows {
            let mut line = String::new();
            for word in value.split_whitespace() {
                if !view.full
                    && !line.is_empty()
                    && line.chars().count() + 1 + word.chars().count() > available
                {
                    row(fmt, label, std::mem::take(&mut line))?;
                    label = "";
                }
                if !line.is_empty() {
                    line.push(' ');
                }
                line.push_str(word);
            }
            row(fmt, label, line)?;
            label = "";
        }
    }

    if view.agents.is_empty() {
        fmt.newline()?;
        return fmt.remedy(0, "factory action=spawn_workers count=<n>");
    }

    // Agents ledger: one row per agent, columns sized from the data, the
    // heartbeat age right-aligned so the stale one stands out.
    fmt.newline()?;
    let rows: Vec<[String; 4]> = view
        .agents
        .iter()
        .map(|agent| {
            [
                agent.name.clone(),
                agent.status.clone(),
                agent
                    .current_task
                    .clone()
                    .unwrap_or_else(|| "-".to_string()),
                heartbeat_age(agent.last_heartbeat_rfc3339.as_deref(), now),
            ]
        })
        .collect();
    let headers = ["agent", "status", "task", "last seen"];
    let mut widths = headers.map(str::len);
    for row in &rows {
        for (index, cell) in row.iter().enumerate() {
            widths[index] = widths[index].max(cell.chars().count());
        }
    }
    let fixed = widths[1] + widths[2] + widths[3] + 3 * 2;
    if !view.full {
        widths[0] = widths[0].min(width.saturating_sub(fixed).max(8));
    }
    let header = format!(
        "{:<w0$}  {:<w1$}  {:<w2$}  {:>w3$}",
        headers[0],
        headers[1],
        headers[2],
        headers[3],
        w0 = widths[0],
        w1 = widths[1],
        w2 = widths[2],
        w3 = widths[3]
    );
    fmt.write_bold_plain(&header)?;
    fmt.newline()?;
    for row in rows {
        let name = if view.full {
            row[0].clone()
        } else {
            truncate_cell(&row[0], widths[0], fmt.unicode())
        };
        fmt.write_text(&format!(
            "{:<w0$}  {:<w1$}  {:<w2$}  {:>w3$}",
            name,
            row[1],
            row[2],
            row[3],
            w0 = widths[0],
            w1 = widths[1],
            w2 = widths[2],
            w3 = widths[3]
        ))?;
        fmt.newline()?;
    }
    fmt.newline()?;
    fmt.receipt(&format!(
        "--json for the queue peek and activity {dot} --full for untruncated values"
    ))
}

/// Cut a cell to `width` cells with a trailing ellipsis; `--full` and `--json`
/// carry the untruncated value.
fn truncate_cell(value: &str, width: usize, glyphs: bool) -> String {
    if value.chars().count() <= width {
        return value.to_string();
    }
    let ellipsis = if glyphs { "\u{2026}" } else { "..." };
    let keep = width.saturating_sub(ellipsis.chars().count()).max(1);
    let mut cut: String = value.chars().take(keep).collect();
    cut.push_str(ellipsis);
    cut
}

/// `12s ago`, `4m ago`, `2h ago`, or `never` for an agent with no heartbeat.
fn heartbeat_age(rfc3339: Option<&str>, now: chrono::DateTime<chrono::Utc>) -> String {
    let Some(ts) = rfc3339.and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok()) else {
        return "never".to_string();
    };
    let secs = (now - ts.with_timezone(&chrono::Utc)).num_seconds().max(0);
    if secs < 60 {
        format!("{secs}s ago")
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86_400)
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn execute_message(
    cli: &Cli,
    session_name: Option<&str>,
    project_dir: Option<&std::path::Path>,
    target: &str,
    message: &str,
    kind: Option<&str>,
    options: &[String],
    from: &str,
    no_wrap: bool,
    wait_ack: bool,
    timeout_ms: u64,
    cas_root_override: Option<&std::path::Path>,
) -> Result<()> {
    use cas_store::{EventStore, SqliteEventStore};
    use cas_types::{EventEntityType, EventType};

    let discovery_project = resolve_project_dir(project_dir)?;
    let session = resolve_session(session_name, &discovery_project)?;
    // The destination session owns both the store and queue tag. Inherited
    // factory variables describe the sender and must not redirect this write.
    let cas_root = message_root_for_session(&session, project_dir, cas_root_override)?;

    let resolved_target = if target == "supervisor" {
        session.metadata.supervisor.name.clone()
    } else {
        target.to_string()
    };
    let supervisor_inbox_only = kind.is_none() && resolved_target == session.metadata.supervisor.name;

    let message_id = if let Some(kind) = kind {
        anyhow::ensure!(target == "operator", "--kind requires --target operator");
        let kind = match kind {
            "answer" => crate::ui::factory::OperatorTurnKind::Answer,
            "status" => crate::ui::factory::OperatorTurnKind::Status,
            "receipt" => crate::ui::factory::OperatorTurnKind::Receipt,
            "ask" => crate::ui::factory::OperatorTurnKind::Ask,
            "blocker" => crate::ui::factory::OperatorTurnKind::Blocker,
            _ => anyhow::bail!("unknown Commander turn kind"),
        };
        anyhow::ensure!(
            options.is_empty() || kind == crate::ui::factory::OperatorTurnKind::Ask,
            "--option requires --kind ask"
        );
        let options: Vec<String> = options.iter().map(|option| option.trim().to_owned()).collect();
        anyhow::ensure!(
            !options.iter().any(String::is_empty),
            "ask options must be non-empty labels"
        );
        let payload = serde_json::to_string(&crate::ui::factory::OperatorReplyPayload {
            answered_ids: Vec::new(),
            schema_version: 2,
            reply_to: None,
            message: message.to_owned(),
            summary: message.lines().next().unwrap_or_default().to_owned(),
            device_id: "*".to_owned(),
            operator_label: None,
            kind,
            options,
            attachments: Vec::new(),
            reply_to_session: None,
            task_id: None,
        })?;
        let queue = crate::store::open_prompt_queue_store(&cas_root)?;
        // gate[N-32 notice]: CLI factory message to the operator
        queue.record_operator_turn(&cas_store::OperatorTurn {
            source: from,
            target: "operator",
            prompt: &payload,
            factory_session: Some(&session.name),
            metadata: cas_store::OperatorTurnMetadata {
                kind: Some(kind.as_str()),
                ..Default::default()
            },
        })?.id()
    } else {
        anyhow::ensure!(options.is_empty(), "--option requires --kind ask");
        crate::ui::factory::enqueue_external_message_for_session(
            &cas_root,
            from,
            &resolved_target,
            message,
            no_wrap,
            Some(&session.name),
        )?
    };

    let mut ack_event_id: Option<i64> = None;
    if wait_ack {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
        let store = SqliteEventStore::open(&cas_root)?;
        while std::time::Instant::now() < deadline {
            let recent = store.list_by_type(EventType::SupervisorInjected, 25)?;
            let found = recent.into_iter().find(|e| {
                e.metadata
                    .as_ref()
                    .and_then(|m| m.get("prompt_id"))
                    .and_then(|v| v.as_i64())
                    == Some(message_id)
                    && e.metadata
                        .as_ref()
                        .and_then(|m| m.get("status"))
                        .and_then(|v| v.as_str())
                        .is_some_and(
                            crate::ui::factory::daemon::runtime::queue_and_events::injection_status_reached_transport,
                        )
                    && (e.entity_type == EventEntityType::Agent)
            });
            if let Some(ev) = found {
                ack_event_id = Some(ev.id);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    if cli.json {
        #[derive(Serialize)]
        #[serde(rename_all = "snake_case")]
        struct MessageResult {
            schema_version: u32,
            session: String,
            target: String,
            enqueued: bool,
            message_id: i64,
            #[serde(skip_serializing_if = "Option::is_none")]
            delivery_mode: Option<&'static str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            wake_route: Option<&'static str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            transport_observed: Option<bool>,
            #[serde(skip_serializing_if = "Option::is_none")]
            ack_event_id: Option<i64>,
        }

        println!(
            "{}",
            serde_json::to_string_pretty(&MessageResult {
                schema_version: 1,
                session: session.name,
                target: resolved_target,
                enqueued: true,
                message_id,
                delivery_mode: supervisor_inbox_only.then_some("inbox_only"),
                wake_route: supervisor_inbox_only.then_some("authenticated_coordination"),
                transport_observed: wait_ack.then_some(ack_event_id.is_some()),
                ack_event_id,
            })?
        );
        return Ok(());
    }

    let theme = ActiveTheme::default();
    let mut stdout = io::stdout();
    let mut fmt = Formatter::stdout(&mut stdout, theme);
    StatusLine::success(format!(
        "Enqueued message {} for {} (session: {})",
        message_id, resolved_target, session.name
    ))
    .render(&mut fmt)?;
    if supervisor_inbox_only {
        StatusLine::info(
            "Inbox-only supervisor message. To request a wake, use authenticated MCP \
             coordination (action=message) from a session that can address this supervisor.",
        )
        .render(&mut fmt)?;
    }
    if let Some(event_id) = ack_event_id {
        StatusLine::success(format!("Transport observed (event {event_id}).")).render(&mut fmt)?;
    } else if wait_ack {
        StatusLine::warning("No transport event observed before the timeout.").render(&mut fmt)?;
    }
    Ok(())
}

// gate-audit[cas_root_override]: selector Chooses the explicitly addressed Cassy store; never overrides message authority.
fn message_root_for_session(
    session: &SessionInfo,
    project_dir: Option<&std::path::Path>,
    cas_root_override: Option<&std::path::Path>,
) -> Result<std::path::PathBuf> {
    let session_root = if let Some(root) = session.metadata.cas_root.as_ref() {
        std::path::PathBuf::from(root)
    } else {
        let project = session.metadata.project_dir.as_ref().ok_or_else(|| {
            anyhow!("Session '{}' has no project_dir or cas_root; cannot resolve message destination", session.name)
        })?;
        crate::store::find_cas_root_ignoring_env(std::path::Path::new(project))?
    };
    let session_root = session_root.canonicalize()?;
    // Compare stores, rather than directory strings, so symlinks and worktrees
    // that share the destination's store are valid explicit selectors.
    if let Some(project) = project_dir {
        let root = crate::store::find_cas_root_ignoring_env(project)?.canonicalize()?;
        anyhow::ensure!(root == session_root,
            "--project-dir '{}' conflicts with session '{}' (store '{}'). Use the session's project directory.",
            project.display(), session.name, session_root.display());
    }
    if let Some(root) = cas_root_override {
        anyhow::ensure!(root.canonicalize()? == session_root,
            "--cas-root '{}' conflicts with session '{}' (store '{}'). Use the session's Cassy root.",
            root.display(), session.name, session_root.display());
    }
    Ok(session_root)
}

fn resolve_project_dir(project_dir: Option<&std::path::Path>) -> Result<std::path::PathBuf> {
    if let Some(path) = project_dir {
        return Ok(path.to_path_buf());
    }

    // When running from a git worktree (e.g., .cas/worktrees/<name>/), the CWD
    // won't match the factory session's registered project_dir. Use find_cas_root()
    // which already handles worktree detection via CAS_ROOT env and .git file parsing,
    // then derive the project root from the .cas directory.
    if let Ok(cas_root) = crate::store::find_cas_root() {
        if let Some(project_root) = cas_root.parent() {
            return Ok(project_root.to_path_buf());
        }
    }

    Ok(std::env::current_dir()?)
}

fn resolve_session(
    session_name: Option<&str>,
    project_dir: &std::path::Path,
) -> Result<SessionInfo> {
    let manager = SessionManager::new();

    if let Some(name) = session_name {
        return manager
            .find_session(Some(name))?
            .ok_or_else(|| anyhow!("Session '{name}' not found"));
    }

    let project_dir_str = project_dir.to_string_lossy().to_string();
    manager
        .find_session_for_project(None, &project_dir_str)?
        .ok_or_else(|| {
            anyhow!(
                "No running factory sessions found for project '{}'. Try `cas list`.",
                project_dir.display()
            )
        })
}

fn cas_root_for_session(session: &SessionInfo) -> Result<std::path::PathBuf> {
    let Some(project_dir) = session.metadata.project_dir.as_ref() else {
        bail!(
            "Session '{}' has no project_dir in metadata; cannot resolve Cassy root",
            session.name
        );
    };

    let project_path = std::path::PathBuf::from(project_dir);
    Ok(find_cas_root_from(&project_path)?)
}

fn session_agent_name_set(session: &SessionInfo) -> std::collections::HashSet<String> {
    let mut allowed = std::collections::HashSet::new();
    allowed.insert(session.metadata.supervisor.name.clone());
    allowed.extend(session.worker_names());
    allowed
}

fn filter_events_for_session_agents(
    events: &mut Vec<Event>,
    allowed_names: &std::collections::HashSet<String>,
) {
    events.retain(|e| {
        e.session_id
            .as_ref()
            .map(|sid| allowed_names.iter().any(|n| sid.contains(n)))
            .unwrap_or(false)
            || allowed_names.iter().any(|n| e.entity_id.contains(n))
    });
}

fn session_type_badge_plain(session_type: SessionType) -> &'static str {
    match session_type {
        SessionType::Factory => "[FAC]",
        SessionType::Managed => "[MAN]",
        SessionType::Recording => "[REC]",
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
struct SessionListJson {
    schema_version: u32,
    sessions: Vec<SessionJson>,
}

impl SessionListJson {
    fn new(sessions: Vec<SessionJson>) -> Self {
        Self {
            schema_version: 1,
            sessions,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
struct SessionJson {
    status: &'static str,
    name: String,
    created_at: String,
    daemon_pid: u32,
    socket_path: String,
    ws_port: Option<u16>,
    project_dir: Option<String>,
    epic_id: Option<String>,
    supervisor: String,
    workers: Vec<String>,
    worker_count: usize,
    is_running: bool,
    socket_exists: bool,
    can_attach: bool,
    actionable_idle_minutes: u64,

    #[serde(skip_serializing_if = "Option::is_none")]
    metadata: Option<serde_json::Value>,
}

impl SessionJson {
    fn from_session_info(session: &SessionInfo, include_metadata: bool) -> Self {
        let workers = session.worker_names();
        Self {
            status: session.status_label(),
            name: session.name.clone(),
            created_at: session.metadata.created_at.clone(),
            daemon_pid: session.metadata.daemon_pid,
            socket_path: session.metadata.socket_path.clone(),
            ws_port: session.metadata.ws_port,
            project_dir: session.metadata.project_dir.clone(),
            epic_id: session.metadata.epic_id.clone(),
            supervisor: session.metadata.supervisor.name.clone(),
            worker_count: workers.len(),
            workers,
            is_running: session.is_running,
            socket_exists: session.socket_exists,
            can_attach: session.can_attach(),
            actionable_idle_minutes: session
                .metadata
                .actionable_idle_minutes_at(chrono::Utc::now()),
            metadata: if include_metadata {
                serde_json::to_value(&session.metadata).ok()
            } else {
                None
            },
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
struct AgentsJson {
    schema_version: u32,
    session: SessionJson,
    agents: Vec<AgentJson>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
struct AgentJson {
    id: String,
    name: String,
    role: String,
    status: String,
    last_heartbeat_rfc3339: String,
    seconds_since_heartbeat: i64,
    #[serde(skip_serializing_if = "std::collections::HashMap::is_empty")]
    metadata: std::collections::HashMap<String, String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
struct ActivityJson {
    schema_version: u32,
    session: SessionJson,
    events: Vec<Event>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
struct TargetsJson {
    schema_version: u32,
    session: SessionJson,
    supervisor: String,
    workers: Vec<String>,
    aliases: std::collections::HashMap<String, String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
struct StatusJson {
    schema_version: u32,
    pipeline_estimates: Vec<crate::quality_ledger::estimates::Estimate>,
    /// cas-a897: the Violet push-wake watch book, when one exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    violet: Option<crate::ui::factory::daemon::runtime::violet_activity::VioletWatchStatus>,
    /// cas-ef94: the session daemon's own consumer receipt, when observable.
    #[serde(skip_serializing_if = "Option::is_none")]
    violet_consumer: Option<crate::ui::factory::daemon::runtime::violet_consumer::ConsumerStatus>,
    session: SessionJson,
    prompt_queue_pending: usize,
    prompt_queue_peek: Vec<QueuedPromptJson>,
    tasks_ready: Vec<TaskSummaryJson>,
    tasks_in_progress: Vec<TaskSummaryJson>,
    epics: Vec<TaskSummaryJson>,
    agents: Vec<AgentSummaryJson>,
    activity: Vec<Event>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
struct TaskSummaryJson {
    id: String,
    title: String,
    status: String,
    priority: i32,
    assignee: Option<String>,
    task_type: String,
    epic: Option<String>,
    branch: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
struct AgentSummaryJson {
    id: String,
    name: String,
    status: String,
    current_task: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    latest_activity: Option<AgentLatestActivityJson>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_heartbeat_rfc3339: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
struct AgentLatestActivityJson {
    summary: String,
    created_at_rfc3339: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
struct QueuedPromptJson {
    id: i64,
    source: String,
    target: String,
    created_at_rfc3339: String,
}

#[cfg(test)]
mod session_filter_tests {
    use super::*;
    use crate::store::{AgentStore, SqliteAgentStore, init_cas_dir};
    use crate::ui::factory::{SessionInfo, create_metadata};
    use cas_types::{AgentRole, AgentType, EventEntityType, EventType};

    #[test]
    fn dead_session_json_labels_dead_cas_c636() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let manager = SessionManager::new();
        manager
            .save_metadata(&create_metadata(
                "dead",
                i32::MAX as u32,
                "supervisor",
                &[],
                None,
                None,
                None,
            ))
            .unwrap();
        let session = manager.find_session(Some("dead")).unwrap().unwrap();
        let json = serde_json::to_value(SessionJson::from_session_info(&session, false)).unwrap();
        assert_eq!(json["status"], "dead");
        assert_eq!(json["is_running"], false);
    }

    #[test]
    fn factory_query_filters_include_live_registry_workers_missing_from_metadata() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let project = tempfile::tempdir().unwrap();
        let cas_root = init_cas_dir(project.path()).unwrap();
        env.set("CAS_ROOT", &cas_root);

        let session_name = "factory-query-registry-filter";
        let worker_name = "live-registry-worker";
        let session = SessionInfo {
            name: session_name.to_string(),
            metadata: create_metadata(
                session_name,
                std::process::id(),
                "supervisor-agent",
                &[],
                None,
                Some(project.path().to_str().unwrap()),
                None,
            ),
            is_running: true,
            socket_exists: false,
        };

        let agents = SqliteAgentStore::open(&cas_root).unwrap();
        agents.init().unwrap();
        let mut worker =
            cas_types::Agent::new("registry-worker-id".to_string(), worker_name.to_string());
        worker.agent_type = AgentType::Worker;
        worker.role = AgentRole::Worker;
        worker.factory_session = Some(session_name.to_string());
        agents.register(&worker).unwrap();

        let allowed_names = session_agent_name_set(&session);
        assert!(
            allowed_names.contains(worker_name),
            "query session filter must include the live registry worker"
        );

        let mut events = vec![
            Event::new(
                EventType::WorkerFileEdited,
                EventEntityType::Agent,
                "registry-worker-id",
                "worker edited a file",
            )
            .with_session(worker_name),
        ];
        filter_events_for_session_agents(&mut events, &allowed_names);
        assert_eq!(events.len(), 1, "worker activity must remain visible");
    }
}

#[cfg(test)]
mod status_render_tests {
    use super::*;
    use crate::ui::components::OutputMode;

    fn agent(name: &str, status: &str, task: Option<&str>, seen_secs_ago: i64) -> AgentSummaryJson {
        let now = chrono::Utc::now();
        AgentSummaryJson {
            id: format!("id-{name}"),
            name: name.to_string(),
            status: status.to_string(),
            current_task: task.map(str::to_string),
            latest_activity: None,
            last_heartbeat_rfc3339: Some(
                (now - chrono::Duration::seconds(seen_secs_ago)).to_rfc3339(),
            ),
        }
    }

    fn render_at(width: u16, view: &StatusView<'_>) -> String {
        let mut bytes = Vec::new();
        {
            let mut fmt = Formatter::new(
                &mut bytes,
                OutputMode::Plain,
                ActiveTheme::default_dark(),
                width,
            );
            render_status(&mut fmt, view, chrono::Utc::now()).expect("render");
        }
        String::from_utf8(bytes).expect("utf-8")
    }

    /// cas-a897: the Violet push-wake watch book gets its own labelled row,
    /// with one indented row per active watch, inside the terminal width.
    #[test]
    fn status_screen_shows_violet_watches_and_relay_health_cas_a897() {
        let agents = vec![agent("lively-panther-31", "active", None, 12)];
        let view = StatusView {
            session: "cas-src-lively-panther-31",
            project: "/srv/work/cas-src",
            pending: 0,
            ready: 1,
            in_progress: 0,
            epics: 1,
            idle_minutes: 0,
            agents: &agents,
            full: false,
            violet: Some((
                "1 watch active · relay ok, last claim 12s ago".to_string(),
                vec!["#violet-internal (C09F) · watching 4m · last human 4m ago · next sweep in 1m"
                    .to_string()],
            )),
            // cas-ef94: consumer evidence wraps instead of truncating.
            violet_consumer: Some(vec![
                "unknown · local evidence, not a Cloud attestation".to_string(),
                "daemon pid 4242 (build abc1234) wrote no consumer receipt: it predates consumer reporting; restart the factory to report it".to_string(),
            ]),
        };
        let out = render_at(80, &view);
        assert!(out.contains("\nConsumer  unknown · local evidence, not a Cloud attestation\n"), "{out}");
        assert!(
            out.split_whitespace().collect::<Vec<_>>().join(" ").contains("predates consumer reporting; restart the factory to report it"),
            "{out}"
        );
        assert!(
            out.contains("Violet    1 watch active · relay ok, last claim 12s ago\n"),
            "{out}"
        );
        assert!(out.contains("\n          #violet-internal (C09F) · watching 4m"), "{out}");
        assert!(out.lines().all(|line| line.chars().count() <= 80), "{out}");
    }

    /// cas-4df0: verdict first, four labelled rows, an agents ledger with the
    /// age right-aligned, receipt last; nothing wider than the terminal.
    #[test]
    fn status_screen_leads_with_the_verdict_and_fits_eighty_columns() {
        let agents = vec![
            agent("lively-panther-31", "active", None, 12),
            agent("golden-koala-58", "active", Some("cas-4df0"), 3),
        ];
        let view = StatusView {
            session: "cas-src-lively-panther-31",
            project: "/srv/work/cas-src",
            pending: 0,
            ready: 98,
            in_progress: 11,
            epics: 4,
            idle_minutes: 0,
            agents: &agents,
            full: false,
            violet: None,
            violet_consumer: None,
        };
        let out = render_at(80, &view);
        assert!(
            out.starts_with(
                "[OK] active · cas-src-lively-panther-31 · 2 agents · 98 ready · 11 in progress\n"
            ),
            "{out}"
        );
        assert!(out.contains("Project   /srv/work/cas-src\n"), "{out}");
        assert!(out.contains("Queue     0 pending prompts\n"), "{out}");
        assert!(out.contains("Tasks     98 ready · 11 in progress · 4 epics open\n"), "{out}");
        assert!(out.contains("Agents    2 active · 0 other · 0 actionable-idle min\n"), "{out}");
        let header = out
            .lines()
            .find(|line| line.starts_with("agent "))
            .expect("ledger header");
        let row = out
            .lines()
            .find(|line| line.starts_with("golden-koala-58"))
            .expect("ledger row");
        assert_eq!(
            header.len(),
            row.len(),
            "age is right-aligned under the header:\n{header}\n{row}"
        );
        assert!(row.ends_with("3s ago"), "{row}");
        assert!(row.contains("cas-4df0"), "{row}");
        assert!(out.trim_end().ends_with("--full for untruncated values"), "{out}");
        for line in out.lines() {
            assert!(line.chars().count() <= 80, "overflow: {line:?}");
        }
    }

    #[test]
    fn status_verdicts_name_idle_minutes_and_missing_agents() {
        let idle = StatusView {
            session: "s",
            project: "/srv/work/p",
            pending: 2,
            ready: 1,
            in_progress: 0,
            epics: 1,
            idle_minutes: 14,
            agents: &[agent("a", "active", None, 1)],
            full: false,
            violet: None,
            violet_consumer: None,
        };
        let out = render_at(80, &idle);
        assert!(out.starts_with("[WARN] idle 14 min · "), "{out}");

        let empty = StatusView {
            agents: &[],
            idle_minutes: 0,
            ..idle
        };
        let out = render_at(80, &empty);
        assert!(out.starts_with("[WARN] no agents · "), "{out}");
        // The remedy names a real spawn route (the MCP action id), not a CLI that does not exist.
        assert!(out.contains("action=spawn_workers"), "{out}");
    }

    #[test]
    fn long_agent_names_truncate_with_an_ellipsis_unless_full() {
        let long = "a-very-long-agent-name-that-would-push-the-ledger-past-the-terminal-edge-xx";
        let agents = vec![agent(long, "active", Some("cas-0000"), 5)];
        let mut view = StatusView {
            session: "s",
            project: "/srv/work/p",
            pending: 0,
            ready: 0,
            in_progress: 0,
            epics: 0,
            idle_minutes: 0,
            agents: &agents,
            full: false,
            violet: None,
            violet_consumer: None,
        };
        let out = render_at(80, &view);
        let row = out
            .lines()
            .find(|line| line.starts_with("a-very-long"))
            .expect("row");
        assert!(row.contains('\u{2026}'), "{row}");
        assert!(row.chars().count() <= 80, "{row}");

        view.full = true;
        let out = render_at(80, &view);
        assert!(out.contains(long), "--full keeps the whole name:\n{out}");
    }
}
