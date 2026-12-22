//! Registered project roots, canonical identities, and aliases.

use std::collections::BTreeMap;
use std::path::Path;

use crate::cli::Cli;

use super::{Check, CheckStatus, DoctorArgs, confirm_doctor_consent};

/// Resolve every known local Cassy root to its canonical id + repository
/// identity, for the collision check.
///
/// Returns `Err` when the host known-repos registry cannot be read. It is
/// deliberately NOT mapped to an empty list: an empty list is indistinguishable
/// from "checked everything, found no collisions", and a silently-skipped
/// collision check on the one surface a contamination-suspicious user consults
/// is the same reassuring-zero failure mode this epic exists to kill. The check
/// stays advisory — the caller reports the skip as a warning rather than
/// failing `cas doctor`.
pub(super) fn collect_local_root_identities() -> Result<Vec<crate::cloud::LocalRootIdentity>, String> {
    let repos = crate::worktree::discovery::list_tracked_repos().map_err(|e| e.to_string())?;
    let known_roots = repos.iter().map(|repo| repo.path.clone()).collect::<Vec<_>>();
    Ok(repos
        .into_iter()
        .filter(|repo| repo.healthy)
        .filter(|repo| {
            crate::store::known_repos::registry_skip_for_known_roots(&repo.path, &known_roots)
                .is_none()
        })
        .filter_map(|repo| {
            let project_root = repo.path.canonicalize().unwrap_or(repo.path);
            let cas_root = project_root.join(".cas");
            let canonical_id = crate::cloud::resolve_canonical_id(&cas_root)?;
            Some(crate::cloud::LocalRootIdentity {
                git_remote: crate::cloud::derive_canonical_id_from_git_remote(&cas_root)
                    .and_then(|remote| crate::cloud::canonical_project_id(&remote)),
                project_root,
                canonical_id,
            })
        })
        .collect())
}

/// Report registered roots that host-wide `cas update` deliberately excludes.
/// Keep this separate from the update sweep so doctor can name a stale
/// registration even when the path is still present and `prune-missing` cannot
/// remove it. The current project is intentionally excluded: its local
/// disposable-root registration is expected and is not stale from the user's
/// perspective.
pub(super) fn registered_project_root_checks(current_project_root: &Path) -> Vec<Check> {
    use crate::store::KnownRepoStore as _;

    let current_project_root = current_project_root
        .canonicalize()
        .unwrap_or_else(|_| current_project_root.to_path_buf());

    let store = match crate::store::known_repos::open_host_known_repo_store() {
        Ok(store) => store,
        Err(error) => {
            return vec![Check::new(
                "registered project roots",
                CheckStatus::Warning,
                format!(
                    "Could not inspect registered project roots: {error}; run `cas known-repos list`"
                ),
            )];
        }
    };
    let repos = match store.list() {
        Ok(repos) => repos,
        Err(error) => {
            return vec![Check::new(
                "registered project roots",
                CheckStatus::Warning,
                format!(
                    "Could not inspect registered project roots: {error}; run `cas known-repos list`"
                ),
            )];
        }
    };
    let known_roots = repos.iter().map(|repo| repo.path.clone()).collect::<Vec<_>>();
    let mut checks = Vec::new();
    for repo in repos {
        let repo_path = repo.path.canonicalize().unwrap_or_else(|_| repo.path.clone());
        if repo_path == current_project_root {
            continue;
        }
        let Some(skip) = crate::store::known_repos::registry_skip_for_known_roots(
            &repo.path,
            &known_roots,
        ) else {
            continue;
        };
        checks.push(Check::new(
            "registered project roots",
            CheckStatus::Warning,
            format!(
                "Registered root `{}` is excluded from `cas update` discovery: {}. Remove the stale registration with `cas known-repos forget {}`. If it has a cloud link, run `cas cloud unlink --purge-remote` from that root first; this explicitly removes its remote rows without changing local files.",
                repo.path.display(),
                skip.reason(),
                repo.path.display(),
            ),
        ));
    }
    if checks.is_empty() {
        checks.push(Check::new(
            "registered project roots",
            CheckStatus::Ok,
            "no registered project roots are excluded from update discovery",
        ));
    }
    checks
}

