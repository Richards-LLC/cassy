//! Hook tests from `crates/cas-hooks/src/handlers/handlers_session.rs` that need the `cas` application.

use crate::hooks::{HookInput, HookOutput, handle_session_end, handle_session_start};
use crate::types::{Task, TaskStatus};
use crate::test_env_guard::TestEnvGuard;
use crate::types::{Agent, AgentRole};
use crate::store::{Store, init_cas_dir, open_reminder_store};
use cas_store::{KnowledgeStore, SqliteKnowledgeStore};

/// Role environment for a SessionStart test, rooted in a temporary HOME.
///
/// `handle_session_start` builds the full session context, and the Host
/// Constraints section resolves `~/.cas` from `HOME` rather than from the
/// project root (`hooks::context::build_host_constraints_section`). Without
/// a temp HOME these tests opened the developer's real global store — one
/// of the paths behind the 994 leaked fixture rows in cas-78c8 / GH #156.
fn staging_env(role: &str) -> TestEnvGuard {
    let mut guard = TestEnvGuard::temp_home();
    guard.set("CAS_AGENT_ROLE", role);
    guard.remove("CAS_CLONE_PATH");
    guard.remove("CAS_AGENT_NAME");
    guard
}

fn session_input(cwd: &str) -> HookInput {
    HookInput {
        session_id: "staging-session".to_string(),
        cwd: cwd.to_string(),
        hook_event_name: "SessionStart".to_string(),
        ..HookInput::default()
    }
}

fn additional_context(output: HookOutput) -> String {
    serde_json::to_value(output)
        .unwrap()
        .pointer("/hookSpecificOutput/additionalContext")
        .and_then(|value| value.as_str())
        .expect("SessionStart additionalContext")
        .to_string()
}

