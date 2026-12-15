//! `account_registry` through the `cas` application: discovery asks the
//! application which profile names are accounts.

use crate::account_registry::*;
use crate::accounts::Provider;

#[test]
fn fixture_identities_and_login_evidence_are_provider_scoped() {
    use base64::Engine as _;
    let home = tempfile::tempdir().unwrap();
    for provider in Provider::ALL {
        // Same email + same IDs duplicate; same email + different account
        // or workspace is a separate subscription. Email fallback is
        // exercised with and without a different email.
        for (name, id, workspace, email, duplicate) in [
            ("a", Some("one"), "org", "same@example.com", false),
            ("b", Some("one"), "org", "same@example.com", true),
            ("c", Some("two"), "org", "same@example.com", false),
            ("d", Some("one"), "other", "same@example.com", false),
            ("e", None, "", "fallback@example.com", false),
            ("f", None, "", "fallback@example.com", true),
            ("g", None, "", "different@example.com", false),
        ] {
            let dir = home.path().join(format!("{}{name}", provider.prefix()));
            std::fs::create_dir(&dir).unwrap();
            match provider {
                Provider::Claude => {
                    std::fs::write(dir.join(".claude.json"), serde_json::json!({"oauthAccount": {
                        "emailAddress": email, "accountUuid": id, "organizationUuid": workspace,
                    }}).to_string()).unwrap();
                    std::fs::write(dir.join(provider.credentials()), "{}").unwrap();
                }
                Provider::Codex => {
                    let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD
                        .encode(serde_json::json!({"email": email}).to_string());
                    std::fs::write(dir.join(provider.credentials()), serde_json::json!({"tokens": {
                        "id_token": format!("h.{claims}.s"), "account_id": id, "workspace_id": workspace,
                    }}).to_string()).unwrap();
                }
            }
            let rows = discover_with(provider, home.path(), false, |_, _| LoginState::LoggedIn)
                .unwrap();
            let row = rows.iter().find(|a| a.name == name).unwrap();
            assert_eq!(
                row.flags.duplicate_of.is_some(),
                duplicate && provider == Provider::Claude,
                "{provider:?}/{name}"
            );
            assert_eq!(row.display_name, if provider == Provider::Claude { email } else { name });
            let identity = serde_json::to_value(&row.identity).unwrap();
            if provider == Provider::Codex {
                assert!(row.email.is_none() && identity.is_null(), "secret-only metadata stays unknown");
                continue;
            }
            assert!(
                identity.is_object(),
                "identity must be structured, not JSON text"
            );
            assert_eq!(identity["account_id"].as_str(), id);
            assert_eq!(identity["workspace_id"].as_str(), id.map(|_| workspace));
            assert_eq!(
                identity["email"].as_str(),
                if id.is_none() { Some(email) } else { None }
            );
        }
        // The lexically first alias must not displace the physical account.
        let real = home.path().join(format!("{}a", provider.prefix()));
        let link = home.path().join(format!("{}0-alias", provider.prefix()));
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let now = chrono::Utc::now();
        for alias in [&real, &link] {
            crate::account_lifecycle::set_disabled(home.path(), alias, true).unwrap();
            let mut rows =
                discover_with(provider, home.path(), false, |_, _| LoginState::LoggedIn)
                    .unwrap();
            let canonical = rows.iter().find(|a| a.name == "a").unwrap();
            assert!(canonical.flags.duplicate_of.is_none());
            for row in rows
                .iter_mut()
                .filter(|a| matches!(a.name.as_str(), "a" | "0-alias"))
            {
                assert!(row.flags.disabled, "{provider:?}: {}", row.name);
                row.windows = vec![UsageWindow {
                    name: "weekly".into(),
                    used_percent: Some(10.0),
                    resets_at: Some(now + chrono::Duration::hours(20)),
                }];
            }
            let selection =
                crate::account_selection::recommend(&rows, provider, now, &Default::default());
            assert!(selection.recommended.is_none());
            // Re-enable through the other spelling, including old alias policy entries.
            let other = if alias == &real { &link } else { &real };
            crate::account_lifecycle::set_disabled(home.path(), other, false).unwrap();
            assert!(
                discover_with(provider, home.path(), false, |_, _| LoginState::LoggedIn)
                    .unwrap()
                    .iter()
                    .all(|a| !a.flags.disabled)
            );
        }
        for name in [
            "empty",
            "stale",
            "unknown",
            "scratch.lock",
            "scratch.tmp.123",
        ] {
            let dir = home.path().join(format!("{}{name}", provider.prefix()));
            std::fs::create_dir(&dir).unwrap();
            if matches!(name, "stale" | "unknown") {
                std::fs::write(dir.join(provider.credentials()), "{}").unwrap();
            }
        }
        let rows = discover_with(provider, home.path(), false, |name, _| match name {
            "empty" | "stale" => LoginState::LoggedOut,
            "unknown" => LoginState::Unknown,
            _ => LoginState::LoggedIn,
        })
        .unwrap();
        assert_eq!(rows.len(), 11);
        let row = |name| rows.iter().find(|a| a.name == name).unwrap();
        assert_eq!(row("empty").login_state, LoginState::NeverLoggedIn);
        assert!(row("empty").flags.never_logged_in);
        assert_eq!(row("stale").login_state, LoginState::StaleLogin);
        assert!(row("stale").flags.stale_login);
        assert_eq!(row("unknown").login_state, LoginState::Unknown);
        assert!(!row("unknown").flags.stale_login);
    }
}

