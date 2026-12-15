//! `cas accounts`: one shared base folder for every Claude and Codex account
//! (cas-e1f4). The engine is [`crate::accounts`].
use std::path::Path;

use anyhow::Result;
use clap::{Args, Subcommand, ValueEnum};

use crate::account_registry::{Account, AccountWorkflowHooks, DaemonSession, LoginState, QuotaReading};
use crate::accounts::{self, Provider};
use crate::backlog_hygiene::TaskWorkflowHooks;
use crate::cli::Cli;
use crate::deterministic_red::{CiWorkflowHooks, CompletedRun, FailedLogSource, ShellGitPush, WatchedRun};
use crate::hooks::handlers::handlers_events;
use crate::mcp::socket::{self, DaemonEvent, DaemonResponse};
use crate::mcp::tools::core::task::{self, lifecycle::close_ops, repo_context};
use crate::ops::workflow_host::Host;
use crate::ui::factory::daemon::runtime::ci_watch;

impl AccountWorkflowHooks for Host {
    fn validate_new_profile_name(&self, name: &str, main_name: &str) -> Result<(), String> {
        super::account_picker::validate_new_profile_name(name, main_name)
    }

    fn take_typeahead_line(&self) -> Option<String> {
        super::account_picker::take_typeahead_line()
    }

    fn read_answer(&self, mut input: &mut dyn std::io::BufRead, terminal: bool) -> std::io::Result<Option<String>> {
        super::account_picker::read_answer(&mut input, terminal)
    }

    fn quota_on(&self, home: &Path) -> bool {
        crate::hub::quota_on(home)
    }

    fn shared_quota(&self, home: &Path) -> Box<dyn QuotaReading + Send> {
        Box::new(crate::hub::shared_quota(home))
    }

    fn probe_login_state(&self, account: &Account) -> LoginState {
        match account.provider {
            Provider::Claude => super::claude::probe_login_state(&account.name, &account.folder),
            Provider::Codex => super::codex::probe_login_state(&account.name, &account.folder),
        }
    }

    fn session_for_pid(&self, root: &Path, cc_pid: u32) -> std::io::Result<DaemonSession> {
        Ok(match socket::send_event(root, &DaemonEvent::GetSession { cc_pid })? {
            DaemonResponse::Session { session_id } => DaemonSession::Session { session_id },
            DaemonResponse::NoSession => DaemonSession::NoSession,
            other => DaemonSession::Other(format!("{other:?}")),
        })
    }
}

/// The gateway's quota read, applied through the account registry.
impl QuotaReading for crate::hub::SharedQuota {
    fn apply(&self, accounts: &mut [Account]) {
        crate::hub::SharedQuota::apply(self, accounts)
    }
}

impl TaskWorkflowHooks for Host {
    fn message_references_task(&self, message: &str, task_id: &str) -> bool {
        close_ops::message_references_task(message, task_id)
    }

    fn resolve_default_branch(&self, repo: &Path) -> Result<String, String> {
        repo_context::resolve_default_branch(repo)
    }

    fn integration_branch(&self, root: &Path) -> Option<String> {
        repo_context::integration_branch(root).map(|(_, branch)| branch)
    }

    fn freshest_target_ref(&self, repo: &Path, target: &str) -> String {
        close_ops::freshest_target_ref(repo, target)
    }

    fn supervisor_decisions(&self, root: &Path, task_id: &str) -> Vec<String> {
        task::supervisor_decisions(root, task_id)
    }

    fn notes_await_decision(&self, notes: &str) -> bool {
        crate::ui::factory::notes_await_decision(notes)
    }

    fn recorded_branches(&self, text: &str) -> Option<(String, Vec<(String, String)>)> {
        super::integrate::neon::recorded_branches(text)
    }
}

impl CiWorkflowHooks for Host {
    fn log_text(&self, line: &str) -> String {
        ci_watch::log_text(line)
    }

    fn failing_tests(&self, log: &str) -> Vec<String> {
        ci_watch::failing_tests(log).collect()
    }

    fn shell_command_invocations(&self, command: &str) -> Vec<(String, Vec<String>)> {
        handlers_events::shell_command_invocations(command)
    }

    fn shell_git_pushes(&self, command: &str, cwd: &Path) -> Option<Vec<ShellGitPush>> {
        let pushes = handlers_events::shell_git_pushes(command, cwd)?;
        Some(
            pushes
                .into_iter()
                .map(|push| ShellGitPush {
                    directories: push.directories,
                    assignments: push.assignments,
                    options: push.options,
                    args: push.args,
                })
                .collect(),
        )
    }
}

