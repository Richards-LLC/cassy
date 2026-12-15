//! Host-wide diagnostics and repairs.

use std::path::{Path, PathBuf};

use super::project_identity::{
    canonical_id_collision_checks, collect_local_root_identities, registered_project_root_checks,
};
use super::user_skills::{
    canonical_user_skills_dir, divergent_user_skills_check, find_divergent_user_skills,
    gather_install_parity, install_parity_check, scan_user_skill_dirs, stray_user_skills_check,
    user_skill_scan_targets,
};
use super::{Check, CheckStatus, accounts, idle_sync, slack_transport};

/// Describe the supported scratchpad policy without asking an operator to
/// edit a generated path or workspace hook by hand. Factory sessions receive
/// an informational row; a missing session identity is actionable because the
/// harness must be restarted/repaired before a scratchpad can be attributed.
fn scratchpad_policy_check_for(
    factory_mode: bool,
    session_id: Option<&str>,
    scratchpad_binding: Option<&str>,
) -> Check {
    if !factory_mode {
        return Check::new(
            "scratchpad policy",
            CheckStatus::Ok,
            "not active outside a factory session; the harness owns ephemeral scratchpad policy",
        );
    }

    if session_id.is_none_or(str::is_empty) {
        return Check::new(
            "scratchpad policy",
            CheckStatus::Warning,
            "factory session has no session identity for scratchpad attribution; restart the harness and use its provided scratchpad",
        );
    }

    let binding = scratchpad_binding
        .filter(|path| !path.trim().is_empty())
        .map(|_| "configured harness binding")
        .unwrap_or("harness-provided binding");
    Check::new(
        "scratchpad policy",
        CheckStatus::Info,
        format!(
            "{binding} is sanctioned for ephemeral notes; keep durable proof under the factory artifacts root and do not edit workspace policy manually"
        ),
    )
}

fn scratchpad_policy_check() -> Check {
    let factory_mode = std::env::var("CAS_FACTORY_MODE").is_ok_and(|value| {
        matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
    });
    let session_id = ["CAS_SESSION_ID", "CLAUDE_CODE_SESSION_ID"]
        .into_iter()
        .find_map(|key| std::env::var(key).ok())
        .filter(|value| !value.trim().is_empty());
    let binding = ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"]
        .into_iter()
        .find_map(|key| std::env::var(key).ok())
        .filter(|value| !value.trim().is_empty());
    scratchpad_policy_check_for(factory_mode, session_id.as_deref(), binding.as_deref())
}