pub(super) fn canonical_id_checks(cas_root: &Path) -> Vec<Check> {
    let mut checks = Vec::new();

    let Some((canonical_id, source)) = crate::cloud::resolve_canonical_id_with_source(cas_root)
    else {
        return checks;
    };

    let mut message = format!("Cloud bucket `{canonical_id}` (from {})", source.label());
    // The read chain consults the git remote ahead of the folder name
    // (cas-f699). On a project that predates that change and was never
    // pinned, the bucket moves — say so, and name the exact command that
    // restores the old one, rather than letting sync quietly re-home.
    if source == crate::cloud::CanonicalIdSource::GitRemote
        && let Some(folder) = crate::cloud::canonical_id_from_cas_root(cas_root)
        && crate::cloud::canonical_project_id(&folder).as_deref() != Some(canonical_id.as_str())
    {
        message.push_str(&format!(
            ". Earlier releases used the folder name `{folder}`; if that is where \
             your synced data lives, pin it with `cas cloud project set {folder}`"
        ));
    }
    checks.push(Check {
        name: "canonical id".to_string(),
        status: CheckStatus::Ok,
        message,
    });

    checks
}

/// Registry identity findings are host-scoped, including the read itself.
/// Pins record local intent, not verified alias bindings or equal store data.
/// No server confirmation is available here: a shared explicit pin stays an
/// unknown identity-review warning, never a confirmed-fold informational row.
pub(super) fn canonical_id_collision_checks(
    current_project: Option<&Path>,
    known_roots: impl FnOnce() -> Result<Vec<crate::cloud::LocalRootIdentity>, String>,
) -> Vec<Check> {
    if current_project.is_some() {
        return Vec::new();
    }
    let known_roots = match known_roots() {
        Ok(roots) => roots,
        Err(error) => {
            return vec![Check::new(
                "canonical id collision",
                CheckStatus::Warning,
                format!(
                    "Could not read the host known-repos registry: {error} — canonical-id \
                     collision check SKIPPED. This is not a clean result: local projects may \
                     share a cloud bucket and go unreported. Run `cas known-repos list` \
                     to confirm the registry is readable."
                ),
            )];
        }
    };
    let mut checks = Vec::new();
    for collision in crate::cloud::detect_canonical_id_collisions(&known_roots) {
        let roots = collision
            .roots
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let unpinned = collision
            .roots
            .iter()
            .filter(|root| {
                crate::cloud::canonical_id_from_config_toml(&root.join(".cas"))
                    .as_deref() != Some(collision.canonical_id.as_str())
            })
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>();
        let message = if unpinned.is_empty() {
            format!(
                "Shared explicit cloud pin `{}` across different repository identities: \
                 {roots}. Identity review required: alias binding is unverified; matching \
                 pins and local aliases do not prove equivalence. Inspect `cas cloud projects` \
                 and ask the cloud owner to confirm these identities before changing any pin.",
                collision.canonical_id,
            )
        } else {
            format!(
                "Different repository identities share cloud bucket `{}`: {roots}. Inspect \
                 `cas cloud projects` and confirm which roots are unrelated. Only for \
                 unrelated unpinned roots, run `cas cloud project set <unique-id>` inside: {}. \
                 Keep deliberate pins unchanged pending identity confirmation.",
                collision.canonical_id,
                unpinned.join(", "),
            )
        };
        checks.push(Check::new("canonical id collision", CheckStatus::Warning, message));
    }
    checks
}