/// The watcher's runs, as the deterministic-red check reads them.
impl WatchedRun for ci_watch::CiRun {
    fn completed_run(&self) -> CompletedRun {
        CompletedRun {
            id: self.id,
            run_attempt: self.run_attempt,
            name: self.name.clone(),
            head_branch: self.head_branch.clone(),
            head_sha: self.head_sha.clone(),
            html_url: self.html_url.clone(),
            conclusion: self.conclusion.clone(),
        }
    }
}

/// The watcher's `gh` transport, for a red run's failed log.
impl FailedLogSource for ci_watch::GhCiTransport {
    fn failed_run_log(&self, run_id: u64) -> Result<Option<String>, String> {
        ci_watch::CiTransport::failed_log(self, run_id).map_err(|error| error.to_string())
    }
}

const MACOS_SHELL_NOTE: &str = "macOS: idle /bin/zsh, /bin/bash and /bin/sh shells can hide account selectors.
Close shells that export CLAUDE_CONFIG_DIR, CLAUDE_SECURESTORAGE_CONFIG_DIR
or CODEX_HOME before renaming or removing this account.
Readable process environments and registered agents are still checked.";

#[derive(Args, Debug, Clone)]
pub struct AccountsArgs {
    #[command(subcommand)]
    pub command: AccountsCommand,
}