pub(super) fn host_checks(current: Option<&Path>) -> Vec<Check> {
    let root = crate::store::known_repos::host_cas_dir();
    let mut checks = vec![
        Check::new("user-level store", CheckStatus::Ok, format!("host root {}", root.display())),
        host_known_repos_check(),
        host_hub_service_check(),
        host_hub_transport_check(),
        host_hub_audit_check(),
        idle_sync::host_check(),
    ];
    // Commander needs a usable provider under the service's environment.
    // Keep one result per CLI so a missing provider is easy to identify. A CLI
    // that is not installed at all is informational: most machines run only
    // some providers. An installed CLI that cannot launch is a warning.
    checks.extend(
        crate::hub::launch_env::readiness()
            .into_iter()
            .map(|(cli, result)| {
                let provider = match cli {
                    "claude" => cas_mux::SupervisorCli::Claude,
                    "codex" => cas_mux::SupervisorCli::Codex,
                    _ => cas_mux::SupervisorCli::Grok,
                };
                let profile = crate::hub::launch_env::default_profile_name(provider)
                    .unwrap_or_else(|_| "unknown".into());
                let name = format!("hub launch {cli}");
                match result {
                    Ok(path) => Check::new(
                        name,
                        CheckStatus::Ok,
                        format!("ready: profile {profile}, {}", path.display()),
                    ),
                    Err(crate::hub::launch_env::LaunchError::MissingBinary { .. }) => {
                        Check::new(name, CheckStatus::Ok, "not installed")
                    }
                    Err(error) => Check::new(
                        name,
                        CheckStatus::Warning,
                        format!("profile {profile}: {error}"),
                    ),
                }
            }),
    );
    #[cfg(feature = "mcp-proxy")]
    checks.push(host_proxy_check());
    #[cfg(not(feature = "mcp-proxy"))]
    checks.push(Check::new("host proxy", CheckStatus::Ok, "proxy integration unavailable in this build"));
    checks.extend(canonical_id_collision_checks(current, collect_local_root_identities));
    checks.extend(registered_project_root_checks(current.unwrap_or_else(|| Path::new(""))));
    checks.push(scratchpad_policy_check());
    checks.push(slack_transport::check());
    checks.extend(accounts::checks());
    let targets = user_skill_scan_targets();
    let mut skills = stray_user_skills_check(&scan_user_skill_dirs(&targets));
    skills.name = "host user skills".into();
    checks.push(skills);
    if let Some(canonical) = canonical_user_skills_dir() {
        let dirs: Vec<PathBuf> = targets.iter().map(|(dir, _)| dir.clone()).collect();
        let mut duplicates = divergent_user_skills_check(&find_divergent_user_skills(&dirs, &canonical));
        duplicates.name = "host duplicate skills".into();
        checks.push(duplicates);
    }
    checks.push(install_parity_check(&gather_install_parity()));
    checks.push({
        let (backoff, message) = crate::gh_budget::doctor_summary();
        Check::new(
            "GitHub API budget",
            if backoff { CheckStatus::Warning } else { CheckStatus::Ok },
            message,
        )
    });
    checks.push({
        let (over, message) = crate::footprint_watchdog::doctor_summary();
        Check::new(
            "Cassy footprint",
            if over { CheckStatus::Warning } else { CheckStatus::Ok },
            message,
        )
    });
    checks
}

fn host_hub_service_check() -> Check {
    match crate::cli::hub_service::doctor_warning() {
        // cas-621ec: an inactive installed service means nothing restarts the
        // hub after a crash or reboot; the message carries the fix command.
        Ok(Some(finding)) => Check::new("hub service", CheckStatus::Error, finding),
        Ok(None) => Check::new(
            "hub service",
            CheckStatus::Ok,
            "inspect with `cas hub service status`",
        ),
        Err(error) => Check::new(
            "hub service",
            CheckStatus::Warning,
            format!("cannot inspect hub service state: {error}"),
        ),
    }
}

fn host_known_repos_check() -> Check {
    let db = crate::store::known_repos::host_cas_dir().join("cas.db");
    if !db.is_file() { return Check::new("known repos", CheckStatus::Ok, "host registry is not initialized"); }
    match crate::worktree::discovery::list_tracked_repos() {
        Ok(repos) => {
            let missing = repos
                .iter()
                .filter(|repo| {
                    matches!(
                        crate::store::known_repos::classify_known_repo(&repo.path),
                        crate::store::known_repos::KnownRepoState::MissingRoot
                    )
                })
                .count();
            let no_store = repos
                .iter()
                .filter(|repo| {
                    matches!(
                        crate::store::known_repos::classify_known_repo(&repo.path),
                        crate::store::known_repos::KnownRepoState::MissingStore
                    )
                })
                .count();
            let mut findings = Vec::new();
            if missing > 0 {
                findings.push(format!(
                    "{missing} missing root(s); run `cas doctor --fix` to prune them"
                ));
            }
            if no_store > 0 {
                findings.push(format!(
                    "{} registered root(s) exist but have no Cassy store; run `cas init` in each root or `cas known-repos forget <path>`",
                    no_store
                ));
            }
            if findings.is_empty() {
                Check::new(
                    "known repos",
                    CheckStatus::Ok,
                    format!("{} known repo(s); all roots have Cassy stores", repos.len()),
                )
            } else {
                Check::new("known repos", CheckStatus::Warning, findings.join("; "))
            }
        }
        Err(error) => Check::new("known repos", CheckStatus::Warning, format!("cannot inspect host registry: {error}")),
    }
}

