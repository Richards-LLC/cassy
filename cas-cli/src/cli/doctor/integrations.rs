//! Project integrations and Violet diagnostics.

use std::path::Path;

use super::{Check, CheckStatus};

pub(super) fn violet_channel_check(cas_root: &Path) -> Option<Check> {
    violet_channel_check_at(
        cas_root,
        &crate::cli::violet_cmd::channels::ChannelsArgs {
            url: cas_types::violet_compatibility::violet_hub_url().into(),
            registration_id: None,
        },
    )
}

fn violet_channel_check_at(
    cas_root: &Path,
    args: &crate::cli::violet_cmd::channels::ChannelsArgs,
) -> Option<Check> {
    let config = crate::config::Config::load(cas_root).ok()?;
    if config.slack.unwrap_or_default().channels.is_empty() {
        return None;
    }
    Some(
        match crate::cli::violet_cmd::channels::inspect_configured(cas_root, args) {
            Ok(report) => Check::new(
                "violet channels",
                if report.ok {
                    CheckStatus::Ok
                } else {
                    CheckStatus::Warning
                },
                report.configured_summary(),
            ),
            Err(error) => Check::new(
                "violet channels",
                CheckStatus::Warning,
                format!(
                    "configured channels unchecked: {}. Run `cas violet channels`",
                    error.message
                ),
            ),
        },
    )
}

/// cas-a897: the push-wake watch book, when push-wake ever ran in this project.
pub(super) fn violet_wake_check(cas_root: &Path, now: chrono::DateTime<chrono::Utc>) -> Option<Check> {
    use crate::ui::factory::daemon::runtime::violet_activity::{WatchHealth, watch_status};
    let (health, message) = watch_status(cas_root, now)?.doctor(now);
    Some(Check::new(
        "violet wake",
        match health {
            WatchHealth::Ok => CheckStatus::Ok,
            WatchHealth::Warning => CheckStatus::Warning,
        },
        message,
    ))
}

/// cas-6ace: the managed Violet reader's last claim receipts, once it wrote one.
pub(super) fn violet_claim_check(cas_root: &Path, now: chrono::DateTime<chrono::Utc>) -> Option<Check> {
    let (healthy, message) =
        crate::ui::factory::daemon::runtime::violet_reader::claim_receipts_summary(cas_root, now)?;
    Some(Check::new(
        "violet claims",
        if healthy { CheckStatus::Ok } else { CheckStatus::Warning },
        message,
    ))
}

/// cas-ef94 (GH #1267): each running factory daemon's own consumer receipt.
/// An old daemon writes none and is reported unknown, never inferred from the
/// CLI on PATH. Local evidence only: no Cloud consumer exemption.
pub(super) fn violet_consumer_check(cas_root: &Path) -> Option<Check> {
    use crate::ui::factory::daemon::runtime::violet_consumer::{ConsumerState, project_statuses};
    let statuses = project_statuses(cas_root);
    if statuses.is_empty() {
        return None;
    }
    let unknown = statuses.iter().any(|status| status.state == ConsumerState::Unknown);
    let message = statuses
        .iter()
        .map(|status| format!("{}: {}", status.factory_session, status.rows().join(" · ")))
        .collect::<Vec<_>>()
        .join("; ");
    Some(Check::new(
        "violet consumers",
        if unknown { CheckStatus::Warning } else { CheckStatus::Ok },
        message,
    ))
}

