//! Operator-only write roots and per-task write grants (cas-3147, GH #1169,
//! GH #1182).
//!
//! `cas config set factory.write_roots` writes `[factory] write_roots` in the
//! project's `.cas/config.toml`; it refuses only a factory worker cgroup, so
//! the operator's `! cas …` inside an agent pane works. The grant commands
//! write `.cas/operator/write-policy.toml`; they refuse any agent context (see
//! [`operator_context_refusal`]) and ask the operator to confirm at the
//! terminal. The PreToolUse hook refuses agent tool calls that run these
//! commands or write either file.

use std::io::{BufRead, Write};
use std::path::Path;

use crate::cli::Cli;
use crate::config::operator_policy::{
    InvocationContext, load_operator_policy, operator_context_refusal, operator_policy_path,
    parse_modes, parse_project_write_roots, resolve_operator_path, resolve_project_write_root,
    save_operator_policy,
};

/// `cas config grant-write`: a one-off write grant bound to one open task.
///
/// Operator-only, guardrail-grade (not security-grade): agents share your Unix
/// user, so Cassy's tool-call hook is what stops them; this command's own
/// agent checks are defence in depth.
#[derive(clap::Parser)]
#[command(
    after_help = "Guardrail-grade, not security-grade: the operator and the agents share a Unix user. Cassy's PreToolUse hook refuses agents that run this command or write .cas/operator/; the checks here (no agent environment, no agent ancestor, no factory cgroup, a terminal, a typed confirmation) are defence in depth."
)]
pub struct ConfigGrantWriteArgs {
    /// Task the grant is bound to; it ends when the task closes
    #[arg(long)]
    pub task: String,
    /// Directory or file the task may write; an existing exact .env.example/.env.sample/.env.template/.env.test/.env.test.local file also permits its assigned worker to edit it
    #[arg(long)]
    pub path: String,
    /// Modes, e.g. create+edit (default) or create+edit+delete
    #[arg(long, default_value = "create+edit")]
    pub mode: String,
    /// Why the operator grants it; recorded on the task
    #[arg(long)]
    pub reason: String,
}

/// `cas config revoke-write`: remove a task's grants (all, or one path).
#[derive(clap::Parser)]
pub struct ConfigRevokeWriteArgs {
    #[arg(long)]
    pub task: String,
    #[arg(long)]
    pub path: Option<String>,
}

/// cas-0d4f0: refuse to save `after` over `before` when that changes a
/// security-relevant key and `context` (read only when one changes) is not
/// the operator at a terminal. Every config save path calls this.
pub(crate) fn guard_operator_config(
    before: &crate::config::Config,
    after: &crate::config::Config,
    context: impl FnOnce() -> InvocationContext,
) -> anyhow::Result<()> {
    let changed = crate::config::operator_policy::changed_operator_config_keys(before, after);
    if changed.is_empty() {
        return Ok(());
    }
    if let Some(refusal) =
        crate::config::operator_policy::operator_config_refusal(&changed, &context())
    {
        anyhow::bail!(crate::gates::tag("H-41", refusal));
    }
    Ok(())
}

// gate[H-41 cli]: Operator-only CLI context check
fn require_operator() -> anyhow::Result<()> {
    if let Some(refusal) = operator_context_refusal(&InvocationContext::from_process()) {
        anyhow::bail!(crate::gates::tag("H-41", refusal));
    }
    Ok(())
}

fn confirm(prompt: &str, expected: &str) -> anyhow::Result<()> {
    let mut out = std::io::stdout();
    write!(out, "{prompt}\nType `{expected}` to confirm: ")?;
    out.flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    if line.trim() != expected {
        anyhow::bail!(crate::gates::tag("H-41", "not confirmed; nothing changed"));
    }
    Ok(())
}

fn record_event(cas_root: &Path, event: &str, fields: &[(&str, &str)]) {
    let _ = crate::hooks::handlers::session_hygiene::append_factory_session_event(cas_root, event, fields);
}

/// `cas config set factory.write_roots <value>` (GH #1182).
///
/// Writes `[factory] write_roots` in the project's `.cas/config.toml`. The
/// operator usually runs this as `! cas …` inside an agent pane, which
/// carries agent environment and has no terminal, so the only refusal here is
/// a factory worker cgroup; agents running it as a tool call are refused by
/// the PreToolUse hook. Roots left in the cas-3147 operator policy file are
/// moved into config.toml (an empty value clears both).
pub(crate) fn execute_set_write_roots(value: &str, cli: &Cli, cas_root: &Path) -> anyhow::Result<()> {
    let cgroup = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    let change = set_project_write_roots(value, cas_root, &cgroup)?;
    let config_path = cas_root.join("config.toml").display().to_string();
    if cli.json {
        println!(
            "{}",
            serde_json::json!({
                "key": "factory.write_roots",
                "old_value": change.previous,
                "new_value": change.stored,
                "migrated_from_operator_policy": change.migrated,
                "dropped_from_operator_policy": change.dropped,
                "ignored_in_projects": change.ignored_in_projects.iter()
                    .map(|(project, root, reason)| serde_json::json!({"project": project, "root": root, "reason": reason}))
                    .collect::<Vec<_>>(),
                "path": config_path,
            })
        );
        return Ok(());
    }
    // cas-f0ea0: from a directory whose store is ~/.cas (such as $HOME), the
    // roots are the user-level list every project uses.
    let (file, scope) = if crate::config::operator_policy::is_user_store(cas_root) {
        ("~/.cas/config.toml", "Agents in every project")
    } else {
        (".cas/config.toml", "This project's agents")
    };
    if change.stored.is_empty() {
        println!("Cleared factory.write_roots in {file}");
    } else {
        println!("Set factory.write_roots in {file}.");
        println!("{scope} may create, edit and delete files beneath:");
        for root in &change.stored {
            println!("  {root}");
        }
    }
    if !change.migrated.is_empty() {
        println!("Moved from .cas/operator/write-policy.toml:");
        for path in &change.migrated {
            println!("  {path}");
        }
    }
    if !change.dropped.is_empty() {
        eprintln!("Dropped legacy roots that are no longer allowed:");
        for entry in &change.dropped {
            eprintln!("  {entry}");
        }
    }
    if !change.ignored_in_projects.is_empty() {
        eprintln!("warning: stored, but these projects ignore the root:");
        for (project, root, reason) in &change.ignored_in_projects {
            eprintln!("  {project}: {root}: {}", reason.replace('\n', " "));
        }
    }
    Ok(())
}