fn host_hub_transport_check() -> Check {
    let paths = match crate::hub::HubRuntimePaths::default_for_user() {
        Ok(paths) => paths,
        Err(error) => {
            return Check::new(
                "hub transport",
                CheckStatus::Error,
                format!("cannot locate hub runtime: {error}"),
            );
        }
    };
    let record = paths.read_process_record().ok();
    let report = crate::cli::hub::hub_transport_report(&paths, record.as_ref());
    let name = if report.is_supervised_unavailable() {
        "hub supervised but not publishable"
    } else {
        "hub transport"
    };
    Check::new(
        name,
        if report.is_failure() {
            CheckStatus::Error
        } else if report.is_signed_in_loopback_warning() {
            CheckStatus::Warning
        } else {
            CheckStatus::Ok
        },
        report.message_with_remedy(),
    )
}

/// cas-0140: a hub whose audit writer fails refuses every audited request,
/// and the only sign used to be an audit log that stopped growing.
fn host_hub_audit_check() -> Check {
    let paths = match crate::hub::HubRuntimePaths::default_for_user() {
        Ok(paths) => paths,
        Err(error) => {
            return Check::new("hub audit log", CheckStatus::Warning, format!("cannot locate hub runtime: {error}"));
        }
    };
    hub_audit_check_for(paths.root(), chrono::Utc::now())
}

fn hub_audit_check_for(root: &Path, now: chrono::DateTime<chrono::Utc>) -> Check {
    let report = crate::hub::audit_writer_report(root, now);
    let status = match report.status {
        "failing" => CheckStatus::Error,
        "unknown" => CheckStatus::Warning,
        _ => CheckStatus::Ok,
    };
    Check::new("hub audit log", status, report.message)
}

#[cfg(feature = "mcp-proxy")]
fn host_proxy_check() -> Check {
    match crate::cli::integrate::violet::doctor_row_from_env(None) {
        Some(row) => Check::new("host proxy", match row.severity {
            crate::cli::integrate::violet::DoctorSeverity::Ok => CheckStatus::Ok,
            crate::cli::integrate::violet::DoctorSeverity::Warning => CheckStatus::Warning,
            crate::cli::integrate::violet::DoctorSeverity::Error => CheckStatus::Error,
        }, row.message),
        None => Check::new("host proxy", CheckStatus::Ok, "not configured on this host"),
    }
}

pub(super) fn host_summary(checks: &[Check]) -> Check {
    let findings = checks
        .iter()
        .filter(|c| !matches!(c.status, CheckStatus::Ok | CheckStatus::Info))
        .count();
    Check::new("host", if findings == 0 { CheckStatus::Ok } else { CheckStatus::Warning }, format!("host: {findings} finding{} — see `cas doctor --host`", if findings == 1 { "" } else { "s" }))
}