#[derive(Subcommand, Debug, Clone)]
pub enum AccountsCommand {
    /// List Claude, Codex and Antigravity subscriptions, usage, resets and login findings
    List,
    /// Permanently delete a named account (shared base items stay intact)
    #[command(after_help = MACOS_SHELL_NOTE)]
    Remove {
        /// Folder alias or email; use claude:<name> or codex:<name> if ambiguous
        account: String,
        /// Skip the default-no confirmation
        #[arg(long)]
        yes: bool,
    },
    /// Move a named account to a new folder alias
    #[command(after_help = MACOS_SHELL_NOTE)]
    Rename { account: String, new_name: String },
    /// Keep a login but exclude it from automatic account selection
    Disable { account: String },
    /// Allow automatic selection of an account again
    Enable { account: String },
    /// Link every account's shared items (commands, skills, settings, project
    /// memory, ...) to one base folder; logins stay per account. Retires
    /// unused legacy folders; macOS Claude logins keep their authentication
    /// scope. Everything replaced is backed up first, with a restore script.
    Link {
        /// Print the plan without changing anything
        #[arg(long)]
        dry_run: bool,
        /// Which provider's accounts
        #[arg(long, value_enum, default_value_t = ProviderArg::All)]
        provider: ProviderArg,
    },
    /// List shared items in account folders that no longer link to the base
    Drift {
        #[arg(long, value_enum, default_value_t = ProviderArg::All)]
        provider: ProviderArg,
    },
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderArg {
    All,
    Claude,
    Codex,
}

impl ProviderArg {
    fn providers(self) -> Vec<Provider> {
        match self {
            Self::All => Provider::ALL.to_vec(),
            Self::Claude => vec![Provider::Claude],
            Self::Codex => vec![Provider::Codex],
        }
    }
}

pub fn execute(args: &AccountsArgs, cli: &Cli) -> Result<()> {
    let home = dirs::home_dir().ok_or_else(|| anyhow::anyhow!("no home directory"))?;
    match &args.command {
        AccountsCommand::Remove { account, yes } => {
            let target = crate::account_lifecycle::resolve(&home, account)?;
            crate::account_lifecycle::ensure_idle(&target, &home)?;
            if !yes {
                // Prompts go to stderr so --json still emits one document.
                use std::io::Write;
                eprintln!(
                    "Delete {} account {}?",
                    target.provider.name(),
                    target.email.as_deref().unwrap_or(&target.name)
                );
                eprintln!("Folder: {}", target.folder.display());
                for alias in crate::account_lifecycle::removal_aliases(&target, &home)? {
                    eprintln!("Alias removed too: {}", alias.display());
                }
                eprint!("Permanently remove this folder? [y/N] ");
                std::io::stderr().flush()?;
                let mut answer = String::new();
                std::io::stdin().read_line(&mut answer)?;
                if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
                    return mutation_receipt(cli.json, "cancelled", &target);
                }
            }
            crate::account_lifecycle::remove(&target, &home)?;
            mutation_receipt(cli.json, "removed", &target)
        }
        AccountsCommand::Rename { account, new_name } => {
            let mut target = crate::account_lifecycle::resolve(&home, account)?;
            crate::account_lifecycle::rename(&target, &home, new_name)?;
            target.name = new_name.clone();
            target.folder = home.join(format!("{}{new_name}", target.provider.prefix()));
            mutation_receipt(cli.json, "renamed", &target)
        }
        AccountsCommand::Disable { account } | AccountsCommand::Enable { account } => {
            let target = crate::account_lifecycle::resolve(&home, account)?;
            let disabled = matches!(args.command, AccountsCommand::Disable { .. });
            crate::account_lifecycle::set_disabled(&home, &target.folder, disabled)?;
            mutation_receipt(
                cli.json,
                if disabled { "disabled" } else { "enabled" },
                &target,
            )
        }
        AccountsCommand::List => {
            let accounts = crate::account_registry::collect(&home)?;
            let antigravity = super::limits::antigravity_usage();
            print!("{}", render_list(&accounts, &antigravity, cli.json, &home)?);
            Ok(())
        }
        AccountsCommand::Link { dry_run, provider } => {
            let plans = provider
                .providers()
                .into_iter()
                .map(|provider| accounts::plan(provider, &home))
                .collect::<Result<Vec<_>>>()?;
            if *dry_run {
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&plans)?);
                } else {
                    for plan in &plans {
                        print!("{}", accounts::render_plan(plan, &home));
                    }
                    println!("Dry run: nothing changed. Apply with `cas accounts link`.");
                }
                return Ok(());
            }
            let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
            let mut applied = Vec::new();
            for plan in &plans {
                if !cli.json {
                    print!("{}", accounts::render_plan(plan, &home));
                }
                if plan.is_empty() {
                    continue;
                }
                let done = accounts::apply(plan, &home, &stamp)?;
                if !cli.json {
                    print!(
                        "{}",
                        crate::cloud::presence::wrap_line(&format!(
                            "[OK] {}: {} file{} merged ({} conflict{} kept side by side), {} link{}, {} dir change{}",
                            plan.provider.name(),
                            done.merged,
                            if done.merged == 1 { "" } else { "s" },
                            done.conflicts,
                            if done.conflicts == 1 { "" } else { "s" },
                            done.linked,
                            if done.linked == 1 { "" } else { "s" },
                            done.dir_changes,
                            if done.dir_changes == 1 { "" } else { "s" },
                        ))
                    );
                    println!("  Backup: {}", done.backup.display());
                    println!("  Undo:   bash {}", done.restore.display());
                }
                applied.push(done);
            }
            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "plans": plans,
                        "applied": applied,
                    }))?
                );
            }
            Ok(())
        }
        AccountsCommand::Drift { provider } => {
            let mut found = Vec::new();
            for provider in provider.providers() {
                found.extend(accounts::drift(provider, &home)?);
            }
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&found)?);
            } else if !provider
                .providers()
                .iter()
                .any(|provider| provider.base_dir(&home).is_dir())
            {
                println!("[OK] accounts do not share a base folder yet");
                println!("Preview one: cas accounts link --dry-run");
            } else if found.is_empty() {
                println!("[OK] every account links its shared items to the base");
            } else {
                println!(
                    "[WARN] {} shared item{} not linked to the base",
                    found.len(),
                    if found.len() == 1 { "" } else { "s" }
                );
                for drift in &found {
                    println!("  ~/{}/{}", drift.account, drift.item);
                }
                println!("Fix: cas accounts link --dry-run, then cas accounts link");
            }
            Ok(())
        }
    }
}