#[test]
fn existing_alias_email_and_worker_directory_resolution_share_one_refusal_policy() {
    use base64::Engine as _;
    let home = tempfile::tempdir().unwrap();
    for (provider, cli) in [
        (Provider::Claude, cas_mux::SupervisorCli::Claude),
        (Provider::Codex, cas_mux::SupervisorCli::Codex),
    ] {
        for (name, email) in [
            ("main", "main@example.com"),
            ("alt", "shared@example.com"),
            ("work", "shared@example.com"),
        ] {
            let dir = home.path().join(if name == "main" {
                format!(".{}", provider.name())
            } else {
                format!("{}{name}", provider.prefix())
            });
            std::fs::create_dir(&dir).unwrap();
            match provider {
                Provider::Claude => std::fs::write(
                    if name == "main" {
                        home.path().join(".claude.json")
                    } else {
                        dir.join(".claude.json")
                    },
                    serde_json::json!({"oauthAccount":{"emailAddress":email}}).to_string(),
                )
                .unwrap(),
                Provider::Codex => {
                    let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD
                        .encode(serde_json::json!({"email":email}).to_string());
                    std::fs::write(
                        dir.join("auth.json"),
                        serde_json::json!({"tokens":{"id_token":format!("h.{claims}.s")}})
                            .to_string(),
                    )
                    .unwrap();
                }
            }
        }
        if provider == Provider::Claude {
            assert_eq!(resolve_existing(provider, home.path(), "main@example.com").unwrap().name, "main");
        } else {
            assert!(resolve_existing(provider, home.path(), "main@example.com").is_err(),
                "Codex token email cannot authorize an alias lookup");
        }
        assert_eq!(
            resolve_existing(provider, home.path(), "alt").unwrap().name,
            "alt"
        );
        let ambiguous = resolve_existing(provider, home.path(), "shared@example.com")
            .unwrap_err()
            .to_string();
        if provider == Provider::Claude {
            assert!(ambiguous.contains("ambiguous") && ambiguous.contains("alt") && ambiguous.contains("work"));
        } else {
            assert!(ambiguous.contains("unknown codex account"), "{ambiguous}");
        }
        let error = resolve_existing(provider, home.path(), "altt")
            .unwrap_err()
            .to_string();

        let unrelated = resolve_existing(provider, home.path(), "nobody@example.net")
            .unwrap_err()
            .to_string();
        assert!(!unrelated.contains("Closest alias:"), "{unrelated}");

        let mut specs = vec![cas_mux::WorkerSpec {
            name: None,
            cli,
            model: None,
            effort: None,
            config_dir: Some(if provider == Provider::Claude { "main@example.com" } else { "main" }.into()),
            requester_config_dir: None,
            requester_secure_storage_dir: None,
            ..Default::default()
        }];
        resolve_worker_accounts(&mut specs, home.path()).unwrap();
        assert_eq!(
            specs[0].config_dir.as_deref(),
            home.path().join(format!(".{}", provider.name())).to_str()
        );
        specs[0].config_dir = Some("altt".into());
        assert!(resolve_worker_accounts(&mut specs, home.path()).is_err());
        assert!(
            !home
                .path()
                .join(format!("{}altt", provider.prefix()))
                .exists()
        );
        assert!(
            resolve_config_dir(
                provider,
                home.path(),
                &format!("~/{}missing", provider.prefix())
            )
            .is_err()
        );
    }
}