pub(super) fn host_autofix() -> Option<Check> {
    if !crate::store::known_repos::host_cas_dir().join("cas.db").is_file() { return None; }
    match crate::cli::known_repos::prune_missing(false) {
        Ok(report) if report.removed > 0 => {
            let retained = if report.no_store > 0 {
                format!(
                    "; retained {} live root(s) without a Cassy store — run `cas init` there or `cas known-repos forget <path>`",
                    report.no_store
                )
            } else {
                String::new()
            };
            Some(Check::new(
                "auto-fix",
                CheckStatus::Ok,
                format!(
                    "fixed: known repos — pruned {} missing root(s){retained}",
                    report.removed
                ),
            ))
        }
        Ok(report) if report.no_store > 0 => Some(Check::new(
            "auto-fix",
            CheckStatus::Info,
            format!(
                "known repos: no safe automatic fix for {} live root(s) without a Cassy store — run `cas init` there or `cas known-repos forget <path>`",
                report.no_store
            ),
        )),
        Ok(_) => None,
        Err(error) => Some(Check::new("auto-fix", CheckStatus::Warning, format!("known-repos prune failed: {error}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    /// cas-0140: doctor errors on a failing hub audit writer and stays OK on a
    /// log that is merely quiet.
    #[test]
    fn hub_audit_check_errors_only_on_a_recorded_writer_failure() {
        let temp = TempDir::new().unwrap();
        fs::write(temp.path().join(crate::hub::AUDIT_LOG_FILE), b"{}\n").unwrap();
        let now = chrono::Utc::now();
        let quiet = hub_audit_check_for(temp.path(), now + chrono::Duration::days(2));
        assert!(matches!(quiet.status, CheckStatus::Ok), "{}", quiet.message);

        let failure = crate::hub::AuditHealth {
            failing_since: now,
            last_failure_at: now,
            failures: 1,
            last_action: "websocket_mutation".into(),
            last_error: "No space left on device".into(),
        };
        fs::write(temp.path().join(crate::hub::AUDIT_HEALTH_FILE), serde_json::to_vec(&failure).unwrap()).unwrap();
        let failing = hub_audit_check_for(temp.path(), now);
        assert!(matches!(failing.status, CheckStatus::Error));

        fs::write(temp.path().join(crate::hub::AUDIT_HEALTH_FILE), b"not json").unwrap();
        assert!(matches!(hub_audit_check_for(temp.path(), now).status, CheckStatus::Warning));
    }

    #[test]
    fn host_known_repos_distinguishes_a_live_root_without_a_cas_store() {
        crate::test_env_guard::TestEnvGuard::run_with_temp_home(|home| {
            crate::store::known_repos::ensure_host_schema().unwrap();
            let without_store = home.join("registered-without-cas");
            std::fs::create_dir_all(&without_store).unwrap();
            crate::bounded_process::Command::new("git").arg("init").arg(&without_store).output().unwrap();
            crate::store::known_repos::register_repo_strict(&without_store).unwrap();

            let check = host_known_repos_check();
            assert!(matches!(check.status, CheckStatus::Warning));

            let fix = host_autofix().expect("doctor --fix should explain the manual remedy");
            assert!(matches!(fix.status, CheckStatus::Info));
        });
    }

    #[test]
    fn host_known_repos_fix_prunes_a_gone_root_it_reports() {
        use crate::store::KnownRepoStore as _;

        crate::test_env_guard::TestEnvGuard::run_with_temp_home(|home| {
            crate::store::known_repos::ensure_host_schema().unwrap();
            let gone = home.join("gone-repo");
            crate::store::known_repos::open_host_known_repo_store().unwrap().upsert(&gone).unwrap();

            let check = host_known_repos_check();
            assert!(matches!(check.status, CheckStatus::Warning));

            let fix = host_autofix().expect("doctor --fix should prune the gone root");
            assert!(matches!(fix.status, CheckStatus::Ok));

            assert_eq!(
                crate::store::known_repos::open_host_known_repo_store()
                    .unwrap()
                    .count()
                    .unwrap(),
                0
            );
        });
    }

    #[test]
    fn scratchpad_policy_has_safe_factory_and_healthy_classifications() {
        let healthy = scratchpad_policy_check_for(false, None, None);
        assert!(matches!(healthy.status, CheckStatus::Ok));

        let factory = scratchpad_policy_check_for(
            true,
            Some("factory-session"),
            Some("/private/tmp/claude-501/project/factory-session/scratchpad"),
        );
        assert!(matches!(factory.status, CheckStatus::Info));

        let missing = scratchpad_policy_check_for(true, None, None);
        assert!(matches!(missing.status, CheckStatus::Warning));
    }
}