/// What `cas config set factory.write_roots` changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WriteRootsChange {
    pub previous: Vec<String>,
    pub stored: Vec<String>,
    /// Roots moved from the cas-3147 operator policy file into config.toml.
    pub migrated: Vec<String>,
    /// Legacy roots that no longer pass validation, with the reason.
    pub dropped: Vec<String>,
    /// User-level sets only: `(project Cassy directory, root, reason)` for each
    /// registered project that will ignore a stored root (cas-5245).
    pub ignored_in_projects: Vec<(String, String, String)>,
}

/// Cassy directories of the projects in the host registry.
fn registered_project_cas_roots() -> Vec<std::path::PathBuf> {
    use crate::store::KnownRepoStore;
    crate::store::known_repos::open_host_known_repo_store()
        .and_then(|store| store.list().map_err(Into::into))
        .unwrap_or_default()
        .into_iter()
        .map(|repo| repo.path.join(".cas"))
        .filter(|cas| cas.is_dir())
        .collect()
}

/// Validate `value`, migrate legacy roots and write `[factory] write_roots`
/// to `cas_root/config.toml`. `cgroup` is the caller's `/proc/self/cgroup`;
/// a factory worker or server cgroup is refused.
pub(crate) fn set_project_write_roots(
    value: &str,
    cas_root: &Path,
    cgroup: &str,
) -> anyhow::Result<WriteRootsChange> {
    if let Some(refusal) = crate::config::operator_policy::worker_cgroup_refusal(cgroup) {
        anyhow::bail!(crate::gates::tag("H-41", refusal));
    }
    let mut roots = parse_project_write_roots(value, cas_root)?;
    let clearing = roots.is_empty();

    // Migrate legacy cas-3147 roots out of the operator policy file; an empty value
    // clears them too. Grants stay in the file.
    let mut legacy = load_operator_policy(cas_root)?;
    let mut migrated = Vec::new();
    let mut dropped = Vec::new();
    if !clearing {
        for root in &legacy.roots {
            match resolve_project_write_root(&root.path.display().to_string(), cas_root) {
                Ok(path) if !roots.contains(&path) => {
                    migrated.push(path.display().to_string());
                    roots.push(path);
                }
                Ok(_) => {}
                Err(error) => dropped.push(format!("{} ({error})", root.path.display())),
            }
        }
    }

    let mut config = crate::config::Config::load(cas_root)?;
    let stored: Vec<String> = roots.iter().map(|root| root.display().to_string()).collect();
    let previous = crate::cli::config::read_ops::update_config_in_place(
        &mut config,
        "factory.write_roots",
        cas_root,
        |before, after| {
            let previous = before.factory().write_roots;
            after.set_factory_write_roots(stored.clone());
            Ok(previous)
        },
        // The worker-cgroup refusal above is this key's operator-only guard:
        // operator commands from an agent pane are intentionally supported.
        |_, _| Ok(()),
    )?;

    if !legacy.roots.is_empty() {
        legacy.roots.clear();
        if legacy.grants.is_empty() {
            match std::fs::remove_file(operator_policy_path(cas_root)) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        } else {
            save_operator_policy(cas_root, &legacy)?;
        }
    }

    let joined = stored.join(",");
    record_event(cas_root, "operator_write_roots_set", &[("roots", joined.as_str())]);
    // A user-level root applies to every project, and each project may drop
    // it; the operator is told which, now, not when an agent is refused.
    let ignored_in_projects = if crate::config::operator_policy::is_user_store(cas_root) {
        crate::config::operator_policy::user_write_roots_ignored_by(&stored, &registered_project_cas_roots())
            .into_iter()
            .map(|(project, root, reason)| (project.display().to_string(), root, reason))
            .collect()
    } else {
        Vec::new()
    };
    Ok(WriteRootsChange { previous, stored, migrated, dropped, ignored_in_projects })
}

/// What the write-roots getter reports for one project.
pub(crate) fn write_roots_report(cas_root: &Path) -> anyhow::Result<serde_json::Value> {
    let config = crate::config::Config::load(cas_root)?;
    let roots = config.factory().write_roots;
    let legacy: Vec<String> = load_operator_policy(cas_root)
        .map(|policy| policy.roots.iter().map(|root| root.path.display().to_string()).collect())
        .unwrap_or_default();
    // cas-f0ea0: the user-level roots and the Downloads folder apply too, and
    // (cas-2d9a) this project's Claude memory folder.
    let every_project: Vec<String> = crate::config::operator_policy::effective_write_roots(
        &[],
        &crate::config::operator_policy::user_write_roots(),
        cas_root,
    )
    .into_iter()
    .map(|root| root.display().to_string())
    .filter(|root| !roots.contains(root))
    .collect();
    // Roots enforcement drops for this project, with the reason (cas-5245).
    let ignored: Vec<serde_json::Value> = crate::config::operator_policy::ignored_write_roots(
        &roots,
        &crate::config::operator_policy::user_write_roots(),
        cas_root,
    )
    .into_iter()
    .map(|(root, reason)| serde_json::json!({"root": root, "reason": reason}))
    .collect();
    Ok(serde_json::json!({
        "key": "factory.write_roots",
        "value": roots,
        "legacy_operator_policy_roots": legacy,
        "every_project_roots": every_project,
        "ignored_roots": ignored,
    }))
}