/// WP2 (audit cas-1660 M30): the assembled SessionStart payload must fit
/// the 9,216 B budget — and so Claude Code's 10,000-character inline hook
/// cap — for every role, on a store that carries the sections that used
/// to overflow it: a near-maximum current handoff per role and a full
/// knowledge index. Before WP2 the worker payload was 11,820 B and the
/// supervisor 13,181 B, so the harness showed a ~2 KB preview instead.
#[test]
fn assembled_session_start_fits_the_budget_for_every_role() {
    use crate::hooks::handlers::session_budget::SESSION_START_BUDGET_BYTES;
    use cas_store::{
        IngestBatch, KnowledgePage, KnowledgeStore, PageWrite, SqliteKnowledgeStore,
    };

    let tmp = tempfile::tempdir().unwrap();
    let store = crate::store::SqliteStore::open(tmp.path()).unwrap();
    store.init().unwrap();
    for index in 0..5 {
        store
            .add(&crate::types::Entry::new(
                format!("budget-memory-{index}"),
                format!("a representative learning captured in session {index} about the parser cache"),
            ))
            .unwrap();
    }
    let handoff_body = "## STATE\n".to_string()
        + &"- epic cas-1660 lane merged; next step is assembly and the release train.\n"
            .repeat(70);
    for role in ["supervisor", "worker"] {
        let mut handoff =
            crate::types::Entry::new(format!("budget-handoff-{role}"), handoff_body.clone());
        handoff.title = Some(format!("{role} handoff: audit fixes in flight"));
        handoff.tags = vec!["handoff".to_string(), format!("role:{role}")];
        store.add(&handoff).unwrap();
    }
    let knowledge = SqliteKnowledgeStore::open(tmp.path()).unwrap();
    let pages: Vec<PageWrite> = (0..40)
        .map(|index| {
            let mut page = KnowledgePage::new(
                knowledge.generate_id().unwrap(),
                "architecture",
                format!("Representative subsystem page {index:02}"),
            );
            page.snippet = "How one subsystem is wired, which seams it exposes, and the decisions that shaped it.".to_string();
            page.sources = vec!["docs/source.md".to_string()];
            PageWrite {
                page,
                body: "body".to_string(),
            }
        })
        .collect();
    knowledge
        .commit_ingest(&IngestBatch {
            pages,
            ..Default::default()
        })
        .unwrap();

    for (label, role, worker_cli, supervisor_cli, hook_harness, expects_hint) in [
        ("plain", None, None, None, None, false),
        ("worker", Some("worker"), Some("claude"), None, None, false),
        (
            "supervisor",
            Some("supervisor"),
            Some("claude"),
            Some("codex"),
            None,
            true,
        ),
        (
            "codex-worker",
            Some("worker"),
            Some("codex"),
            None,
            None,
            true,
        ),
        (
            "claude-supervisor",
            Some("supervisor"),
            Some("codex"),
            Some("claude"),
            None,
            false,
        ),
        (
            "claude-hook",
            Some("worker"),
            Some("codex"),
            None,
            Some("claude"),
            false,
        ),
    ] {
        let mut env = staging_env(role.unwrap_or("worker"));
        if role.is_none() {
            env.remove("CAS_AGENT_ROLE");
        } else {
            env.set("CAS_AGENT_NAME", "budget-agent-with-a-representative-name");
            env.set("CAS_FACTORY_SESSION", "budget-factory-session");
        }
        env.remove("CLAUDE_CONFIG_DIR");
        match worker_cli {
            Some(cli) => env.set("CAS_FACTORY_WORKER_CLI", cli),
            None => env.remove("CAS_FACTORY_WORKER_CLI"),
        }
        match supervisor_cli {
            Some(cli) => env.set("CAS_FACTORY_SUPERVISOR_CLI", cli),
            None => env.remove("CAS_FACTORY_SUPERVISOR_CLI"),
        }
        match hook_harness {
            Some(harness) => env.set("CAS_HOOK_HARNESS", harness),
            None => env.remove("CAS_HOOK_HARNESS"),
        }
        let input = HookInput {
            session_id: format!("budget-session-{label}"),
            cwd: tmp.path().to_string_lossy().into_owned(),
            hook_event_name: "SessionStart".to_string(),
            permission_mode: Some("default".to_string()),
            ..HookInput::default()
        };
        // The fixture represents this reader's saved handoff, rather than
        // an unowned role-wide memory from another session.
        let saved_role = role.unwrap_or("supervisor");
        let mut handoff = store.get(&format!("budget-handoff-{saved_role}")).unwrap();
        cas_core::memory::handoff::HandoffLineage::for_local_machine().stamp(&mut handoff);
        store.update(&handoff).unwrap();
        let context =
            additional_context(handle_session_start(&input, Some(tmp.path())).unwrap());
        // pin: supported invocation must survive the aggregate context budget,
        // and describe the reader's harness rather than its workers' harness.
        let hint = context
            .lines()
            .find(|line| line.starts_with("Codex skills:"));
        assert_eq!(
            hint.is_some(),
            expects_hint,
            "{label}: finish hint presence"
        );
        if let Some(hint) = hint {
            assert!(
                hint.contains("`$finish`") && hint.contains("say `finish`"),
                "{label}: {hint}"
            );
            assert!(!hint.contains("/finish"), "{label}: {hint}");
        }
        assert!(
            context.len() <= SESSION_START_BUDGET_BYTES,
            "{label} SessionStart payload is {} bytes, over the {SESSION_START_BUDGET_BYTES}B \
             budget; Claude Code would file it to disk and show a ~2 KB preview",
            context.len()
        );
        let card = crate::hooks::session_start_card(role, tmp.path());
        assert_eq!(card.is_some(), role.is_some(), "{label}: tool card presence");
        if let Some(card) = card {
            assert!(context.contains(&card), "{label} lost its tool card: {context}");
        }
        assert_eq!(
            context.contains("Current Handoff"), role != Some("worker"),
            "{label} lost the handoff pointer entirely: {context}"
        );
        assert_eq!(
            context.contains("### budget-handoff-"), role != Some("worker"),
            "{label} must retain the saved handoff id: {context}"
        );
        match role {
            Some("worker") => assert!(context.contains("# Factory Worker"), "{label}"),
            Some("supervisor") => assert!(context.contains("# Factory Supervisor"), "{label}"),
            _ => {}
        }
    }
}