/// Both the command and its contract test use this serialization/render path.
fn render_list(
    accounts: &[crate::account_registry::Account],
    antigravity: &super::limits::AccountUsage,
    json: bool,
    home: &std::path::Path,
) -> Result<String> {
    if json {
        return Ok(format!(
            "{}\n",
            serde_json::to_string_pretty(&serde_json::json!({
                "accounts": accounts,
                "antigravity": {
                    "state": super::limits::antigravity_state(antigravity),
                    "observed_at": antigravity.observed_at,
                    "windows": antigravity.windows,
                    "reason": antigravity.note,
                },
            }))?
        ));
    }
    let now = chrono::Utc::now();
    let flagged = accounts
        .iter()
        .filter(|a| {
            a.flags.duplicate_of.is_some()
                || a.flags.never_logged_in
                || a.flags.stale_login
                || a.flags.disabled
        })
        .count();
    let mut out = format!(
        "[{}] {} accounts, {} flagged\n",
        if flagged == 0 { "OK" } else { "WARN" },
        accounts.len(),
        flagged
    );
    for provider in Provider::ALL {
        if provider != Provider::Claude {
            out.push('\n');
        }
        out.push_str(&format!("{}\n", provider.name()));
        out.push_str(&format!("  {:<34} {:<12} {}\n", "ACCOUNT", "PLAN", "LOGIN"));
        for a in accounts.iter().filter(|a| a.provider == provider) {
            use crate::account_registry::LoginState;
            let login = match a.login_state {
                LoginState::LoggedIn => "logged in",
                LoginState::LoggedOut => "logged out",
                LoginState::NeverLoggedIn => "never logged in",
                LoginState::StaleLogin => "stale login",
                LoginState::Unknown => "login unknown",
            };
            out.push_str(&format!(
                "  {:<34} {:<12} {}\n",
                cell(&a.display_name, 34),
                cell(a.plan.as_deref().unwrap_or("unknown"), 12),
                login
            ));
            let folder = a
                .folder
                .strip_prefix(home)
                .map(|rest| format!("~/{}", rest.display()))
                .unwrap_or_else(|_| a.folder.display().to_string());
            out.push_str(&format!("    folder: {}\n", cell(&folder, 64)));
            for name in ["5h", "weekly"] {
                let w = a.windows.iter().find(|w| w.name == name);
                if w.and_then(|w| w.resets_at)
                    .is_some_and(|reset| reset <= now)
                {
                    out.push_str(&format!(
                        "    {name:>6}: reset, usage unknown until next session\n"
                    ));
                    continue;
                }
                let used = w
                    .and_then(|w| w.used_percent)
                    .map(|used| format!("{used:.0}%"));
                let reset = super::limits::format_reset(w.and_then(|w| w.resets_at), now);
                out.push_str(&format!(
                    "    {name:>6}: {:>13}  {reset}\n",
                    used.as_deref().unwrap_or("usage unknown")
                ));
            }
            // With the home gateway on, a login without its number says why.
            if let Some(why) = super::limits::gateway_reason(&a.usage_source) {
                out.push_str(&format!("    usage: {}\n", cell(&why, 100)));
            }
            if let Some(folder) = &a.flags.duplicate_of {
                out.push_str(&format!(
                    "    duplicate of: {}\n",
                    cell(
                        &folder.file_name().unwrap_or_default().to_string_lossy(),
                        60
                    )
                ));
            }
            if a.flags.disabled {
                out.push_str("    flag: disabled\n");
            }
            if a.flags.never_logged_in {
                out.push_str("    flag: never logged in\n");
            }
            if a.flags.stale_login {
                out.push_str("    flag: credential rejected\n");
            }
        }
        if !accounts.iter().any(|a| a.provider == provider) {
            out.push_str("  No accounts found.\n");
        }
    }
    out.push_str("\nAntigravity\n");
    for window in &antigravity.windows {
        out.push_str(&format!("  {}\n", cell(&super::limits::window_summary(window, now), 78)));
    }
    if antigravity.windows.is_empty() {
        let reason = antigravity.note.as_deref().unwrap_or("usage unknown; agy gave no reading");
        for line in crate::cloud::presence::wrap_line(&format!("{}: {reason}", super::limits::antigravity_state(antigravity))).lines() {
            out.push_str(&format!("  {line}\n"));
        }
    }
    out.push_str("\nFull values: cas accounts list --json\n");
    Ok(out)
}

// Keep terminal cells ASCII (also under LC_ALL=C), one line and bounded.
// JSON preserves the exact values, including non-ASCII account names.
fn cell(value: &str, width: usize) -> String {
    let value: String = value
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() || c == ' ' {
                c
            } else {
                '?'
            }
        })
        .collect();
    if value.len() <= width {
        value
    } else {
        format!("{}...", &value[..width.saturating_sub(3)])
    }
}

fn mutation_receipt(
    json: bool,
    action: &str,
    target: &crate::account_lifecycle::Target,
) -> Result<()> {
    if json {
        println!(
            "{}",
            serde_json::json!({"action": action, "provider": target.provider, "account": target.name, "folder": target.folder})
        );
    } else {
        println!(
            "[OK] {} {} account {}",
            action,
            target.provider.name(),
            cell(&target.name, 48)
        );
        if target.name.len() > 48 {
            println!("Full values: cas accounts list --json");
        }
    }
    Ok(())
}