/// The getter for the write roots: the config.toml value, plus a
/// note on stderr for roots still honoured from the cas-3147 operator policy file.
pub(crate) fn execute_get_write_roots(cli: &Cli, cas_root: &Path) -> anyhow::Result<()> {
    let report = write_roots_report(cas_root)?;
    if cli.json {
        println!("{report}");
        return Ok(());
    }
    let strings = |key: &str| -> Vec<String> {
        report[key].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_string)).collect()
    };
    let roots = strings("value");
    let every_project = strings("every_project_roots");
    let legacy = strings("legacy_operator_policy_roots");
    println!("{}", roots.join(","));
    if let Some(ignored) = report["ignored_roots"].as_array().filter(|list| !list.is_empty()) {
        eprintln!("note: configured but ignored for this project:");
        for entry in ignored {
            eprintln!("  {}: {}", entry["root"].as_str().unwrap_or_default(), entry["reason"].as_str().unwrap_or_default());
        }
    }
    if !every_project.is_empty() {
        eprintln!("note: user-level, Downloads and Claude memory roots also apply:");
        for root in &every_project {
            eprintln!("  {root}");
        }
    }
    if !legacy.is_empty() {
        eprintln!("note: also honoured from .cas/operator/write-policy.toml:");
        for root in &legacy {
            eprintln!("  {root}");
        }
        eprintln!("`cas config set factory.write_roots` moves them into config.toml.");
    }
    Ok(())
}

/// `cas config grant-write`.
pub(crate) fn execute_grant_write(args: &ConfigGrantWriteArgs, cli: &Cli, cas_root: &Path) -> anyhow::Result<()> {
    require_operator()?;
    if args.reason.trim().is_empty() {
        anyhow::bail!("--reason is required: it is recorded on the task");
    }
    let task_store = crate::store::open_task_store(cas_root)?;
    let task = task_store.get(&args.task)?;
    if task.status == cas_types::TaskStatus::Closed {
        anyhow::bail!("task {} is closed; a grant ends when its task closes", task.id);
    }
    let path = resolve_operator_path(&args.path, cas_root)?;
    // Validate before asking the operator to confirm.
    parse_modes(&args.mode)?;
    confirm(
        &format!(
            "Grant agents working on {} ({}) write access to {} ({}) until the task closes.\nReason: {}",
            task.id,
            task.title,
            path.display(),
            args.mode,
            args.reason.trim()
        ),
        &path.display().to_string(),
    )?;
    let grant = crate::config::operator_policy::record_operator_grant(
        cas_root,
        task_store.as_ref(),
        &task.id,
        &path.display().to_string(),
        &args.mode,
        &args.reason,
        &crate::config::operator_policy::GrantSource::OperatorCli,
    )?;
    let path = grant.path;
    let path_text = path.display().to_string();
    if cli.json {
        println!("{}", serde_json::json!({"task": task.id, "path": path_text, "mode": args.mode}));
    } else {
        println!("Granted {path_text} ({}) to {} until it closes", args.mode, task.id);
    }
    Ok(())
}