#[test]
fn supervisor_session_start_warns_and_repairs_registered_role_mismatch() {
    let tmp = tempfile::tempdir().unwrap();
    let agent_store = crate::store::open_agent_store(tmp.path()).unwrap();
    agent_store.init().unwrap();
    let standard = Agent::new(
        "staging-session".to_string(),
        "supervisor-before-repair".to_string(),
    );
    agent_store.register(&standard).unwrap();

    let mut env = staging_env("supervisor");
    env.set("CAS_AGENT_NAME", "supervisor-after-repair");
    env.set("CAS_FACTORY_SESSION", "factory-role-warning");
    let input = session_input(tmp.path().to_str().unwrap());
    let context = additional_context(handle_session_start(&input, Some(tmp.path())).unwrap());

    assert!(
        context.contains("Cassy AGENT ROLE MISMATCH"),
        "session start must expose the env/row disagreement: {context}"
    );
    assert!(context.contains("CAS_AGENT_ROLE=supervisor"));
    assert!(context.contains("registered as `standard`"));
    let repaired = agent_store.get("staging-session").unwrap();
    assert_eq!(repaired.role, AgentRole::Supervisor);
    assert_eq!(repaired.agent_type, crate::types::AgentType::Primary);
}

/// The start hook commits a supervisor once, before it notifies the daemon.
/// A session that ends while the hook is still running stays ended.
#[cfg(unix)]
#[test]
fn supervisor_session_start_registers_once_cas_7a27() {
    use crate::mcp::socket::{DaemonEvent, DaemonResponse, socket_path};
    use std::io::{BufRead, Write};

    let id = "staging-session";
    let tmp = tempfile::tempdir().unwrap();
    let agent_store = crate::store::open_agent_store(tmp.path()).unwrap();
    agent_store.init().unwrap();
    let mut env = staging_env("supervisor");
    env.set("CAS_AGENT_NAME", "ends-mid-start");
    env.set("CAS_FACTORY_SESSION", "factory-ends-mid-start");
    let input = session_input(tmp.path().to_str().unwrap());

    // Stands in for the daemon: the session ends before the start is answered.
    let listener = std::os::unix::net::UnixListener::bind(socket_path(tmp.path())).unwrap();
    let root = tmp.path().to_path_buf();
    let (ended, committed) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let reply = serde_json::to_string(&DaemonResponse::Ok).unwrap();
        loop {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            std::io::BufReader::new(&stream).read_line(&mut line).unwrap();
            if matches!(
                serde_json::from_str::<DaemonEvent>(&line),
                Ok(DaemonEvent::SessionStart { .. })
            ) {
                // Closed first, so the end hook's own notice fails at once.
                drop(listener);
                let row = crate::store::open_agent_store(&root).unwrap().get(id).unwrap();
                let end = HookInput {
                    session_id: id.into(),
                    reason: Some("exit".into()),
                    ..HookInput::default()
                };
                let _ = handle_session_end(&end, Some(&root));
                ended.send(row).unwrap();
                let _ = writeln!(stream, "{reply}");
                return;
            }
            let _ = writeln!(stream, "{reply}");
        }
    });
    let _ = handle_session_start(&input, Some(tmp.path()));

    let committed = committed
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the start hook notifies the daemon after it commits");
    assert_eq!(committed.role, AgentRole::Supervisor);
    assert!(
        cas_store::SqliteAgentStore::open(tmp.path())
            .unwrap()
            .last_supervisor_end(id)
            .unwrap()
            .is_some(),
        "the session ended inside its start hook"
    );
    if let Ok(row) = agent_store.get(id) {
        assert_eq!(
            row.registered_at, committed.registered_at,
            "the start hook began a second epoch after the end"
        );
    }
}