/// Helper around `cli::integrate::doctor::collect_reports` +
/// `render_for_doctor`. Lifted out so it can be tested with a synthetic
/// repo root that doesn't need a `.cas` parent.
pub(super) fn integration_checks(project_root: &Path) -> Vec<crate::cli::integrate::doctor::DoctorRow> {
    let reports = crate::cli::integrate::doctor::collect_reports(project_root);
    crate::cli::integrate::doctor::render_for_doctor(&reports)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    use super::super::CheckGroup;

    #[test]
    fn violet_wake_check_prefers_v2_and_preserves_legacy_cas_639c() {
        use crate::ui::factory::daemon::runtime::violet_activity::WatchBook;
        let dir = tempfile::tempdir().unwrap();
        let now = chrono::Utc::now();
        let native = WatchBook::path(dir.path());
        let legacy = native.with_file_name("watches.json");
        std::fs::create_dir_all(native.parent().unwrap()).unwrap();
        let claim = (now - chrono::Duration::seconds(30)).to_rfc3339();
        let legacy_bytes = format!(
            r#"{{"watches": [], "relay": {{"last_claim_at": "{claim}", "consecutive_errors": 4, "last_error": "claim: HTTP 503"}}}}"#
        );
        std::fs::write(&legacy, &legacy_bytes).unwrap();
        let check = violet_wake_check(dir.path(), now)
            .expect("pre-migration legacy health remains visible");
        assert!(
            matches!(check.status, CheckStatus::Warning),
            "{}",
            check.message
        );
        assert!(check.message.contains("503"), "{}", check.message);
        assert!(!native.exists(), "a doctor read must not migrate state");
        assert_eq!(std::fs::read(&legacy).unwrap(), legacy_bytes.as_bytes());

        let native_bytes = format!(
            r#"{{"format_version":2,"watches": [], "relay": {{"last_claim_at": "{claim}", "last_ok_at": "{claim}"}}}}"#
        );
        std::fs::write(&native, &native_bytes).unwrap();
        let check = violet_wake_check(dir.path(), now).unwrap();
        assert!(matches!(check.status, CheckStatus::Ok), "{}", check.message);

        assert_eq!(std::fs::read(&native).unwrap(), native_bytes.as_bytes());
        assert_eq!(std::fs::read(&legacy).unwrap(), legacy_bytes.as_bytes());

        for invalid in [
            br#"{"format_version":999,"watches":[]}"#.as_slice(),
            b"{truncated".as_slice(),
        ] {
            std::fs::write(&native, invalid).unwrap();
            assert!(
                violet_wake_check(dir.path(), now).is_none(),
                "present unsupported/corrupt v2 must never revive stale legacy health"
            );
            assert_eq!(std::fs::read(&native).unwrap(), invalid);
            assert_eq!(std::fs::read(&legacy).unwrap(), legacy_bytes.as_bytes());
        }
    }

    #[test]
fn violet_channel_check_is_bounded_and_read_only_cas_cf25() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let ids: Vec<_> = (0..18).map(|n| format!("C{n:02}CONFIG")).collect();
    std::fs::write(
        dir.path().join("config.toml"),
        format!(
            "[project]\ncanonical_id = 'qa.invalid/channels'\n[slack]\nchannels = {}\n",
            serde_json::to_string(&ids).unwrap()
        ),
    )
    .unwrap();
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", server.server_addr());
    crate::cloud::CloudConfig {
        endpoint: endpoint.clone(),
        token: Some("ordinary-fixture-user".into()),
        team_id: Some("qa-team".into()),
        ..Default::default()
    }
    .save_to_cas_dir(dir.path())
    .unwrap();
    let remote = std::thread::spawn(move || {
        let mut paths = Vec::new();
        for index in 0..17 {
            let request = server
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap()
                .expect("configured-channel GET");
            assert_eq!(request.method(), &tiny_http::Method::Get);
            paths.push(request.url().to_owned());
            let body = if index == 0 {
                json!({"channels": [{"channel_id":"C00CONFIG", "project_id":"qa.invalid/channels"}]})
            } else if index == 1 {
                json!({"schema":"cassy.binding-reconciliation/v1", "code":"completed",
                        "binding":{"id":"aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa", "provider":"slack",
                            "team_id":"qa-team", "workspace_id":"T0QA", "channel_id":"C00CONFIG",
                            "project_id":"qa.invalid/channels", "mode":"managed", "verified":false,
                            "fence_generation":0, "activated_at":null, "legacy_fenced_at":null},
                        "strict_activation":"not_requested"})
            } else {
                json!({"schema":"cassy.binding-reconciliation/v1", "code":"completed", "binding":null, "strict_activation":null})
            };
            request
                .respond(
                    tiny_http::Response::from_string(body.to_string()).with_header(
                        tiny_http::Header::from_bytes("Cache-Control", "no-store").unwrap(),
                    ),
                )
                .unwrap();
        }
        assert!(server.try_recv().unwrap().is_none());
        paths
    });
    let check = violet_channel_check_at(
        dir.path(),
        &crate::cli::violet_cmd::channels::ChannelsArgs {
            url: endpoint,
            registration_id: None,
        },
    )
    .unwrap();
    let paths = remote.join().unwrap();
    assert!(matches!(check.status, CheckStatus::Warning));
    assert!(
        check.message.contains("cloud_unverified"),
        "{}",
        check.message
    );
    assert!(
        check.message.contains("cloud_unmapped"),
        "{}",
        check.message
    );

    assert_eq!(
        paths.len(),
        17,
        "one discovery GET plus at most 16 authority GETs"
    );
    assert!(
        paths
            .iter()
            .all(|path| !path.contains("activation") && !path.contains("registration"))
    );
    let evidence: serde_json::Value = serde_json::from_slice(
        &std::fs::read(dir.path().join("violet-channel-check.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(evidence["channels"].as_array().unwrap().len(), 16);
}

    #[test]
    fn violet_wake_check_reads_the_watch_book_cas_a897() {
        let dir = tempfile::tempdir().unwrap();
        let now = chrono::Utc::now();
        assert!(
            violet_wake_check(dir.path(), now).is_none(),
            "no book, no row"
        );

        let book =
            crate::ui::factory::daemon::runtime::violet_activity::WatchBook::path(dir.path());
        std::fs::create_dir_all(book.parent().unwrap()).unwrap();
        let claim = (now - chrono::Duration::seconds(30)).to_rfc3339();
        std::fs::write(
            &book,
            format!(r#"{{"format_version":2,"watches": [], "relay": {{"last_claim_at": "{claim}", "last_ok_at": "{claim}"}}}}"#),
        )
        .unwrap();
        let check = violet_wake_check(dir.path(), now).unwrap();
        assert_eq!(check.name, "violet wake");
        assert!(matches!(check.status, CheckStatus::Ok), "{}", check.message);

        assert!(matches!(check.group(), CheckGroup::Integrations));

        std::fs::write(
            &book,
            format!(
                r#"{{"format_version":2,"watches": [], "relay": {{"last_claim_at": "{claim}", "consecutive_errors": 4, "last_error": "claim: HTTP 503"}}}}"#
            ),
        )
        .unwrap();
        let check = violet_wake_check(dir.path(), now).unwrap();
        assert!(
            matches!(check.status, CheckStatus::Warning),
            "{}",
            check.message
        );
        assert!(check.message.contains("503"), "{}", check.message);
    }

    /// `cas-3efe`: doctor's integrations check on a project with no SKILL.md
    /// files anywhere collapses to a single Ok row stating "no integrations
    /// configured". This is the green-field new-repo case — doctor must not
    /// nag about missing platform configs.
    #[test]
    fn integration_checks_no_integrations_configured_emits_single_ok_row() {
        let repo = TempDir::new().unwrap();
        let rows = integration_checks(repo.path());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "integrations");
        assert!(matches!(
            rows[0].severity,
            crate::cli::integrate::doctor::DoctorSeverity::Ok
        ));
    }

    /// `cas-8fad`: the machine-scoped Violet row must land in the
    /// Integrations group (not the Store catch-all) and its "Run `cas integrate
    /// violet`" guidance must split into doctor's remediation column
    /// rather than staying buried in the diagnostic text.
    #[test]
    fn violet_row_groups_under_integrations_and_exposes_its_remedy() {
        let check = Check::new(
            "violet",
            CheckStatus::Warning,
            "not registered on this machine (/tmp/config.toml has no violet server). \
             Run `cas integrate violet`",
        );
        assert_eq!(check.group(), CheckGroup::Integrations);
        let (message, remediation) = check.parts();
        assert!(
            message.contains("not registered on this machine"),
            "{message}"
        );
        let _ = remediation.as_deref().unwrap();
    }

    /// `cas-3efe`: a github SKILL.md with a recorded OWNER/REPO that doesn't
    /// match any local `git remote -v` (no remotes at all in the tempdir)
    /// produces a github "stale" row at Warning severity, with a hint to
    /// run `cas integrate github refresh`.
    #[test]
    fn integration_checks_github_stale_when_recorded_repo_missing_locally() {
        let repo = TempDir::new().unwrap();
        let github_skill = repo.path().join(".claude/skills/github-repo/SKILL.md");
        fs::create_dir_all(github_skill.parent().unwrap()).unwrap();
        fs::write(
            &github_skill,
            "---\nname: github-repo\n---\n\n## Identity\n\
             <!-- keep github-repo -->\n\
             | **Full name** | `someone/some-repo` |\n\
             <!-- /keep github-repo -->\n",
        )
        .unwrap();

        let rows = integration_checks(repo.path());
        // Stale platform's row should be present and at Warning severity.
        let github_row = rows
            .iter()
            .find(|r| r.name.contains("github"))
            .expect("github row");
        assert!(matches!(
            github_row.severity,
            crate::cli::integrate::doctor::DoctorSeverity::Warning
        ));
    }

    /// `cas-3efe`: recorded Neon IDs without an MCP server produce a Warning
    /// and "MCP not configured", rather than hard-failing doctor.
    #[test]
    fn integration_checks_neon_mcp_unreachable_is_skipped_not_error() {
        // cas-eba9: the live client merges project and user MCP config. Keep
        // both scopes private so this unavailable-server fixture cannot spawn
        // installed Neon/Playwright children that retain nextest's stderr.
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        env.set("XDG_CONFIG_HOME", env.home().join(".config"));
        #[cfg(feature = "mcp-proxy")]
        {
            let project = crate::cli::integrate::proxy::proxy_config_path();
            let config = cmcp_core::config::Config::load_merged(project.as_deref()).unwrap();
            assert!(
                config.servers.is_empty(),
                "unreachable Neon fixture must not inherit configured MCP servers"
            );
        }
        let repo = TempDir::new().unwrap();
        let neon_skill = repo.path().join(".claude/skills/neon-database/SKILL.md");
        fs::create_dir_all(neon_skill.parent().unwrap()).unwrap();
        fs::write(
            &neon_skill,
            "---\nname: neon-database\n---\n\n\
             <!-- keep neon-ids -->\n\
             | **org_id** | `org-x` |\n\
             | **projectId** | `proj-y` |\n\
             | **databaseName** | `neondb` |\n\
             | **production branchId** | `br-prod` |\n\
             <!-- /keep neon-ids -->\n",
        )
        .unwrap();

        let rows = integration_checks(repo.path());
        let neon_row = rows
            .iter()
            .find(|r| r.name.contains("neon"))
            .expect("neon row");
        assert!(matches!(
            neon_row.severity,
            crate::cli::integrate::doctor::DoctorSeverity::Warning
        ));
    }
}