/// `cas config revoke-write`.
pub(crate) fn execute_revoke_write(args: &ConfigRevokeWriteArgs, cli: &Cli, cas_root: &Path) -> anyhow::Result<()> {
    require_operator()?;
    let task_store = crate::store::open_task_store(cas_root)?;
    let removed = crate::config::operator_policy::revoke_operator_grants(
        cas_root,
        task_store.as_ref(),
        &args.task,
        args.path.as_deref(),
        &crate::config::operator_policy::GrantSource::OperatorCli,
    )?;
    if cli.json {
        println!("{}", serde_json::json!({"task": args.task, "removed": removed}));
    } else {
        println!("Revoked {removed} grant(s) for {}", args.task);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn non_default_roundtrip_value(
        key: &str,
        meta: &crate::config::ConfigMeta,
        before: &crate::config::Config,
    ) -> String {
        let mut candidates = Vec::new();
        match meta.value_type {
            crate::config::ConfigType::Bool => {
                candidates.extend(["true".to_owned(), "false".to_owned()]);
            }
            crate::config::ConfigType::Int => {
                if let Ok(default) = meta.default.parse::<i64>() {
                    for delta in [1, -1, 2, -2] {
                        if let Some(value) = default.checked_add(delta) {
                            candidates.push(value.to_string());
                        }
                    }
                }
                candidates.extend(["0", "1", "2", "5", "10", "60", "100"].into_iter().map(str::to_owned));
            }
            crate::config::ConfigType::Float => {
                if let Ok(default) = meta.default.parse::<f64>() {
                    candidates.extend([default + 0.25, default - 0.25].into_iter().map(|value| value.to_string()));
                }
                candidates.extend(["0.25", "0.5", "0.75", "1.25"].into_iter().map(str::to_owned));
            }
            crate::config::ConfigType::String => {}
            crate::config::ConfigType::StringList => {
                candidates.extend(["roundtrip-one", "roundtrip-one,roundtrip-two"].into_iter().map(str::to_owned));
            }
        }
        if let crate::config::Constraint::OneOf(values) = &meta.constraint {
            candidates.extend(values.iter().cloned());
        }
        candidates.extend(meta.examples().into_iter().map(str::to_owned));
        candidates.extend(
            [
                "roundtrip-value",
                "roundtrip-model",
                "roundtrip/path",
                "example/repo",
                "/tmp/cas-config-roundtrip",
                "https://example.com",
                "auto",
                "enabled",
                "disabled",
                "claude",
                "codex",
                "low",
                "medium",
                "high",
                "required",
                "loopback",
                "cloud",
                "warn",
                "retrieval,helpful",
                "[]",
                r#"[{"workspace_id":"T123","user_id":"U123","minimum_interval_secs":60,"mode":"warn"}]"#,
            ]
            .into_iter()
            .map(str::to_owned),
        );
        candidates.dedup();

        let before_value = before.get(key);
        for candidate in &candidates {
            if before_value.as_deref() == Some(candidate.as_str()) || meta.validate(candidate).is_err() {
                continue;
            }
            let mut probe = before.clone();
            if probe.set(key, candidate).is_ok() && probe.get(key) != before_value {
                return candidate.clone();
            }
        }

        candidates
            .into_iter()
            .find(|candidate| before_value.as_deref() != Some(candidate.as_str()) && meta.validate(candidate).is_ok())
            .unwrap_or_else(|| panic!("no valid non-default round-trip value for {key}"))
    }
    use crate::cli::config::read_ops::set_config_value;
    use crate::config::Config;
    use crate::config::operator_policy::{
        OperatorWriteGrant, OperatorWriteMode, OperatorWritePolicy, OperatorWriteRoot,
    };
    use crate::test_env_guard::TestEnvGuard;

    fn agent() -> InvocationContext {
        InvocationContext {
            env_names: ["HOME", "CLAUDECODE"].into_iter().map(String::from).collect(),
            ancestors: vec!["-bash".into()],
            ..InvocationContext::default()
        }
    }

    fn operator() -> InvocationContext {
        InvocationContext {
            env_names: ["HOME", "PATH"].into_iter().map(String::from).collect(),
            ancestors: vec!["-bash".into()],
            stdin_is_terminal: true,
            stdout_is_terminal: true,
            cgroup: String::new(),
        }
    }

    #[test]
    fn issue_repository_set_rejects_invalid_slugs_without_saving_cas_d3e9() {
        let _env = TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        let mut config = Config::load(&root).unwrap();
        for key in ["issues.repo", "issues.components.cassy", "issues.components.violet", "issues.components.cloud"] {
            let default = Config::default().get(key).unwrap();
            set_config_value(&mut config, key, " owner/repo.name-1_2 ", &root, agent).unwrap();
            assert_eq!(Config::load(&root).unwrap().get(key).as_deref(), Some("owner/repo.name-1_2"));
            let stored = std::fs::read(root.join("config.toml")).unwrap();
            for invalid in ["bad/repo/extra", "owner", "/repo", "owner/", "own er/repo", "owner/repo\nother", "https://github.com/owner/repo"] {
                let error = set_config_value(&mut config, key, invalid, &root, agent)
                    .expect_err("malformed repository must be refused before saving").to_string();
                assert!(error.contains("owner/name"), "{key}: {error}");
                assert_eq!(config.get(key).as_deref(), Some("owner/repo.name-1_2"), "invalid write mutated {key}");
                assert_eq!(std::fs::read(root.join("config.toml")).unwrap(), stored, "invalid write saved {key}");
            }
            set_config_value(&mut config, key, "  ", &root, agent).unwrap();
            assert_eq!(Config::load(&root).unwrap().get(key).as_deref(), Some(default.as_str()), "blank clears {key}");
        }
    }

    /// cas-0d4f0: `cas config set` refuses a security-relevant key from an
    /// agent and leaves config.toml unchanged; ordinary keys stay settable,
    /// and the operator at a terminal can still set the key.
    #[test]
    fn cas_0d4f0_config_set_refuses_operator_keys_from_agents() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        let mut config = Config::load(&root).unwrap();
        let error = set_config_value(&mut config, "slack.transport", "any", &root, agent)
            .unwrap_err()
            .to_string();
        assert!(error.contains("slack.transport"), "{error}");
        let mut config = Config::load(&root).unwrap();
        let error = set_config_value(&mut config, "verification.enabled", "false", &root, agent)
            .unwrap_err()
            .to_string();
        assert!(error.contains("verification.enabled"), "{error}");
        assert_ne!(
            Config::load(&root).unwrap().get("verification.enabled").as_deref(),
            Some("false")
        );
        assert_ne!(Config::load(&root).unwrap().get("slack.transport").as_deref(), Some("any"));

        let mut config = Config::load(&root).unwrap();
        let webhook = "https://hooks.example.test/services/secret";
        let error = set_config_value(
            &mut config,
            "notifications.webhook_url",
            webhook,
            &root,
            agent,
        )
        .expect_err("agents cannot choose a destination for notification text")
        .to_string();
        assert!(
            error.contains("notifications.webhook_url"),
            "{error}"
        );
        assert_eq!(config.get("notifications.webhook_url").as_deref(), Some(""));
        assert_eq!(
            Config::load(&root).unwrap().get("notifications.webhook_url").as_deref(),
            Some("")
        );

        // These event switches cause notification text to leave the machine
        // when an operator has configured a webhook, so keep them under the
        // same operator gate as the destination.
        for key in [
            "notifications.on_permission_prompt",
            "notifications.on_idle_prompt",
            "notifications.on_auth_success",
        ] {
            let mut config = Config::load(&root).unwrap();
            let error = set_config_value(&mut config, key, "true", &root, agent)
                .expect_err("agents cannot enable outbound notification events")
                .to_string();
            assert!(error.contains(key), "{key}: {error}");
            assert_eq!(
                Config::load(&root).unwrap().get(key).as_deref(),
                Some("false"),
                "{key}"
            );
        }

        let mut config = Config::load(&root).unwrap();
        set_config_value(&mut config, "issues.repo", "example/project", &root, agent).unwrap();
        assert_eq!(
            Config::load(&root).unwrap().get("issues.repo").as_deref(),
            Some("example/project")
        );

        let mut config = Config::load(&root).unwrap();
        set_config_value(&mut config, "slack.transport", "any", &root, operator).unwrap();
        assert_eq!(Config::load(&root).unwrap().get("slack.transport").as_deref(), Some("any"));

        let mut config = Config::load(&root).unwrap();
        set_config_value(&mut config, "notifications.webhook_url", webhook, &root, operator).unwrap();
        assert_eq!(
            Config::load(&root).unwrap().get("notifications.webhook_url").as_deref(),
            Some(webhook)
        );
    }

    #[test]
    fn notifications_webhook_url_accepts_https_or_http_loopback_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();

        for url in [
            "http://example.test/webhook",
            "http://localhost.example.test/webhook",
            "http://127.0.0.1\\@evil.example/",
            "http://localhost\\@evil.example",
            "ftp://localhost/webhook",
            "not a url",
            "https://hooks.example.test/has space",
            "https://hooks.example.test/has\tcontrol",
            "https://hooks.example.test/has\ncontrol",
        ] {
            let mut config = Config::load(&root).unwrap();
            let error = set_config_value(
                &mut config,
                "notifications.webhook_url",
                url,
                &root,
                operator,
            )
            .expect_err("unsafe webhook URL must be refused")
            .to_string();

            assert_eq!(
                Config::load(&root).unwrap().get("notifications.webhook_url").as_deref(),
                Some("")
            );
        }

        for url in [
            "https://hooks.example.test/services/secret",
            "http://localhost:8123/webhook",
            "http://127.0.0.1:8123/webhook",
            "http://[::1]:8123/webhook",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let root = crate::store::init_cas_dir(dir.path()).unwrap();
            let mut config = Config::load(&root).unwrap();
            set_config_value(
                &mut config,
                "notifications.webhook_url",
                url,
                &root,
                operator,
            )
            .unwrap();
            assert_eq!(
                Config::load(&root).unwrap().get("notifications.webhook_url").as_deref(),
                Some(url)
            );
        }

        let dir = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        let mut config = Config::load(&root).unwrap();
        set_config_value(
            &mut config,
            "notifications.webhook_url",
            "HTTPS://Hooks.Example.Test/services/secret",
            &root,
            operator,
        )
        .unwrap();
        assert_eq!(
            Config::load(&root).unwrap().get("notifications.webhook_url").as_deref(),
            Some("https://hooks.example.test/services/secret")
        );
    }

    #[test]
    fn ct2_p3_commander_mirror_config_set_is_operator_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut config = Config::default();
        config.save(root).unwrap();
        let original = std::fs::read_to_string(root.join("config.toml")).unwrap();
        let error = set_config_value(&mut config, "factory.commander_mirror_enabled", "false", root, agent)
            .expect_err("agents cannot disable automatic replies").to_string();
        assert!(error.contains("factory.commander_mirror_enabled"));
        assert_eq!(std::fs::read_to_string(root.join("config.toml")).unwrap(), original);
        let mut config = Config::load(root).unwrap();
        set_config_value(&mut config, "factory.commander_mirror_enabled", "false", root, operator).unwrap();
        let original = std::fs::read_to_string(root.join("config.toml")).unwrap();
        let error = set_config_value(&mut config, "factory.commander_mirror_enabled", "true", root, agent)
            .expect_err("agents cannot undo the operator opt-out").to_string();

        assert_eq!(std::fs::read_to_string(root.join("config.toml")).unwrap(), original);
        let mut config = Config::load(root).unwrap();
        set_config_value(&mut config, "factory.commander_mirror_enabled", "true", root, operator).unwrap();
        assert!(Config::load(root).unwrap().factory().commander_mirror_enabled);
    }

    /// cas-0d4f0: reset, import and the line editor save through the same
    /// guard, so a whole-config replacement cannot relax a guard either.
    #[test]
    fn cas_0d4f0_whole_config_saves_refuse_operator_key_changes() {
        let before = Config::default();
        let mut after = before.clone();
        after.set("verification.force_bypass_allowed", "true").unwrap();
        assert!(guard_operator_config(&before, &after, agent).is_err());
        assert!(guard_operator_config(&before, &after, operator).is_ok());
        let mut ordinary = before.clone();
        ordinary.set("sync.min_helpful", "5").unwrap();
        assert!(
            guard_operator_config(&before, &ordinary, || panic!("context read for ordinary key"))
                .is_ok()
        );
    }

    /// The cgroup of an operator's terminal tab or the supervisor's pane.
    const PANE_CGROUP: &str =
        "0::/user.slice/user@1000.service/app.slice/app-org.kde.konsole-1.scope/tab(2).scope";

    /// An operator `! cas …` inside an agent pane: agent environment, no
    /// terminal (the test harness has none either).
    fn operator_in_agent_pane() -> TestEnvGuard {
        let mut env = TestEnvGuard::temp_home();
        for (key, value) in [
            ("CLAUDECODE", "1"),
            ("CLAUDE_CODE_ENTRYPOINT", "cli"),
            ("CAS_AGENT_ROLE", "supervisor"),
            ("CAS_SESSION_ID", "sess-1"),
            ("CAS_FACTORY_MODE", "1"),
        ] {
            env.set(key, value);
        }
        env
    }

    /// GH #1182 acceptance 3: the operator's `! cas config set
    /// factory.write_roots` from a pane with agent env and no TTY succeeds,
    /// writes config.toml with canonical paths, `get`/`list` show it, and an
    /// empty value clears it.
    #[test]
    fn gh_1182_operator_pane_sets_and_clears_write_roots_in_config_toml() {
        let env = operator_in_agent_pane();
        let home = env.home().to_path_buf();
        let project = home.join("projects/a");
        let cas_root = crate::store::init_cas_dir(&project).unwrap();
        let downloads = home.join("Downloads");
        let models = home.join("mnt-models");
        std::fs::create_dir_all(&downloads).unwrap();
        std::fs::create_dir_all(&models).unwrap();
        std::os::unix::fs::symlink(&models, home.join("models-link")).unwrap();

        let config_path = cas_root.join("config.toml");
        let original = "# operator-maintained config\n\
[sync]\n\
min_helpful = 3 # preserve sync value\n\
\n\
[factory]\n\
# compatibility spelling stays in place\n\
worker_build_jobs = \"4\"\n";
        std::fs::write(&config_path, original).unwrap();

        let change = set_project_write_roots(
            &format!("~/Downloads, {}", home.join("models-link").display()),
            &cas_root,
            PANE_CGROUP,
        )
        .expect("the operator's pane command succeeds");
        let expected = vec![downloads.display().to_string(), models.display().to_string()];
        assert_eq!(change.stored, expected, "`~` expands and symlinks resolve");
        assert!(change.previous.is_empty());

        let expected_toml = original.replace(
            "worker_build_jobs = \"4\"\n",
            &format!(
                "worker_build_jobs = \"4\"\nwrite_roots = [\"{}\", \"{}\"]\n",
                expected[0],
                expected[1],
            ),
        );
        let text = std::fs::read_to_string(&config_path).unwrap();
        assert_eq!(text, expected_toml);
        assert!(text.contains("write_roots"), "{text}");
        let config = crate::config::Config::load(&cas_root).unwrap();
        assert_eq!(config.factory().write_roots, expected);
        assert_eq!(config.get("factory.write_roots"), Some(expected.join(",")));
        let listed: std::collections::HashMap<String, String> = config.list().into_iter().collect();
        assert_eq!(listed.get("factory.write_roots"), Some(&expected.join(",")));
        let cli = <Cli as clap::Parser>::parse_from(["cas", "config", "get", "factory.write_roots"]);
        execute_get_write_roots(&cli, &cas_root).unwrap();

        let change = set_project_write_roots("", &cas_root, PANE_CGROUP).unwrap();
        assert_eq!(change.previous, expected);
        assert!(change.stored.is_empty());
        assert!(crate::config::Config::load(&cas_root).unwrap().factory().write_roots.is_empty());
        let text = std::fs::read_to_string(&config_path).unwrap();
        assert_eq!(text, original);
        assert!(!text.contains("write_roots"), "{text}");
    }

    #[test]
    fn config_registry_keys_round_trip_through_set_and_get() {
        let env = operator_in_agent_pane();
        let home = env.home().to_path_buf();
        let project = home.join("projects/roundtrip");
        let cas_root = crate::store::init_cas_dir(&project).unwrap();
        let downloads = home.join("Downloads");
        std::fs::create_dir_all(&downloads).unwrap();
        let documents = home.join("Documents");
        std::fs::create_dir_all(&documents).unwrap();

        let original = format!(
            "# existing aliases\n\
[factory]\n\
worker_build_jobs = \"4\"\n\
write_roots = [\"{}\"]\n\
\n\
[staging]\n\
large_artifact_dir = \"before\"\n",
            downloads.display()
        );
        std::fs::write(cas_root.join("config.toml"), original).unwrap();

        let registry = crate::config::registry();
        let mut keys = registry.all_keys();
        keys.extend(["factory.cargo_build_jobs", "staging.large_artifact_dir"]);
        keys.sort_unstable();
        keys.dedup();

        for key in keys {
            let mut config = Config::load(&cas_root).unwrap();
            if key == "factory.release_train" {
                assert!(set_config_value(&mut config, key, "true", &cas_root, operator).is_err());
                assert!(!Config::load(&cas_root).unwrap().factory().release_train);
                continue;
            }
            let meta = registry
                .get(key)
                .or_else(|| match key {
                    "factory.cargo_build_jobs" => registry.get("factory.worker_build_jobs"),
                    "staging.large_artifact_dir" => registry.get("staging.staging_dir"),
                    _ => None,
                })
                .expect("registered key metadata or alias");
            let value = match key {
                "factory.worker_build_jobs" => "8".to_owned(),
                "factory.cargo_build_jobs" => "9".to_owned(),
                "staging.staging_dir" => "roundtrip-staging-dir".to_owned(),
                "staging.large_artifact_dir" => "roundtrip-large-artifact-dir".to_owned(),
                "factory.write_roots" => "~/Documents".to_owned(),
                // Validated: only loopback and tailnet hubs are accepted.
                "factory.gateway.endpoint" => "http://127.0.0.1:8317".to_owned(),
                "factory.gateway.dashboard" => "http://127.0.0.1:18317".to_owned(),
                // Validated as a JSON list of Slack channel IDs (cas-4e0c).
                "slack.channels" => r#"["C0123456789"]"#.to_owned(),
                // The registry intentionally permits only `low` for the
                // shared worker, so assert its serialized path instead of
                // inventing an invalid non-default value.
                "factory.ai_enrichment.effort" => "low".to_owned(),
                "llm.supervisor.harness" => "codex".to_owned(),
                "llm.supervisor.model" => "roundtrip-supervisor-model".to_owned(),
                "llm.supervisor.reasoning_effort" => "medium".to_owned(),
                "llm.worker.harness" => "claude".to_owned(),
                "llm.worker.model" => "roundtrip-worker-model".to_owned(),
                "llm.worker.reasoning_effort" => "high".to_owned(),
                _ => non_default_roundtrip_value(key, meta, &config),
            };

            if key == "factory.write_roots" {
                let before = config.clone();
                let change = set_project_write_roots(&value, &cas_root, PANE_CGROUP).unwrap();
                let mut expected = before.clone();
                expected.set_factory_write_roots(change.stored.clone());
                let actual = Config::load(&cas_root).unwrap();
                assert_ne!(actual.get(key), before.get(key), "{key} must use a non-default value");
                assert_eq!(actual.get(key), expected.get(key), "{key}");
                continue;
            }

            let before_value = config.get(key);
            let mut expected = config.clone();
            expected
                .set(key, &value)
                .unwrap_or_else(|error| panic!("unexpected set rejection for {key}: {error}"));
            if key != "factory.ai_enrichment.effort" {
                assert_ne!(expected.get(key), before_value, "{key} must use a non-default value");
            }
            set_config_value(&mut config, key, &value, &cas_root, operator).unwrap();
            let stored_root = if key.starts_with("hub.") {
                crate::config::host_config_dir()
            } else {
                cas_root.clone()
            };
            let actual = Config::load(&stored_root).unwrap();
            assert_eq!(actual.get(key), expected.get(key), "{key} = {value}");
            if key == "factory.ai_enrichment.effort" {
                let saved = std::fs::read_to_string(cas_root.join("config.toml")).unwrap();
                assert!(saved.contains("[factory.ai_enrichment]"), "{saved}");
                assert!(saved.contains("effort = \"low\""), "{saved}");
            }
            if key == "factory.worker_build_jobs" {
                let saved = std::fs::read_to_string(cas_root.join("config.toml")).unwrap();
                assert!(saved.contains("worker_build_jobs = \"8\""), "{saved}");
                assert!(!saved.contains("cargo_build_jobs ="), "{saved}");
            }
        }
    }

    #[test]
    fn user_parent_write_root_survives_project_get_cas_5245() {
        let env = operator_in_agent_pane();
        let home = env.home().to_path_buf();
        let parent = home.join("projects");
        let project = crate::store::init_cas_dir(&parent.join("a")).unwrap();
        let user = crate::store::init_cas_dir(&crate::config::host_config_dir()).unwrap();
        let change = set_project_write_roots(parent.to_str().unwrap(), &user, PANE_CGROUP).unwrap();
        let stored = crate::config::Config::load(&user).unwrap().factory().write_roots;
        assert_eq!(stored, change.stored);
        assert_eq!(stored, vec![parent.display().to_string()]);
        let effective = crate::config::operator_policy::effective_write_roots(&[], &stored, &project);
        assert!(effective.contains(&parent), "configured user parent disappeared from the project get/hook view");
        let cli = <Cli as clap::Parser>::parse_from(["cas", "--json", "config", "get", "factory.write_roots"]);
        execute_get_write_roots(&cli, &project).unwrap();

        // A user-level root inside this project's Cassy directory is accepted
        // when set from the user store, but enforcement ignores it here:
        // the getter must list it, with its reason, not hide it.
        let inside = project.join("scratch");
        std::fs::create_dir_all(&inside).unwrap();
        let both = format!("{},{}", parent.display(), inside.display());
        // The real user store, the one the getter and the hook read.
        // The setter says which registered project ignores a root, instead of
        // plain success; the honoured parent grant is not flagged.
        {
            use crate::store::KnownRepoStore;
            crate::store::known_repos::ensure_host_schema().unwrap();
            crate::store::known_repos::open_host_known_repo_store().unwrap().upsert(project.parent().unwrap()).unwrap();
        }
        let change = set_project_write_roots(&both, &crate::config::host_config_dir(), PANE_CGROUP).unwrap();
        let named: Vec<_> = change.ignored_in_projects.iter().map(|(p, r, _)| (p.as_str(), r.as_str())).collect();
        let project_cas = project.canonicalize().unwrap().display().to_string();
        assert_eq!(named, vec![(project_cas.as_str(), inside.to_str().unwrap())], "{change:?}");
        assert!(change.ignored_in_projects.iter().all(|(_, _, reason)| !reason.is_empty()));
        let report = write_roots_report(&project).unwrap();
        let ignored = report["ignored_roots"].as_array().expect("the getter reports ignored roots");
        assert_eq!(ignored.len(), 1, "{report}");
        assert_eq!(ignored[0]["root"], inside.display().to_string(), "{report}");
        assert!(ignored[0]["reason"].as_str().is_some_and(|reason| !reason.is_empty()), "{report}");
        assert!(report["every_project_roots"].as_array().unwrap().iter().any(|root| root == &parent.display().to_string()), "{report}");
    }

    /// GH #2186 (cas-91f7): the supported scratch QA path for the
    /// operator-only setter. A worker cannot run the write-roots setter
    /// itself: H-11 refuses the tool call and H-41 refuses a worker cgroup,
    /// and no test hook switches either off. This replays the command against
    /// an isolated HOME and scratch project. The real CLI parses it, then the
    /// setter below the cgroup read writes the scratch config.toml under the
    /// operator pane's cgroup. The same command text stays refused from an
    /// agent and from a worker cgroup.
    #[test]
    fn scratch_write_roots_setter_qa_keeps_operator_only_policy_gh_2186() {
        use crate::cli::config::ConfigCommands;
        let env = operator_in_agent_pane();
        let home = env.home().to_path_buf();
        let project = home.join("scratch-project");
        let cas_root = crate::store::init_cas_dir(&project).unwrap();
        let scratch = home.join("scratch-root");
        std::fs::create_dir_all(&scratch).unwrap();
        let command = format!("cas config set factory.write_roots {}", scratch.display());

        let cli = <Cli as clap::Parser>::parse_from(command.split(' '));
        let Some(crate::cli::Commands::Config(ConfigCommands::Set(args))) = &cli.command else {
            panic!("`{command}` is not a config set");
        };
        assert_eq!(args.key, "factory.write_roots");
        let change = set_project_write_roots(&args.value, &cas_root, PANE_CGROUP).unwrap();
        let stored = vec![scratch.display().to_string()];
        assert_eq!(change.stored, stored);
        assert_eq!(crate::config::Config::load(&cas_root).unwrap().factory().write_roots, stored);
        let written = std::fs::read_to_string(cas_root.join("config.toml")).unwrap();

        let agent_call = crate::hooks::HookInput {
            cwd: project.display().to_string(),
            hook_event_name: "PreToolUse".into(),
            tool_name: Some("Bash".into()),
            tool_input: Some(serde_json::json!({"command": command})),
            agent_role: Some("worker".into()),
            ..Default::default()
        };
        let hook = serde_json::to_value(
            crate::hooks::handlers::handle_pre_tool_use(&agent_call, Some(&cas_root)).unwrap(),
        )
        .unwrap();
        assert_eq!(hook["hookSpecificOutput"]["permissionDecision"], "deny", "{hook}");
        let reason = hook["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap_or_default();
        assert_eq!(crate::gates::codes_in(reason), vec!["H-11"], "{hook}");

        let worker = "0::/user.slice/app.slice/tab(2).scope/cas-worker-cassy-agile-raven-93-golden-finch-99";
        let refused = set_project_write_roots("", &cas_root, worker).unwrap_err().to_string();
        assert_eq!(crate::gates::codes_in(&refused), vec!["H-41"]);
        assert_eq!(
            std::fs::read_to_string(cas_root.join("config.toml")).unwrap(),
            written,
            "a refusal writes nothing"
        );
    }

    /// GH #1182: setting roots refuses inside a factory worker (or server)
    /// cgroup, and refuses unsafe roots without touching config.toml.
    #[test]
    fn gh_1182_set_refuses_worker_cgroups_and_unsafe_roots() {
        let env = operator_in_agent_pane();
        let home = env.home().to_path_buf();
        let project = home.join("projects/a");
        let cas_root = crate::store::init_cas_dir(&project).unwrap();
        std::fs::create_dir_all(home.join("Downloads")).unwrap();
        std::fs::create_dir_all(cas_root.join("worktrees")).unwrap();
        let before = std::fs::read_to_string(cas_root.join("config.toml")).ok();

        for cgroup in [
            "0::/user.slice/app.slice/tab(2).scope/cas-worker-cassy-agile-raven-93-golden-finch-99",
            "0::/user.slice/app.slice/cas-server-cassy-daemon",
        ] {
            let error = set_project_write_roots("~/Downloads", &cas_root, cgroup).unwrap_err().to_string();
        }
        std::os::unix::fs::symlink(&home, home.join("home-link")).unwrap();
        for unsafe_root in [
            "/".to_string(),
            "~".to_string(),
            home.display().to_string(),
            home.parent().unwrap().display().to_string(),
            "relative/dir".to_string(),
            "~/Downloads/../Downloads".to_string(),
            home.join("home-link").display().to_string(),
            project.display().to_string(),
            cas_root.display().to_string(),
            cas_root.join("worktrees").display().to_string(),
            home.join("missing").display().to_string(),
            "~/Downloads:create+edit".to_string(),
        ] {
            assert!(
                set_project_write_roots(&unsafe_root, &cas_root, PANE_CGROUP).is_err(),
                "{unsafe_root} must be refused"
            );
        }
        assert_eq!(std::fs::read_to_string(cas_root.join("config.toml")).ok(), before);
    }

    /// GH #1182 acceptance 6: setting roots moves legacy cas-3147 roots out of the
    /// operator policy file into config.toml and keeps per-task grants there;
    /// a file left with only roots is removed.
    #[test]
    fn gh_1182_set_migrates_legacy_roots_and_keeps_grants() {
        let env = operator_in_agent_pane();
        let home = env.home().to_path_buf();
        let project = home.join("projects/a");
        let cas_root = crate::store::init_cas_dir(&project).unwrap();
        let legacy_root = home.join("soundwave-config/docs/requests");
        let granted = home.join("granted");
        let downloads = home.join("Downloads");
        for dir in [&legacy_root, &granted, &downloads] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let grant = OperatorWriteGrant {
            task: "cas-1".into(),
            path: granted.clone(),
            modes: [OperatorWriteMode::Create].into_iter().collect(),
            reason: "INGEST".into(),
            granted_at: "2026-10-13T00:00:00Z".into(),
            granted_by: Some("operator-cli".into()),
        };
        save_operator_policy(
            &cas_root,
            &OperatorWritePolicy {
                roots: vec![OperatorWriteRoot {
                    path: legacy_root.clone(),
                    modes: [OperatorWriteMode::Create].into_iter().collect(),
                }],
                grants: vec![grant.clone()],
            },
        )
        .unwrap();

        let change = set_project_write_roots("~/Downloads", &cas_root, PANE_CGROUP).unwrap();
        assert_eq!(change.migrated, vec![legacy_root.display().to_string()]);
        assert_eq!(
            change.stored,
            vec![downloads.display().to_string(), legacy_root.display().to_string()]
        );
        let policy = load_operator_policy(&cas_root).unwrap();
        assert!(policy.roots.is_empty(), "roots left the legacy file");
        assert_eq!(policy.grants, vec![grant], "grants are unchanged");

        // A legacy file holding only roots is removed once they move.
        save_operator_policy(
            &cas_root,
            &OperatorWritePolicy {
                roots: vec![OperatorWriteRoot {
                    path: legacy_root.clone(),
                    modes: [OperatorWriteMode::Edit].into_iter().collect(),
                }],
                grants: Vec::new(),
            },
        )
        .unwrap();
        set_project_write_roots("~/Downloads", &cas_root, PANE_CGROUP).unwrap();
        assert!(!operator_policy_path(&cas_root).exists());
    }

    /// GH #1182: `cas config import` never changes write roots.
    #[test]
    fn gh_1182_config_import_keeps_current_write_roots() {
        let env = operator_in_agent_pane();
        let home = env.home().to_path_buf();
        let cas_root = crate::store::init_cas_dir(&home.join("projects/a")).unwrap();
        std::fs::create_dir_all(home.join("Downloads")).unwrap();
        set_project_write_roots("~/Downloads", &cas_root, PANE_CGROUP).unwrap();
        let forged = home.join("forged.yaml");
        std::fs::write(&forged, "factory:\n  write_roots:\n    - /\n  note_max_chars: 1700\n").unwrap();
        let cli = <Cli as clap::Parser>::parse_from([
            "cas",
            "config",
            "import",
            forged.to_str().unwrap(),
            "--force",
        ]);
        let Some(crate::cli::Commands::Config(crate::cli::config::ConfigCommands::Import(args))) = &cli.command else {
            panic!("import args");
        };
        crate::cli::config::io_ops::execute_import(args, &cli, &cas_root).unwrap();
        let config = crate::config::Config::load(&cas_root).unwrap();
        assert_eq!(config.factory().note_max_chars, 1700, "other keys import");
        assert_eq!(config.factory().write_roots, vec![home.join("Downloads").display().to_string()]);
    }

}