/// cas-8563b (D4): every factory SessionStart leaves a
/// `session_start_fired` record naming its role, so a role whose hook
/// never fires shows up as missing rows.
#[test]
fn session_start_records_that_it_fired_for_its_role() {
    let tmp = tempfile::tempdir().unwrap();
    crate::store::open_agent_store(tmp.path())
        .unwrap()
        .init()
        .unwrap();
    let mut env = staging_env("worker");
    env.set("CAS_FACTORY_SESSION", "d4-session");
    env.set("CAS_AGENT_NAME", "d4-worker");
    let mut input = session_input(tmp.path().to_str().unwrap());
    input.source = Some("compact".into());
    input.transcript_path = Some("/private/native-session.jsonl".into());
    let _ = handle_session_start(&input, Some(tmp.path()));
    let logs: String = std::fs::read_dir(tmp.path().join("logs"))
        .expect("factory session log dir")
        .filter_map(Result::ok)
        .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
        .collect();
    let fired = logs
        .lines()
        .find(|line| line.contains("\"session_start_fired\""))
        .unwrap_or_else(|| panic!("no session_start_fired record: {logs}"));
    assert!(fired.contains("\"source\":\"compact\""), "{fired}");
    assert!(fired.contains("\"role\":\"worker\""), "{fired}");
    assert!(fired.contains("\"agent\":\"d4-worker\""), "{fired}");
    let record: serde_json::Value = serde_json::from_str(fired).unwrap();
    assert_eq!(record["transcript_path"], "/private/native-session.jsonl");
    assert_eq!(record["harness"], "claude");
    assert!(
        fired.contains("\"session_id\":\"staging-session\""),
        "{fired}"
    );
}

#[test]
fn session_start_includes_staging_banner_for_worker() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("config.toml"),
        "[staging]\nlarge_artifact_dir = \"/mnt/datacube/staging\"\n",
    )
    .unwrap();
    let _env = staging_env("worker");

    let input = session_input(tmp.path().to_str().unwrap());
    let context = additional_context(handle_session_start(&input, Some(tmp.path())).unwrap());

    assert!(context.contains("/mnt/datacube/staging"), "{context}");
}

#[test]
fn supervisor_session_start_warns_about_active_peer_but_not_itself() {
    let with_peer = tempfile::tempdir().unwrap();
    let peer_store = crate::store::open_agent_store(with_peer.path()).unwrap();
    peer_store.init().unwrap();
    let peer = Agent::new_with_role(
        "peer-supervisor-session".to_string(),
        "peer-supervisor".to_string(),
        AgentRole::Supervisor,
    );
    peer_store.register(&peer).unwrap();

    let mut env = staging_env("supervisor");
    env.set("CAS_AGENT_NAME", "current-supervisor");
    let input = session_input(with_peer.path().to_str().unwrap());
    let context =
        additional_context(handle_session_start(&input, Some(with_peer.path())).unwrap());
    assert!(context.contains("CONCURRENT SUPERVISORS ACTIVE: peer-supervisor"));

    let no_peer = tempfile::tempdir().unwrap();
    let input = session_input(no_peer.path().to_str().unwrap());
    let context =
        additional_context(handle_session_start(&input, Some(no_peer.path())).unwrap());
    assert!(
        !context.contains("CONCURRENT SUPERVISORS ACTIVE"),
        "a lone supervisor must not receive a false concurrent-supervisor warning: {context}"
    );
}

#[test]
fn session_start_honors_configured_context_limit() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("config.toml"),
        "[hooks]\ncontext_limit = 3\nsession_start_memories = true\n",
    )
    .unwrap();

    let store = crate::store::SqliteStore::open(tmp.path()).unwrap();
    store.init().unwrap();
    for index in 0..5 {
        store
            .add(&crate::types::Entry::new(
                format!("context-limit-{index}"),
                format!("context limit candidate {index}"),
            ))
            .unwrap();
    }

    let _env = staging_env("worker");
    let input = session_input(tmp.path().to_str().unwrap());
    let context = additional_context(handle_session_start(&input, Some(tmp.path())).unwrap());

    assert!(
        context.contains("## Helpful Memories (3 memories"),
        "configured context_limit must cap Helpful Memories at three: {context}"
    );
    assert_eq!(
        context
            .lines()
            .filter(|line| line.contains("context limit candidate"))
            .count(),
        3,
        "configured context_limit must inject exactly three memories: {context}"
    );
}