/// Apply the missing origin alias after explicit `doctor --fix` consent.
///
/// The normal doctor check remains report-only; this helper only runs from the
/// fix path and uses the same normalized remote identity as cloud sync.
pub(super) fn canonical_alias_fix(cas_root: &Path, args: &DoctorArgs, cli: &Cli) -> Option<Check> {
    let current_project = crate::cloud::resolve_canonical_id(cas_root)?;
    let remote = crate::cloud::normalized_git_remote_for_push(cas_root)?;
    let registered = crate::cloud::project_aliases_from_config_toml(cas_root);
    let remote_is_known = remote == current_project
        || registered
            .iter()
            .filter_map(|alias| crate::cloud::canonical_project_id(alias))
            .any(|alias| alias == remote);
    if remote_is_known {
        return None;
    }

    let previous_line = format!(
        "aliases = [{}]",
        registered
            .iter()
            .map(|alias| format!("\"{alias}\""))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let aliases = merged_project_aliases(registered, &remote);
    let exact_line = format!(
        "aliases = [{}]",
        aliases
            .iter()
            .map(|alias| format!("\"{alias}\""))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let summary = format!(
        "Git origin resolves to `{remote}`, not canonical id `{current_project}`; append this exact line under `[project]` in `.cas/config.toml`: `{exact_line}`"
    );
    if !confirm_doctor_consent(cli, args.yes, &summary) {
        return Some(Check::new(
            "project aliases",
            CheckStatus::Info,
            format!(
                "DRY RUN — no changes made. Diff for `.cas/config.toml`:\n- [project] {previous_line}\n+ [project] {exact_line}; re-run `cas doctor --fix --yes` to apply."
            ),
        ));
    }

    match crate::cloud::set_project_aliases_in_config_toml(cas_root, &aliases) {
        Ok(_) => Some(Check::new(
            "project aliases",
            CheckStatus::Ok,
            format!(
                "appended git origin alias `{remote}` to `.cas/config.toml`; local config alone does not register it server-side. Inspect `cas cloud projects`, have the cloud owner register the alias, then run `cas cloud project --adopt-aliases` to merge server aliases without dropping local entries, `cas cloud queue --retry --retry-reason project_identity_conflict`, and `cas cloud push`"
            ),
        )),
        Err(error) => Some(Check::new(
            "project aliases",
            CheckStatus::Warning,
            format!("could not append git origin alias `{remote}`: {error}"),
        )),
    }
}

fn merged_project_aliases(mut aliases: Vec<String>, remote: &str) -> Vec<String> {
    aliases.push(remote.to_string());
    aliases.sort();
    aliases.dedup();
    aliases
}

/// Report persisted task origins that are equivalent to the current project
/// but retain a legacy spelling. Doctor is intentionally report-only; users
/// opt into the local rewrite with `cas cloud project --adopt-aliases`.
pub(super) fn canonical_alias_checks(cas_root: &Path) -> Vec<Check> {
    let Some(current_project) = crate::cloud::resolve_canonical_id(cas_root) else {
        return Vec::new();
    };
    let remote = crate::cloud::normalized_git_remote_for_push(cas_root);
    let registered = crate::cloud::project_aliases_from_config_toml(cas_root);
    let mut checks = registered_alias_checks(cas_root, &current_project);
    if let Some(remote) = remote
        && remote != current_project
        && !registered
            .iter()
            .filter_map(|alias| crate::cloud::canonical_project_id(alias))
            .any(|alias| alias == remote)
    {
        let aliases = merged_project_aliases(registered.clone(), &remote);
        let exact_line = format!(
            "aliases = [{}]",
            aliases
                .iter()
                .map(|alias| format!("\"{alias}\""))
                .collect::<Vec<_>>()
                .join(", ")
        );
        checks.push(Check {
            name: "project aliases".to_string(),
            status: CheckStatus::Warning,
            message: format!(
                "Git origin resolves to `{remote}`, which is neither canonical id `{current_project}` nor a configured alias. Add this exact line under `[project]` in `.cas/config.toml`: `{exact_line}`. Local config alone does not register an alias server-side: inspect `cas cloud projects` and have the cloud owner register `{remote}`, then run `cas cloud project --adopt-aliases` to merge server aliases without dropping local entries, `cas cloud queue --retry --retry-reason project_identity_conflict`, and `cas cloud push`."
            ),
        });
    }
    let db_path = cas_root.join("cas.db");
    if !db_path.is_file() {
        return checks;
    }
    let conn = match rusqlite::Connection::open_with_flags(
        &db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) {
        Ok(conn) => conn,
        Err(error) => {
            checks.push(Check {
                name: "project aliases".to_string(),
                status: CheckStatus::Warning,
                message: format!("Could not inspect task project aliases: {error}"),
            });
            return checks;
        }
    };
    let has_origin_project = conn
        .prepare("PRAGMA table_info(tasks)")
        .and_then(|mut stmt| {
            let names = stmt.query_map([], |row| row.get::<_, String>(1))?;
            names.collect::<Result<Vec<_>, _>>()
        })
        .map(|columns| columns.iter().any(|column| column == "origin_project"))
        .unwrap_or(false);
    if !has_origin_project {
        return checks;
    }

    let mut stmt = match conn.prepare(
        "SELECT origin_project FROM tasks
         WHERE NULLIF(trim(origin_project), '') IS NOT NULL
         ORDER BY origin_project",
    ) {
        Ok(stmt) => stmt,
        Err(error) => {
            checks.push(Check {
                name: "project aliases".to_string(),
                status: CheckStatus::Warning,
                message: format!("Could not inspect task project aliases: {error}"),
            });
            return checks;
        }
    };
    let rows = match stmt.query_map([], |row| row.get::<_, String>(0)) {
        Ok(rows) => rows,
        Err(error) => {
            checks.push(Check {
                name: "project aliases".to_string(),
                status: CheckStatus::Warning,
                message: format!("Could not inspect task project aliases: {error}"),
            });
            return checks;
        }
    };
    let origins = rows.filter_map(Result::ok).collect::<Vec<_>>();
    let registered = crate::cloud::project_aliases_from_config_toml(cas_root);
    checks.extend(
        canonical_alias_counts(&origins, &current_project, &registered)
            .into_iter()
            .map(|(alias, count)| Check {
                name: "project aliases".to_string(),
                status: CheckStatus::Warning,
                message: format!(
                    "{count} rows use alias `{alias}` of this project; run `cas cloud project \
                     --adopt-aliases` to rewrite and enqueue them"
                ),
            }),
    );
    checks
}

/// Report cloud watermarks and registration markers that belong to another
/// project identity. These values are local evidence of the old multi-root
/// cache leak; sync itself now writes only the current root's scope.
pub(super) fn cloud_identity_metadata_checks(cas_root: &Path) -> Vec<Check> {
    let Some(current_project) = crate::cloud::resolve_canonical_id(cas_root) else {
        return Vec::new();
    };
    if !cas_root.join("cas.db").is_file() {
        return Vec::new();
    }

    let queue = match crate::cloud::SyncQueue::open_read_only(cas_root) {
        Ok(queue) => queue,
        Err(error) => {
            return vec![Check::new(
                "cloud identity metadata",
                CheckStatus::Warning,
                format!(
                    "Could not inspect cloud identity metadata: {error}; run `cas doctor --fix`"
                ),
            )];
        }
    };
    let metadata = match queue.list_metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.to_string().contains("no such table") => return Vec::new(),
        Err(error) => {
            return vec![Check::new(
                "cloud identity metadata",
                CheckStatus::Warning,
                format!(
                    "Could not inspect cloud identity metadata: {error}; run `cas doctor --fix`"
                ),
            )];
        }
    };

    let current_suffix = format!("_{current_project}");
    let mut foreign = Vec::new();
    for (key, value) in metadata {
        let scoped_key =
            key.starts_with("last_team_pull_at_") || key.starts_with("team_project_registered_");
        if scoped_key && !key.ends_with(&current_suffix) {
            foreign.push(format!("{key}={value}"));
        } else if key == "last_knowledge_push_project_id" && value != current_project {
            foreign.push(format!("{key}={value}"));
        }
    }
    if foreign.is_empty() {
        return Vec::new();
    }

    vec![Check::new(
        "cloud identity metadata",
        CheckStatus::Warning,
        format!(
            "foreign cloud scope(s) for project `{current_project}`: {}; run `cas doctor --fix --yes` to preview, purge with consent, and sync the current project (the underlying preview is `cas cloud purge-foreign --dry-run`, followed by `cas cloud sync`)",
            foreign.join(", ")
        ),
    )]
}

/// Report the cloud's per-project `aliases` record as mirrored into
/// `.cas/config.toml` (GH #669), so a reader can see *why* rows spelled
/// `ozer-health` are counted as this project's own rather than as foreign.
fn registered_alias_checks(cas_root: &Path, current_project: &str) -> Vec<Check> {
    let registered = crate::cloud::project_aliases_from_config_toml(cas_root);
    if registered.is_empty() {
        return Vec::new();
    }
    vec![Check {
        name: "project aliases".to_string(),
        status: CheckStatus::Ok,
        message: format!(
            "Cloud registry folds {} alias spelling(s) into `{current_project}`: {}. Rows \
             carrying them are this project's own, not foreign.",
            registered.len(),
            registered.join(", ")
        ),
    }]
}

/// Count task rows whose persisted `origin_project` is a *different spelling*
/// of the current project.
///
/// `registered` is the cloud's alias record for this project. Without it only
/// the syntactic remote/bare-slug rule applies, which cannot see a renamed
/// repository (`ozer-health` under `ozer`) — those rows would keep being
/// counted as another project's (GH #669).
fn canonical_alias_counts(
    origins: &[String],
    current_project: &str,
    registered: &[String],
) -> BTreeMap<String, usize> {
    let mut class = registered.to_vec();
    class.push(current_project.to_string());
    origins
        .iter()
        .filter(|origin| {
            crate::cloud::project_ids_match_with_aliases(origin, current_project, &class)
                && origin.trim() != current_project
        })
        .fold(BTreeMap::new(), |mut counts, origin| {
            *counts.entry(origin.clone()).or_default() += 1;
            counts
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use tempfile::TempDir;

    use super::super::CheckGroup;

    fn messages(checks: &[Check], name: &str) -> Vec<String> {
        checks
            .iter()
            .filter(|c| c.name == name)
            .map(|c| c.message.clone())
            .collect()
    }

    #[test]
    fn doctor_names_registered_artifact_roots_and_safe_cleanup_commands() {
        use crate::store::KnownRepoStore as _;

        crate::test_env_guard::TestEnvGuard::run_with_temp_home(|_| {
            crate::store::known_repos::ensure_host_schema().unwrap();
            let store = crate::store::known_repos::open_host_known_repo_store().unwrap();
            let project = PathBuf::from("/home/u/registered-project");
            let artifact_copy = project.join(".cas/artifacts/cas-1d41/container");
            store.upsert(&project).unwrap();
            store.upsert(&artifact_copy).unwrap();

            let checks =
                registered_project_root_checks(&PathBuf::from("/home/u/current-project"));
            let message = checks
                .iter()
                .map(|check| check.message.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            assert!(message.contains("artifact"), "{message}");
            assert!(message.contains("cas known-repos forget"), "{message}");
            assert!(
                message.contains("cas cloud unlink --purge-remote"),
                "{message}"
            );
        });
    }

    #[test]
    fn a_slow_registry_read_gets_the_unit_test_budget() {
        use std::time::{Duration, Instant};
        let read = |_: &Path| std::thread::sleep(Duration::from_millis(400));
        let deadline = Instant::now() + Duration::from_secs(20);
        let rows = crate::store::known_repos::scan_registry_paths(&["/slow".into()], deadline, read);
        assert_eq!(rows, [Some(())]);
    }

    #[test]
    fn doctor_ignores_current_disposable_root_but_warns_for_other_registered_root() {
        crate::test_env_guard::TestEnvGuard::run_with_temp_home(|home| {
            crate::store::known_repos::ensure_host_schema().unwrap();
            let current = home.join("current-project");
            let other = home.join("other-project");
            std::fs::create_dir_all(current.join(".cas")).unwrap();
            std::fs::write(current.join(".cas/config.toml"), "[project]\ncanonical_id = \"current\"\n").unwrap();
            crate::store::known_repos::register_repo_strict(&current).unwrap();

            let current_only = registered_project_root_checks(&current);
            assert_eq!(current_only.len(), 1);
            assert!(matches!(current_only[0].status, CheckStatus::Ok));

            std::fs::create_dir_all(other.join(".cas")).unwrap();
            std::fs::write(other.join(".cas/config.toml"), "[project]\ncanonical_id = \"other\"\n").unwrap();
            crate::store::known_repos::register_repo_strict(&other).unwrap();
            let checks = registered_project_root_checks(&current);
            let messages = checks
                .iter()
                .map(|check| check.message.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            assert!(messages.contains(&other.display().to_string()), "{messages}");
            assert!(!messages.contains(&current.display().to_string()), "{messages}");
            assert!(matches!(checks[0].status, CheckStatus::Warning));
        });
    }

    #[test]
    fn canonical_id_check_reports_the_resolved_bucket_and_its_source() {
        let temp = TempDir::new().unwrap();
        let cas_root = temp.path().join("gabber-studio/.cas");
        fs::create_dir_all(&cas_root).unwrap();

        let checks = canonical_id_checks(&cas_root);
        let msg = messages(&checks, "canonical id").join("");
        assert!(msg.contains("gabber-studio"), "got: {msg}");
        assert!(msg.contains("folder name"), "got: {msg}");
        // No collision row when only one root is known.
        assert!(messages(&checks, "canonical id collision").is_empty());
    }

    #[test]
    fn cloud_identity_metadata_check_reports_foreign_scopes_and_remediation() {
        let temp = TempDir::new().unwrap();
        let cas_root = temp.path();
        fs::write(
            cas_root.join("config.toml"),
            "[project]\ncanonical_id = \"project-one\"\n",
        )
        .unwrap();
        let current_scope_key = "last_team_pull_at_team_project-one";
        let pushed_project_key = "last_knowledge_push_project_id";
        let foreign_project = "project-two";
        let queue = crate::cloud::SyncQueue::open(cas_root).unwrap();
        queue.init().unwrap();
        queue
            .set_metadata(current_scope_key, "current")
            .unwrap();
        queue
            .set_metadata("last_team_pull_at_team_project-two", "foreign")
            .unwrap();
        queue
            .set_metadata("team_project_registered_team_project-two", "1")
            .unwrap();
        queue
            .set_metadata(pushed_project_key, foreign_project)
            .unwrap();

        let checks = cloud_identity_metadata_checks(cas_root);
        let row = checks
            .iter()
            .find(|check| check.name == "cloud identity metadata")
            .expect("foreign cloud metadata must produce a doctor row");
        assert!(matches!(row.status, CheckStatus::Warning));
        assert!(row.message.contains("last_team_pull_at_team_project-two"));
        assert!(row.message.contains("team_project_registered_team_project-two"));
        assert!(row.message.contains(pushed_project_key) && row.message.contains(foreign_project));

        assert!(!row.message.contains(current_scope_key));
    }

    #[test]
    fn alias_doctor_counts_case_and_remote_spellings_but_not_owned_rows() {
        let origins = vec![
            "gabber-studio".to_string(),
            "GABBER-STUDIO".to_string(),
            "git@GitHub.com:Richards-LLC/gabber-studio.git".to_string(),
            "github.com/other/pixel-hive".to_string(),
        ];

        let counts = canonical_alias_counts(&origins, "gabber-studio", &[]);

        assert_eq!(counts.get("GABBER-STUDIO"), Some(&1));
        assert_eq!(
            counts.get("git@GitHub.com:Richards-LLC/gabber-studio.git"),
            Some(&1)
        );
        assert!(!counts.contains_key("gabber-studio"));
        assert!(!counts.contains_key("github.com/other/pixel-hive"));
    }

    /// GH #669: a *renamed* repository shares no path segment with its
    /// canonical id, so only the cloud's alias record can attribute it. Before
    /// the record is consumed those rows are counted as another project's.
    #[test]
    fn alias_doctor_attributes_a_renamed_repository_only_through_the_registered_record() {
        let origins = vec![
            "ozer-health".to_string(),
            "github.com/richards-llc/ozer-health".to_string(),
            "penguinz".to_string(),
        ];

        let without_record = canonical_alias_counts(&origins, "ozer", &[]);
        assert!(without_record.is_empty(), "got: {without_record:?}");

        let registered = vec![
            "ozer-health".to_string(),
            "github.com/richards-llc/ozer-health".to_string(),
        ];
        let with_record = canonical_alias_counts(&origins, "ozer", &registered);
        assert_eq!(with_record.get("ozer-health"), Some(&1));
        assert_eq!(
            with_record.get("github.com/richards-llc/ozer-health"),
            Some(&1)
        );
        // `penguinz` is an unmapped legacy bucket: never folded in.
        assert!(!with_record.contains_key("penguinz"));
    }

    #[test]
    fn registered_alias_check_names_the_folded_spellings() {
        let temp = TempDir::new().unwrap();
        let cas_root = temp.path().join("ozer/.cas");
        fs::create_dir_all(&cas_root).unwrap();
        fs::write(
            cas_root.join("config.toml"),
            "[project]\ncanonical_id = \"ozer\"\naliases = [\"ozer-health\"]\n",
        )
        .unwrap();

        let checks = registered_alias_checks(&cas_root, "ozer");

        assert_eq!(checks.len(), 1);
        assert!(matches!(checks[0].status, CheckStatus::Ok));
        assert!(
            checks[0].message.contains("ozer-health"),
            "got: {}",
            checks[0].message
        );
    }

    fn doctor_git_project(temp: &TempDir, name: &str, remote: &str) -> PathBuf {
        let project = temp.path().join(name);
        let cas_root = project.join(".cas");
        fs::create_dir_all(&cas_root).unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["remote", "add", "origin", remote],
        ] {
            let status = crate::bounded_process::Command::new("git")
                .arg("-C")
                .arg(&project)
                .args(&args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        }
        cas_root
    }

    fn doctor_fix_args(yes: bool) -> DoctorArgs {
        DoctorArgs {
            fix: true,
            host: false,
            foreign_rows: false,
            fix_cloud_rows: false,
            release_cloud_rows: false,
            yes,
        }
    }

    #[test]
    fn project_alias_check_fails_when_origin_is_not_canonical_or_registered() {
        let temp = TempDir::new().unwrap();
        let cas_root = doctor_git_project(
            &temp,
            "cassy",
            "git@github.com:Richards-LLC/cassy.git",
        );
        fs::write(
            cas_root.join("config.toml"),
            "[project]\ncanonical_id = \"cas-src\"\naliases = [\"old\"]\n",
        )
        .unwrap();

        let checks = canonical_alias_checks(&cas_root);
        let check = checks
            .iter()
            .find(|check| matches!(check.status, CheckStatus::Warning))
            .expect("origin drift must fail project aliases");
        assert_eq!(check.name, "project aliases");
        assert!(check.message.contains("github.com/richards-llc/cassy"));
        assert!(check
            .message
            .contains("aliases = [\"github.com/richards-llc/cassy\", \"old\"]"));
    }

    #[test]
    fn project_alias_check_accepts_origin_in_aliases_or_as_canonical_id() {
        for (name, config) in [
            (
                "cached-alias",
                "[project]\ncanonical_id = \"cas-src\"\naliases = [\"github.com/richards-llc/cassy\"]\n",
            ),
            (
                "canonical-origin",
                "[project]\ncanonical_id = \"github.com/richards-llc/cassy\"\n",
            ),
        ] {
            let temp = TempDir::new().unwrap();
            let cas_root = doctor_git_project(
                &temp,
                name,
                "git@github.com:Richards-LLC/cassy.git",
            );
            fs::write(cas_root.join("config.toml"), config).unwrap();
            let checks = canonical_alias_checks(&cas_root);
            assert!(
                !checks.iter().any(|check| matches!(check.status, CheckStatus::Warning)),
                "origin should be accepted",
            );
        }
    }

    #[test]
    fn project_alias_fix_dry_runs_then_appends_origin_alias() {
        let temp = TempDir::new().unwrap();
        let cas_root = doctor_git_project(
            &temp,
            "cassy",
            "git@github.com:Richards-LLC/cassy.git",
        );
        let config_path = cas_root.join("config.toml");
        fs::write(
            &config_path,
            "[project]\ncanonical_id = \"cas-src\"\naliases = [\"old\"]\n",
        )
        .unwrap();
        let cli = Cli {
            json: true,
            full: false,
            verbose: false,
            command: None,
        };

        let dry_run = canonical_alias_fix(&cas_root, &doctor_fix_args(false), &cli).unwrap();
        assert!(matches!(dry_run.status, CheckStatus::Info));

        assert_eq!(crate::cloud::project_aliases_from_config_toml(&cas_root), vec!["old"]);

        let applied = canonical_alias_fix(&cas_root, &doctor_fix_args(true), &cli).unwrap();
        assert!(matches!(applied.status, CheckStatus::Ok));
        assert_eq!(
            crate::cloud::project_aliases_from_config_toml(&cas_root),
            vec!["github.com/richards-llc/cassy", "old"]
        );
        assert!(fs::read_to_string(config_path)
            .unwrap()
            .contains("github.com/richards-llc/cassy"));
    }

    #[test]
    fn canonical_id_check_warns_loudly_on_a_shared_bucket() {
        let temp = TempDir::new().unwrap();
        let mut known = vec![
            crate::cloud::LocalRootIdentity {
                project_root: temp.path().join("client-one/accounting"),
                canonical_id: "accounting".to_string(),
                git_remote: Some("github.com/client-one/accounting".to_string()),
            },
            crate::cloud::LocalRootIdentity {
                project_root: temp.path().join("client-two/accounting"),
                canonical_id: "accounting".to_string(),
                git_remote: Some("gitlab.com/client-two/accounting".to_string()),
            },
        ];
        for root in &known {
            let cas = root.project_root.join(".cas");
            fs::create_dir_all(&cas).unwrap();
            fs::write(cas.join("config.toml"), "[project]\ncanonical_id = \"accounting\"\n").unwrap();
        }
        let checks = canonical_id_collision_checks(None, || Ok(known.clone()));
        let collision = checks
            .iter()
            .find(|c| c.name == "canonical id collision")
            .expect("shared explicit pins still require identity review");
        assert!(matches!(collision.status, CheckStatus::Warning));

        assert_eq!(checks.len(), 1);
        assert!(matches!(collision.group(), CheckGroup::Host));

        // A fallback root must not authorize splitting the explicitly pinned one.
        fs::remove_file(known[1].project_root.join(".cas/config.toml")).unwrap();
        known[1].git_remote = None;
        let mixed = canonical_id_collision_checks(None, || Ok(known.clone()));
        assert_eq!(mixed.len(), 1);
        let remedy = mixed[0].message.split("inside: ").nth(1).unwrap();
        assert!(remedy.contains(&known[1].project_root.display().to_string()));
        assert!(!remedy.contains(&known[0].project_root.display().to_string()));

        fs::remove_file(known[0].project_root.join(".cas/config.toml")).unwrap();
        known[0].git_remote = None;
        let fallback = canonical_id_collision_checks(None, || Ok(known.clone()));
        assert_eq!(fallback.len(), 1);
        assert!(matches!(fallback[0].status, CheckStatus::Warning));

        for root in &known {
            assert!(fallback[0].message.contains(&root.project_root.display().to_string()));
        }
    }

    #[test]
    fn project_doctor_does_not_scan_host_canonical_id_collisions() {
        let checks = canonical_id_collision_checks(Some(Path::new("project")), || {
            panic!("a project report must not read host collision identities")
        });
        assert!(checks.is_empty());
    }

    #[test]
    fn unreadable_registry_is_named_as_a_skipped_check_never_silence() {
        // The reassuring-zero failure mode: if the known-repos registry can
        // not be read, the collision check does not run — and an absent
        // warning would read as "no collisions" on the exact surface a
        // contamination-suspicious user consults. It must say so out loud.
        let temp = TempDir::new().unwrap();
        let cas_root = temp.path().join("some-project/.cas");
        fs::create_dir_all(&cas_root).unwrap();

        let checks = canonical_id_collision_checks(None, || Err("disk I/O error".to_string()));
        let row = checks
            .iter()
            .find(|c| c.name == "canonical id collision")
            .expect("an unreadable registry must still emit a collision row");
        assert!(matches!(row.status, CheckStatus::Warning));

        assert!(row.message.contains("SKIPPED"), "{}", row.message);
        // The bucket row is still reported — the skip is scoped to the
        // collision check, not the whole diagnostic.
        assert_eq!(messages(&canonical_id_checks(&cas_root), "canonical id").len(), 1);
    }

    #[test]
    fn collect_local_root_identities_propagates_a_corrupt_registry() {
        // End-to-end companion to the seam test above: a real `~/.cas/cas.db`
        // that is not a database must surface as Err, not as an empty list.
        crate::test_env_guard::TestEnvGuard::run_with_temp_home(|home| {
            let host_cas = home.join(".cas");
            fs::create_dir_all(&host_cas).unwrap();
            fs::write(host_cas.join("cas.db"), b"this is not a sqlite database").unwrap();

            let result = collect_local_root_identities();
            assert!(
                result.is_err(),
                "a corrupt host registry must not read as an empty (=no collisions) list, got {:?}",
                result
            );

            // Fail-closed must not become fail-always: a healthy registry with
            // no rows still reads Ok(empty), which is a genuine "no collisions".
            fs::remove_file(host_cas.join("cas.db")).unwrap();
            crate::store::known_repos::ensure_host_schema().unwrap();
            assert_eq!(collect_local_root_identities().unwrap(), Vec::new());
        });
    }

    #[test]
    fn canonical_id_check_names_the_legacy_folder_bucket_when_the_remote_wins() {
        // Migration safety: an unpinned repo whose bucket moves from the
        // folder name to the git remote must be told where its old data is.
        let temp = TempDir::new().unwrap();
        let project = temp.path().join("legacy-folder");
        let cas_root = project.join(".cas");
        fs::create_dir_all(&cas_root).unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["remote", "add", "origin", "git@github.com:acme/renamed.git"],
        ] {
            crate::bounded_process::Command::new("git")
                .arg("-C")
                .arg(&project)
                .args(&args)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap();
        }

        let checks = canonical_id_checks(&cas_root);
        let msg = messages(&checks, "canonical id").join("");
        assert!(msg.contains("github.com/acme/renamed"), "got: {msg}");
        assert!(
            msg.contains("cas cloud project set legacy-folder"),
            "must name the pin command for the pre-cas-f699 bucket, got: {msg}"
        );
    }
}