#[cfg(test)]
mod reset_render_tests {
    use super::*;
    use crate::account_registry::UsageWindow;
    use crate::cli::limits::AccountUsage;

    fn antigravity(windows: Vec<UsageWindow>, rejected: bool, note: Option<&str>) -> AccountUsage {
        AccountUsage { observed_at: None, plan: None, windows, rejected, authenticated: false, note: note.map(str::to_owned) }
    }

    #[test]
    fn account_list_shows_both_resets_and_keeps_json_instants() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let reset: chrono::DateTime<chrono::Utc> = "2099-01-02T14:00:00Z".parse().unwrap();
        let mut rows = Vec::new();
        for provider in accounts::Provider::ALL {
            let mut row = crate::account_selection::tests::row(provider, "short", 6, 20., 10.);
            for window in &mut row.windows { window.resets_at = Some(reset); }
            if provider == accounts::Provider::Claude { row.windows.push(crate::account_registry::UsageWindow { name: "extra usage".into(), used_percent: None, resets_at: None }); }
            rows.push(row);
        }
        let agy = antigravity(vec![
            UsageWindow { name: "Gemini models 5h".into(), used_percent: Some(25.), resets_at: Some(reset) },
            UsageWindow { name: "Claude and GPT models weekly".into(), used_percent: Some(10.), resets_at: None },
        ], false, None);
        let home = std::path::Path::new("/fixture");
        let text = render_list(&rows, &agy, false, home).unwrap();
        assert_eq!(text.matches("(in ").count(), 5, "{text}");
        assert!(text.contains("\nAntigravity\n  Gemini models 5h 25%, resets "), "{text}");
        assert!(text.contains("\n  Claude and GPT models weekly 10%, reset time unknown\n"), "{text}");
        assert!(!text.contains("extra usage"), "{text}");
        assert!(text.lines().all(|line| line.len() <= 80), "{text}");
        let json: serde_json::Value = serde_json::from_str(&render_list(&rows, &agy, true, home).unwrap()).unwrap();
        for row in json["accounts"].as_array().unwrap() {
            for window in row["windows"].as_array().unwrap().iter().filter(|w| w["name"] != "extra usage") {
                let instant=window["resets_at"].as_str().unwrap().parse::<chrono::DateTime<chrono::Utc>>().unwrap();
                assert_eq!(instant, reset);
            }
        }
        assert_eq!(json["antigravity"]["state"], "active");
        assert_eq!(json["antigravity"]["windows"][0]["resets_at"].as_str().unwrap().parse::<chrono::DateTime<chrono::Utc>>().unwrap(), reset);
        assert!(json["antigravity"]["windows"][1]["resets_at"].is_null());

        let signed_out = antigravity(Vec::new(), true, Some("Sign in to Antigravity with a subscription."));
        let text = render_list(&rows, &signed_out, false, home).unwrap();
        assert!(text.contains("\nAntigravity\n  auth-needed: Sign in to Antigravity with a subscription.\n"), "{text}");
        let json: serde_json::Value = serde_json::from_str(&render_list(&rows, &signed_out, true, home).unwrap()).unwrap();
        assert_eq!((json["antigravity"]["state"].as_str(), json["antigravity"]["reason"].as_str()), (Some("auth-needed"), Some("Sign in to Antigravity with a subscription.")));
        assert!(json["antigravity"]["windows"].as_array().unwrap().is_empty());
    }
}

/// `crate::accounts::FinalRootCleanupHooks` as its callers in this crate name
/// it: an associated launch environment resolved through a static call on
/// the workflow `Application`. It forwards to the workflow host.
pub trait FinalRootCleanupHooks {
    type LaunchEnvironment;

    fn launch_environment(
        cli: cas_mux::SupervisorCli,
        profile: &str,
        root: &Path,
    ) -> std::result::Result<Self::LaunchEnvironment, String>;
}

impl FinalRootCleanupHooks for cas_workflow::host::Application {
    type LaunchEnvironment = accounts::LaunchEnvironment;

    fn launch_environment(
        cli: cas_mux::SupervisorCli,
        profile: &str,
        root: &Path,
    ) -> std::result::Result<Self::LaunchEnvironment, String> {
        cas_workflow::accounts::FinalRootCleanupHooks::launch_environment(
            &Host, cli, profile, root,
        )
    }
}