/// cas-0f5b: the launch canary the factory checks before confirming a
/// Claude worker. A factory agent's SessionStart writes it; a plain
/// session (no CAS_FACTORY_MODE) does not.
#[test]
fn cas_0f5b_factory_session_start_writes_the_hook_canary() {
    let tmp = tempfile::tempdir().unwrap();
    let mut env = staging_env("worker");
    env.set("CAS_AGENT_NAME", "canary-worker-1");
    env.set("CAS_FACTORY_MODE", "1");
    let launched = std::time::SystemTime::now();
    let input = session_input(tmp.path().to_str().unwrap());
    handle_session_start(&input, Some(tmp.path())).unwrap();
    assert!(crate::factory_hook_canary::fired_since(
        tmp.path(),
        "canary-worker-1",
        launched
    ));

    let plain = tempfile::tempdir().unwrap();
    env.remove("CAS_FACTORY_MODE");
    handle_session_start(&input, Some(plain.path())).unwrap();
    assert!(!crate::factory_hook_canary::marker_path(plain.path(), "canary-worker-1").exists());
}

#[test]
fn session_start_reports_channel_evidence_without_network_cas_cf25() {
    let tmp = tempfile::tempdir().unwrap();
    let _env = staging_env("worker");
    std::fs::write(tmp.path().join("config.toml"),
        "[project]\ncanonical_id = 'qa.invalid/channels'\n[slack]\nchannels = ['C03CONFIG', 'C04NEW']\n").unwrap();
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    crate::cloud::CloudConfig {
        endpoint: format!("http://{}", server.server_addr()),
        // Cached diagnostics work while logged out. This also avoids the
        // handler's unrelated personal-pattern/suggestion GETs.
        token: None,
        team_id: Some("qa-team".into()),
        ..Default::default()
    }
    .save_to_cas_dir(tmp.path())
    .unwrap();
    let input = session_input(tmp.path().to_str().unwrap());
    let unchecked = additional_context(handle_session_start(&input, Some(tmp.path())).unwrap());
    assert!(unchecked.contains("C03CONFIG: unchecked"), "{unchecked}");
    let now = chrono::Utc::now();
    let path = tmp.path().join("violet-channel-check.json");
    let mut snapshot = serde_json::json!({
        "schema": 1, "project_id": "qa.invalid/channels", "team_id": "qa-team",
        "checked_at": now, "channels": [{"channel_id":"C03CONFIG", "flags":["cloud_unverified"]}]
    });
    std::fs::write(&path, snapshot.to_string()).unwrap();
    let flagged = additional_context(handle_session_start(&input, Some(tmp.path())).unwrap());
    assert!(flagged.contains("C03CONFIG: cloud_unverified"), "{flagged}");
    assert!(flagged.contains("C04NEW: unchecked"), "{flagged}");
    snapshot["checked_at"] = serde_json::json!(now - chrono::Duration::hours(25));
    std::fs::write(&path, snapshot.to_string()).unwrap();
    let stale = additional_context(handle_session_start(&input, Some(tmp.path())).unwrap());
    assert!(stale.contains("C03CONFIG: stale"), "{stale}");
    assert!(stale.contains("cloud_unverified"), "{stale}");
    snapshot["team_id"] = serde_json::json!("different-team");
    std::fs::write(&path, snapshot.to_string()).unwrap();
    let foreign = additional_context(handle_session_start(&input, Some(tmp.path())).unwrap());
    assert!(foreign.contains("C03CONFIG: unchecked"), "{foreign}");
    assert!(!foreign.contains("cloud_unverified"), "{foreign}");
    snapshot["team_id"] = serde_json::json!("qa-team");
    snapshot["checked_at"] = serde_json::json!(now);
    snapshot["channels"] = serde_json::json!([
        {"channel_id":"C03CONFIG", "flags":[]}, {"channel_id":"C04NEW", "flags":[]}
    ]);
    std::fs::write(&path, snapshot.to_string()).unwrap();
    let healthy = additional_context(handle_session_start(&input, Some(tmp.path())).unwrap());
    assert!(!healthy.contains("Configured Slack channels"), "{healthy}");
    assert!(
        server.try_recv().unwrap().is_none(),
        "session-start channel diagnostics must stay offline"
    );
}

/// Production-shape regression for cas-066a: the real worker guidance,
/// Cassy task/memory/search reminder, factory identity, and host/runtime
/// banners must fit below the 12 KiB harness boundary with enough margin
/// for representative identifier growth. Optional listings may degrade;
/// these protected semantics may not.
#[test]
fn worker_session_start_protected_context_has_hard_limit_margin() {
    const HARD_LIMIT: usize = 12_288;
    const REQUIRED_MARGIN: usize = 800;

    let tmp = tempfile::tempdir().unwrap();
    let mut env = staging_env("worker");
    env.set(
        "CAS_AGENT_NAME",
        "worker-with-a-representative-long-factory-name",
    );
    env.set(
        "CAS_AGENT_ID",
        "codex-worker-with-a-representative-long-session-identity",
    );
    env.set("CAS_FACTORY_SESSION", "representative-factory-session");

    let input = HookInput {
        session_id: "7d3511aa-9cf5-44d8-921d-0289bd66fe0a".to_string(),
        cwd: tmp.path().to_string_lossy().into_owned(),
        hook_event_name: "SessionStart".to_string(),
        permission_mode: Some("default".to_string()),
        ..HookInput::default()
    };
    let context = additional_context(handle_session_start(&input, Some(tmp.path())).unwrap());

    assert!(
        context.len() <= HARD_LIMIT - REQUIRED_MARGIN,
        "worker SessionStart protected context is {} bytes; require at least \
         {REQUIRED_MARGIN}B margin below the {HARD_LIMIT}B harness limit",
        context.len()
    );

    let prefix = crate::harness_policy::own_tool_prefix();
    for required in [
        "## 📋 CAS Context",
        &format!("`{prefix}task`"),
        &format!("`{prefix}memory`"),
        &format!("`{prefix}search`"),
        "**You**: worker-with-a-representative-long-factory-name (worker)",
        "# Factory Worker",
        "Never self-dispatch",
        "One task at a time",
        "Scope is frozen",
        "Honor non-goals and layer boundaries",
        "Never block the pane",
        "cas qa ledger init",
        "cas qa ledger check",
        "MERGE REQUIRED",
    ] {
        assert!(
            context.contains(required),
            "worker SessionStart lost mandatory protected guidance: {required:?}"
        );
    }
}

#[test]
fn session_start_resume_replays_only_changed_context_cas_ea0c() {
    let tmp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(tmp.path()).unwrap();
    let mut env = staging_env("worker");
    env.set("CAS_AGENT_NAME", "resume-worker");
    env.set("CAS_FACTORY_WORKER_CLI", "codex");
    env.set("CAS_HOOK_HARNESS", "codex");
    env.set(
        "CAS_CLONE_PATH",
        tmp.path().join("assigned-worktree").to_str().unwrap(),
    );
    let hold_path = root.join(cas_store::project_hold::STATE_FILE);
    std::fs::create_dir_all(hold_path.parent().unwrap()).unwrap();
    std::fs::write(
        hold_path,
        r#"{"active":{"reason":"Review the plan","operator":"Fixture","set_at":"2026-11-03T14:00:00Z"},"history":[]}"#,
    )
    .unwrap();

    let tasks = crate::store::open_task_store(&root).unwrap();
    tasks.init().unwrap();
    let mut task = Task::new("cas-resume".into(), "Prepare the draft".into());
    task.status = TaskStatus::InProgress;
    tasks.add(&task).unwrap();
    let set_staging = |dir| {
        std::fs::write(
            root.join("config.toml"),
            format!("[staging]\nlarge_artifact_dir = '{dir}'\n"),
        )
        .unwrap();
    };
    set_staging("/mnt/original");

    let context = |input: &HookInput| {
        let output = handle_session_start(input, Some(&root)).unwrap();
        let wire = serde_json::to_value(output).unwrap();
        let details = &wire["hookSpecificOutput"];
        assert!(details.get("reloadSkills").is_none());
        assert!(details.get("sessionTitle").is_none());
        details["additionalContext"].as_str().unwrap().to_owned()
    };
    let assert_headers = |text: &str| {
        assert!(
            text.starts_with("## Project hold\nProject hold: Review the plan\n"),
            "{text}"
        );
        assert!(
            text.split_once("\n\n")
                .unwrap()
                .1
                .starts_with("<worker-worktree-alert"),
            "{text}"
        );
    };
    let assert_full = |text: &str, active_task: &str| {
        assert_headers(text);
        for required in ["# Factory Worker", "Your tools (worker):", active_task] {
            assert!(text.contains(required), "{text}");
        }
    };

    let mut input = session_input(tmp.path().to_str().unwrap());
    input.source = Some("startup".into());
    let first = context(&input);
    assert_full(&first, "Prepare the draft");
    input.source = Some("resume".into());
    let resumed = context(&input);
    eprintln!(
        "SESSION_REPLAY first_chars={} resume_chars={}",
        first.chars().count(),
        resumed.chars().count()
    );
    assert_headers(&resumed);
    assert!(resumed.chars().count() <= 800, "{resumed}");
    assert!(resumed.contains("Cassy resume:"), "{resumed}");

    task.title = "Review the draft".into();
    tasks.update(&task).unwrap();
    set_staging("/mnt/updated");
    let changed = context(&input);
    assert_headers(&changed);
    for required in ["Cassy resume:", "Review the draft", "/mnt/updated"] {
        assert!(changed.contains(required), "{changed}");
    }
    for unchanged in ["# Factory Worker", "Your tools (worker):", "Codex skills:"] {
        assert!(!changed.contains(unchanged), "{changed}");
    }
    let repeated = context(&input);
    assert_eq!(repeated, resumed);

    // Changed instructions and history resets require a full reload.
    std::fs::write(tmp.path().join("AGENTS.md"), "New project guidance").unwrap();
    assert_full(&context(&input), "Review the draft");
    for source in ["compact", "clear", "startup"] {
        input.source = Some(source.into());
        assert_full(&context(&input), "Review the draft");
    }
    input.source = Some("resume".into());
    input.session_id = "new-session".into();
    assert_full(&context(&input), "Review the draft");
}

#[test]
fn session_start_includes_staging_banner_for_supervisor() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("config.toml"),
        "[staging]\nlarge_artifact_dir = \"/mnt/datacube/staging\"\n",
    )
    .unwrap();
    let _env = staging_env("supervisor");

    let input = session_input(tmp.path().to_str().unwrap());
    let context = additional_context(handle_session_start(&input, Some(tmp.path())).unwrap());

    assert!(context.contains("/mnt/datacube/staging"), "{context}");
}

#[test]
fn session_end_cancels_default_reminders_but_not_cross_session_opt_in() {
    let _env = super::fixtures::home_env();
    let project = tempfile::tempdir().unwrap();
    let cas_root = init_cas_dir(project.path()).unwrap();
    let reminders = open_reminder_store(&cas_root).unwrap();
    for cross_session in [false, true] {
        reminders
            .create_with_scope(
                "session-end-owner",
                None,
                "must not become stale",
                cas_store::ReminderTriggerType::Time,
                Some(chrono::Utc::now() + chrono::Duration::minutes(5)),
                None,
                None,
                3600,
                Some("factory-a"),
                Some("session-ending"),
                cross_session,
                None,
            )
            .unwrap();
    }

    handle_session_end(
        &HookInput {
            session_id: "session-ending".to_string(),
            cwd: project.path().to_string_lossy().into_owned(),
            hook_event_name: "SessionEnd".to_string(),
            ..HookInput::default()
        },
        Some(&cas_root),
    )
    .unwrap();

    let pending = reminders.list_pending("session-end-owner").unwrap();
    assert_eq!(pending.len(), 1);
    assert!(pending[0].cross_session);
    assert!(
        SqliteKnowledgeStore::open(&cas_root)
            .unwrap()
            .get_page_by_rel_path("current-state.md")
            .unwrap()
            .is_some(),
        "SessionEnd must write the deterministic current-state snapshot"
    );
}

#[test]
fn session_end_and_stop_compute_authoritative_session_outcomes_without_observations() {
    use cas_store::{
        NewSkillInvocation, SkillSourceKind, SkillTriggerChannel, SqliteStore,
        SqliteSurfacedArtifactStore, SqliteTaskStore, TaskStore, skill_invocation_event_key,
    };
    use cas_types::{Entry, EntryType, Session, SessionOutcome, Task, TaskStatus};

    let _env = super::fixtures::home_env();
    let project = tempfile::tempdir().unwrap();
    let cas_root = init_cas_dir(project.path()).unwrap();
    let cwd = project.path().to_string_lossy().into_owned();
    let sqlite = SqliteStore::open(&cas_root).unwrap();
    let tasks = SqliteTaskStore::open(&cas_root).unwrap();
    let surface = SqliteSurfacedArtifactStore::open(&cas_root).unwrap();

    // 1. Zero observations + closed task -> SessionEnd must NOT early-return; records TasksCompleted.
    let s_task = Session::new("sess-closed-task".into(), cwd.clone(), None);
    sqlite.start_session(&s_task).unwrap();
    let mut task = Task::new("cas-done-1".into(), "Closed task".into());
    task.status = TaskStatus::Closed;
    task.assignee = Some("sess-closed-task".into());
    task.closed_at = Some(chrono::Utc::now());
    tasks.add(&task).unwrap();

    handle_session_end(
        &HookInput {
            session_id: "sess-closed-task".into(),
            cwd: cwd.clone(),
            hook_event_name: "SessionEnd".into(),
            ..HookInput::default()
        },
        Some(&cas_root),
    )
    .unwrap();
    let ended_task = sqlite.get_session("sess-closed-task").unwrap().unwrap();
    assert_eq!(ended_task.outcome, Some(SessionOutcome::TasksCompleted));
    assert!(ended_task.ended_at.is_some());

    // 2. Learning entry + Stop hook (no SessionEnd) -> records LearningsCreated.
    let s_learn = Session::new("sess-learning-stop".into(), cwd.clone(), None);
    sqlite.start_session(&s_learn).unwrap();
    let mut learning = Entry::new("ent-learn-1".into(), "Important insight".into());
    learning.entry_type = EntryType::Learning;
    learning.session_id = Some("sess-learning-stop".into());
    sqlite.add(&learning).unwrap();

    crate::hooks::handle_stop(
        &HookInput {
            session_id: "sess-learning-stop".into(),
            cwd: cwd.clone(),
            hook_event_name: "Stop".into(),
            ..HookInput::default()
        },
        Some(&cas_root),
    )
    .unwrap();
    let ended_learn = sqlite.get_session("sess-learning-stop").unwrap().unwrap();
    assert_eq!(ended_learn.outcome, Some(SessionOutcome::LearningsCreated));

    // 3. Skill invocation only (zero observations) -> SessionEnd records Exploration.
    let s_explore = Session::new("sess-skill-only".into(), cwd.clone(), None);
    sqlite.start_session(&s_explore).unwrap();
    surface
        .record_skill_invocation(&NewSkillInvocation {
            event_key: skill_invocation_event_key("sess-skill-only", "call-1", "cas-worker", "SKILL.md"),
            project_id: String::new(),
            session_id: "sess-skill-only".into(),
            task_id: None,
            skill_name: "cas-worker".into(),
            skill_source: SkillSourceKind::Builtin,
            trigger_channel: SkillTriggerChannel::McpShow,
            resource_path: "SKILL.md".into(),
            tokens_loaded: 200,
            harness: "claude".into(),
            model: None,
            invoked_at: None,
        })
        .unwrap();
    handle_session_end(
        &HookInput {
            session_id: "sess-skill-only".into(),
            cwd: cwd.clone(),
            hook_event_name: "SessionEnd".into(),
            ..HookInput::default()
        },
        Some(&cas_root),
    )
    .unwrap();
    assert_eq!(
        sqlite.get_session("sess-skill-only").unwrap().unwrap().outcome,
        Some(SessionOutcome::Exploration)
    );

    // 4. Truly empty session -> SessionEnd records Abandoned (not NULL).
    let s_empty = Session::new("sess-empty".into(), cwd.clone(), None);
    sqlite.start_session(&s_empty).unwrap();
    handle_session_end(
        &HookInput {
            session_id: "sess-empty".into(),
            cwd,
            hook_event_name: "SessionEnd".into(),
            ..HookInput::default()
        },
        Some(&cas_root),
    )
    .unwrap();
    assert_eq!(
        sqlite.get_session("sess-empty").unwrap().unwrap().outcome,
        Some(SessionOutcome::Abandoned)
    );
}
