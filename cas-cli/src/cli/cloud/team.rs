//! Team and project selection, configuration, and listings.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::cli::Cli;
use crate::cloud::{
    CloudConfig, PersonalScopeNotice, SyncQueue, TeamInfo, user_level_cloud_json_path,
};
use crate::store::{open_rule_store_local, open_skill_store_local, open_store_local};
use crate::ui::components::Formatter;
use crate::ui::theme::ActiveTheme;

use super::{
    CloudProjectCommands, CloudProjectSetArgs, CloudProjectsArgs, CloudTeamAutoCommands,
    CloudTeamCommands, CloudTeamDefaultArgs, CloudTeamMemoriesArgs, CloudTeamSetArgs,
    project_ids_match,
};

/// HTTP timeout for the pre-flight team-membership probe.
///
/// Same magnitude as the coordinator's default — long enough to absorb a cold
/// Neon/Vercel cache, short enough that a misconfigured endpoint fails
/// visibly instead of hanging the shell.
const TEAM_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Validate a string is a canonical UUID (36 chars, 8-4-4-4-12 hex).
///
/// Both upper- and lower-case hex are accepted; the value is normalised to
/// lowercase on return. Non-canonical UUID forms (braces `{...}`,
/// no-hyphen 32-char, URN `urn:uuid:...`) that the `uuid` crate would
/// otherwise accept are explicitly rejected — the server stores team UUIDs
/// in canonical form, and silently accepting variants would let two strings
/// represent the same team locally while compare-unequal elsewhere.
///
/// Returns a short error (no "find your UUID here" guidance); the CLI
/// layer wraps that with endpoint-specific help via `format_uuid_error`.
pub(super) fn parse_team_uuid(input: &str) -> Result<String, String> {
    // Canonical hyphenated form is exactly 36 chars; reject braces,
    // URN-prefixed, and no-hyphen 32-char variants before uuid::try_parse
    // normalises them silently.
    if input.len() != 36 {
        return Err(format!("expected a team UUID, got `{input}`"));
    }
    match uuid::Uuid::try_parse(input) {
        Ok(u) => Ok(u.as_hyphenated().to_string()),
        Err(_) => Err(format!("expected a team UUID, got `{input}`")),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum TeamSetTarget {
    Uuid(String),
    CachedTeam {
        query: Option<String>,
        team: TeamInfo,
    },
}

/// Result of applying the zero-argument `cas cloud team set` resolution to a
/// project immediately after login refreshed the user's membership cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LoginTeamSelection {
    Activated(TeamInfo),
    NoMembership,
    MultipleMemberships,
}

impl TeamSetTarget {
    fn uuid(&self) -> &str {
        match self {
            TeamSetTarget::Uuid(uuid) => uuid,
            TeamSetTarget::CachedTeam { team, .. } => &team.id,
        }
    }

    fn slug(&self) -> Option<&str> {
        match self {
            TeamSetTarget::Uuid(_) => None,
            TeamSetTarget::CachedTeam { team, .. } => Some(&team.slug),
        }
    }

    fn name(&self) -> Option<&str> {
        match self {
            TeamSetTarget::Uuid(_) => None,
            TeamSetTarget::CachedTeam { team, .. } => Some(&team.name),
        }
    }
}

fn cached_team_options(config: &CloudConfig) -> String {
    if config.teams.is_empty() {
        "No cached teams found.".to_string()
    } else {
        let available = config
            .teams
            .iter()
            .map(|t| format!("{} ({})", t.slug, t.name))
            .collect::<Vec<_>>()
            .join(", ");
        format!("Available cached teams: {available}.")
    }
}

// gate-audit[allow_uuid_passthrough]: selector Resolves an already-declared UUID without a network name lookup; no policy permission is waived.
pub(super) fn resolve_team_set_target(
    arg: Option<&str>,
    user_config: &CloudConfig,
    allow_uuid_passthrough: bool,
) -> anyhow::Result<TeamSetTarget> {
    if let Some(input) = arg {
        if allow_uuid_passthrough && let Ok(uuid) = parse_team_uuid(input) {
            return Ok(TeamSetTarget::Uuid(uuid));
        }

        if let Some(team) = user_config
            .teams
            .iter()
            .find(|t| t.slug == input || t.id == input)
        {
            return Ok(TeamSetTarget::CachedTeam {
                query: Some(input.to_string()),
                team: team.clone(),
            });
        }

        anyhow::bail!(
            "Team slug {:?} not found in cached memberships.\n{}\nRun `cas login` to refresh team membership.",
            input,
            cached_team_options(user_config)
        );
    }

    match user_config.teams.as_slice() {
        [team] => Ok(TeamSetTarget::CachedTeam {
            query: None,
            team: team.clone(),
        }),
        [] => anyhow::bail!(
            "No cached team memberships found.\nRun `cas login` to refresh team membership."
        ),
        _ => anyhow::bail!(
            "Multiple cached teams found; pass one explicitly.\n{}\nRun `cas login` to refresh team membership.",
            cached_team_options(user_config)
        ),
    }
}

/// Activate the sole cached team for the current project.
///
/// This deliberately delegates the one/zero/many decision to the resolver
/// behind `cas cloud team set` (cas-8850), so login and the explicit command
/// cannot drift into separate membership-resolution rules. The caller persists
/// `project_config` only after an [`LoginTeamSelection::Activated`] result.
pub(crate) fn select_cached_team_after_login(
    project_config: &mut CloudConfig,
    user_config: &CloudConfig,
) -> LoginTeamSelection {
    match resolve_team_set_target(None, user_config, false) {
        Ok(TeamSetTarget::CachedTeam { team, .. }) => {
            project_config.team_id = Some(team.id.clone());
            project_config.team_slug = Some(team.slug.clone());
            LoginTeamSelection::Activated(team)
        }
        Ok(TeamSetTarget::Uuid(_)) => unreachable!("zero-argument resolution never yields UUID"),
        Err(_) if user_config.teams.is_empty() => LoginTeamSelection::NoMembership,
        Err(_) => LoginTeamSelection::MultipleMemberships,
    }
}

/// Render the post-login team-selection result.
///
/// Zero and multiple memberships retain the existing manual team-set path;
/// only a sole cached membership becomes the active project team.
pub(crate) fn print_login_team_selection(cli: &Cli, outcome: &LoginTeamSelection) {
    match outcome {
        LoginTeamSelection::Activated(team) if cli.json => eprintln!(
            "{}",
            serde_json::json!({
                "event": "login_team_activated",
                "team_id": team.id,
                "team_slug": team.slug,
                "team_name": team.name,
            })
        ),
        LoginTeamSelection::Activated(team) => {
            eprintln!();
            eprintln!("  ✓ Active team set from your only membership");
            eprintln!("    Team: {} ({})", team.name, team.slug);
            eprintln!("    UUID: {}", team.id);
        }
        LoginTeamSelection::NoMembership if cli.json => eprintln!(
            "{}",
            serde_json::json!({
                "event": "login_team_selection_required",
                "reason": "no_memberships",
                "hint": "cas cloud team set <uuid>",
            })
        ),
        LoginTeamSelection::MultipleMemberships if cli.json => eprintln!(
            "{}",
            serde_json::json!({
                "event": "login_team_selection_required",
                "reason": "multiple_memberships",
                "hint": "cas cloud team set <uuid>",
            })
        ),
        LoginTeamSelection::NoMembership => {
            eprintln!(
                "  No team membership found. Run `cas cloud team set <uuid>` to set the active team."
            );
        }
        LoginTeamSelection::MultipleMemberships => {
            eprintln!(
                "  Multiple team memberships found. Run `cas cloud team set <uuid>` to set the active team."
            );
        }
    }
}

fn load_user_cloud_config_for_team_resolution() -> anyhow::Result<CloudConfig> {
    let path = user_level_cloud_json_path().ok_or_else(|| {
        anyhow::anyhow!(
            "Cannot determine home directory. Run `cas login` to refresh team membership."
        )
    })?;
    Ok(CloudConfig::load_from(&path)?)
}

/// Result of probing team membership via `GET /api/teams/{uuid}/projects`.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum TeamProbeOutcome {
    /// Server returned 2xx — user is a member of the team.
    Member,
    /// Server returned 401 — the token is invalid or expired.
    Unauthorized,
    /// Server returned 403 — valid token, but user is not a team member.
    NotAMember,
    /// Server returned 404 — team UUID does not exist.
    NotFound,
    /// Network error or unexpected status code.
    Error(String),
}

/// Probe team membership by hitting `GET /api/teams/{uuid}/projects`.
///
/// This endpoint already enforces `validateTeamMembership` server-side and is
/// cheap (no body), so it is the natural pre-flight check before persisting
/// `team_id` to cloud.json. Factored out for testability with wiremock.
pub(super) fn probe_team_membership(endpoint: &str, token: &str, team_uuid: &str) -> TeamProbeOutcome {
    let url = format!("{endpoint}/api/teams/{team_uuid}/projects");
    match ureq::get(&url)
        .timeout(TEAM_PROBE_TIMEOUT)
        .set("Authorization", &format!("Bearer {token}"))
        .call()
    {
        Ok(_) => TeamProbeOutcome::Member,
        Err(ureq::Error::Status(401, _)) => TeamProbeOutcome::Unauthorized,
        Err(ureq::Error::Status(403, _)) => TeamProbeOutcome::NotAMember,
        Err(ureq::Error::Status(404, _)) => TeamProbeOutcome::NotFound,
        Err(ureq::Error::Status(code, _)) => {
            TeamProbeOutcome::Error(format!("unexpected HTTP {code}"))
        }
        Err(e) => TeamProbeOutcome::Error(format!("network error: {e}")),
    }
}

/// Dispatcher for `cas cloud team` subcommands.
///
/// `pub` + `#[doc(hidden)]` so `cas-cli/tests/team_set_slug_resolution_test.rs`
/// can exercise the slug-resolution wiring against a wiremock server (matches
/// the same pattern used by `execute_sync` / `execute_team_pull`).
#[doc(hidden)]
pub fn execute_team(cmd: &CloudTeamCommands, cli: &Cli, cas_root: &Path) -> anyhow::Result<()> {
    match cmd {
        CloudTeamCommands::Default(args) => {
            // `default` writes to the user-level ~/.cas/cloud.json, not the
            // project's .cas/. Resolve the user cas dir here so the inner
            // function stays injected (and testable).
            let user_cas_dir = dirs::home_dir()
                .map(|h| h.join(".cas"))
                .ok_or_else(|| anyhow::anyhow!("Cannot determine home directory"))?;
            execute_team_default_inner(args, cli, &user_cas_dir)
        }
        CloudTeamCommands::Set(args) => execute_team_set(args, cli, cas_root),
        CloudTeamCommands::Auto(cmd) => execute_team_auto(cmd, cli, cas_root),
        CloudTeamCommands::Show => execute_team_show(cli, cas_root).map(|_| ()),
        CloudTeamCommands::Clear => execute_team_clear(cli, cas_root),
    }
}

/// Dispatcher for `cas cloud project` subcommands (cas-1ced).
///
/// Manual override path for `[project] canonical_id` in `.cas/config.toml`.
/// `pub` + `#[doc(hidden)]` for the same integration-test reason as
/// `execute_team`.
#[doc(hidden)]
pub fn execute_project(
    cmd: &CloudProjectCommands,
    cli: &Cli,
    cas_root: &Path,
) -> anyhow::Result<()> {
    match cmd {
        CloudProjectCommands::Set(args) => execute_project_set(args, cli, cas_root),
        CloudProjectCommands::AdoptAliases => execute_project_adopt_aliases(cli, cas_root),
    }
}

/// Write `[project] canonical_id = "<value>"` to `<cas_root>/config.toml`
/// and confirm. Used by `cas cloud project set` when auto-derivation in
/// `cas cloud team set` cannot resolve a slug (monorepo / custom layout /
/// non-git directory).
fn execute_project_set(
    args: &CloudProjectSetArgs,
    cli: &Cli,
    cas_root: &Path,
) -> anyhow::Result<()> {
    crate::cloud::set_canonical_id_in_config_toml(cas_root, &args.canonical_id)?;
    if cli.json {
        let out = serde_json::json!({
            "status": "ok",
            "canonical_id": args.canonical_id,
        });
        println!("{}", out);
    } else {
        let theme = ActiveTheme::default();
        let mut out = io::stdout();
        let mut fmt = Formatter::stdout(&mut out, theme);
        let success_color = fmt.theme().palette.status_success;
        fmt.newline()?;
        fmt.write_colored("  \u{2713} ", success_color)?;
        fmt.write_raw("Project canonical id set")?;
        fmt.newline()?;
        fmt.write_muted("  canonical_id: ")?;
        fmt.write_raw(&args.canonical_id)?;
        fmt.newline()?;
    }
    Ok(())
}

/// Rewrite task rows whose persisted `origin_project` is a remote/case alias
/// of the current project. The change is local and queue-backed: every updated
/// task receives both a personal upsert and, when team scope is active, the
/// same team upsert that an ordinary task edit would produce.
pub(super) fn execute_project_adopt_aliases(cli: &Cli, cas_root: &Path) -> anyhow::Result<()> {
    use crate::store::share_policy::eligible_for_team_task;

    let project_id = crate::cloud::resolve_canonical_id(cas_root)
        .ok_or_else(|| anyhow::anyhow!("Cannot determine the current project identity"))?;
    let task_store = crate::store::open_task_store_local(cas_root)?;
    let queue = SyncQueue::open(cas_root)?;
    queue.init()?;
    let cloud_config = CloudConfig::load_from_cas_dir_inheriting_user_credentials(cas_root).ok();
    let team_id = cloud_config.as_ref().and_then(CloudConfig::active_team_id);

    let mut aliases = BTreeMap::<String, usize>::new();
    let mut rewritten = 0usize;
    let mut enqueued = 0usize;
    for mut task in task_store.list(None)? {
        let Some(origin) = task.origin_project.as_deref() else {
            continue;
        };
        let Some(canonical_origin) =
            crate::cloud::canonical_project_id_with_pin(origin, Some(&project_id))
        else {
            continue;
        };
        if canonical_origin != project_id || origin.trim() == project_id {
            continue;
        }

        *aliases.entry(origin.to_string()).or_default() += 1;
        task.origin_project = Some(project_id.clone());
        task_store.update(&task)?;
        let persisted = task_store.get(&task.id)?;
        let payload = serde_json::to_string(&persisted)?;
        queue.enqueue(
            crate::cloud::EntityType::Task,
            &persisted.id,
            crate::cloud::SyncOperation::Upsert,
            Some(&payload),
        )?;
        if let Some(team_id) = team_id.as_deref()
            && eligible_for_team_task(&persisted)
        {
            queue.enqueue_for_team(
                crate::cloud::EntityType::Task,
                &persisted.id,
                crate::cloud::SyncOperation::Upsert,
                Some(&payload),
                team_id,
            )?;
        }
        rewritten += 1;
        enqueued += 1;
    }

    if cli.json {
        println!(
            "{}",
            serde_json::json!({
                "status": "ok",
                "project_id": project_id,
                "aliases": aliases,
                "rewritten": rewritten,
                "enqueued_upserts": enqueued,
            })
        );
    } else {
        let theme = ActiveTheme::default();
        let mut out = io::stdout();
        let mut fmt = Formatter::stdout(&mut out, theme);
        fmt.newline()?;
        fmt.write_raw(&format!(
            "  Adopted {rewritten} alias row(s) for project {project_id}; enqueued {enqueued} upsert(s)."
        ))?;
        fmt.newline()?;
        for (alias, count) in aliases {
            fmt.write_raw(&format!("  {count} row(s) rewritten from alias {alias}"))?;
            fmt.newline()?;
        }
    }
    Ok(())
}

// ─── TEAM DEFAULT ────────────────────────────────────────────────────────────

/// Testable entrypoint for `cas cloud team default` — call this directly from
/// integration tests to avoid touching the real `~/.cas/cloud.json`.
///
/// `user_cas_dir` is normally `~/.cas/` (resolved by the dispatcher) but can
/// be any tempdir in tests — same injected-path pattern as `execute_team_set`.
#[doc(hidden)]
pub fn execute_team_default_for_test(
    args: &CloudTeamDefaultArgs,
    cli: &Cli,
    user_cas_dir: &PathBuf,
) -> anyhow::Result<serde_json::Value> {
    execute_team_default_inner(args, cli, user_cas_dir)?;
    // Return the updated config as JSON for assertion convenience.
    let cfg = CloudConfig::load_from_cas_dir(user_cas_dir)?;
    Ok(serde_json::json!({
        "default_team_id": cfg.default_team_id,
    }))
}

/// Inner implementation for `cas cloud team default`.
///
/// Accepts an injected `user_cas_dir` so integration tests can point it at a
/// tempdir.  The dispatcher resolves `~/.cas/` before calling this.
fn execute_team_default_inner(
    args: &CloudTeamDefaultArgs,
    cli: &Cli,
    user_cas_dir: &Path,
) -> anyhow::Result<()> {
    let mut config = CloudConfig::load_from_cas_dir(user_cas_dir)?;

    if args.personal {
        let was_set = config.default_team_id.is_some();
        config.default_team_id = None;
        // Mark the one-time backfill gate so future syncs do not re-promote
        // the user to team scope against their explicit personal-scope choice.
        config.team_backfill_notified = true;
        config.save_to_cas_dir(user_cas_dir)?;

        if cli.json {
            println!(
                "{}",
                serde_json::json!({ "status": "ok", "default_team_id": serde_json::Value::Null, "was_set": was_set })
            );
        } else {
            let theme = ActiveTheme::default();
            let mut out = io::stdout();
            let mut fmt = Formatter::stdout(&mut out, theme);
            let success_color = fmt.theme().palette.status_success;
            fmt.newline()?;
            fmt.write_colored("  \u{2713} ", success_color)?;
            fmt.write_raw(if was_set {
                "Default team cleared — syncing to personal scope"
            } else {
                "No default team was configured"
            })?;
            fmt.newline()?;
        }
        return Ok(());
    }

    let query = args
        .slug_or_uuid
        .as_deref()
        .expect("slug_or_uuid is required unless --personal is set");

    match resolve_team_set_target(Some(query), &config, false)? {
        TeamSetTarget::Uuid(_) => unreachable!("team default does not allow UUID passthrough"),
        TeamSetTarget::CachedTeam { team, .. } => {
            config.default_team_id = Some(team.id.clone());
            config.save_to_cas_dir(user_cas_dir)?;

            if cli.json {
                println!(
                    "{}",
                    serde_json::json!({
                        "status": "ok",
                        "default_team_id": team.id,
                        "team_slug": team.slug,
                        "team_name": team.name,
                    })
                );
            } else {
                let theme = ActiveTheme::default();
                let mut out = io::stdout();
                let mut fmt = Formatter::stdout(&mut out, theme);
                let success_color = fmt.theme().palette.status_success;
                fmt.newline()?;
                fmt.write_colored("  \u{2713} ", success_color)?;
                fmt.write_raw("Default team set")?;
                fmt.newline()?;
                fmt.write_muted("  Team:  ")?;
                fmt.write_raw(&team.name)?;
                fmt.newline()?;
                fmt.write_muted("  Slug:  ")?;
                fmt.write_raw(&team.slug)?;
                fmt.newline()?;
                fmt.write_muted("  UUID:  ")?;
                fmt.write_raw(&team.id)?;
                fmt.newline()?;
            }
            Ok(())
        }
    }
}

fn execute_team_set(args: &CloudTeamSetArgs, cli: &Cli, cas_root: &Path) -> anyhow::Result<()> {
    // Load config before parsing so the error path can build an
    // endpoint-aware dashboard URL ("find your team UUID at …").
    // `load_from_cas_dir` (rather than `load()`) so the test harness can
    // point team_set at a tempdir via the same `cas_root` it threads
    // through the rest of the cloud-cmd dispatcher.
    let mut config = CloudConfig::load_from_cas_dir(cas_root)?;

    let target = match args.id.as_deref() {
        Some(input) if parse_team_uuid(input).is_ok() => {
            TeamSetTarget::Uuid(parse_team_uuid(input).expect("checked above"))
        }
        other => {
            let user_config = load_user_cloud_config_for_team_resolution()?;
            resolve_team_set_target(other, &user_config, true)?
        }
    };
    let uuid = target.uuid().to_string();

    let token = config
        .token
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Not logged in. Run 'cas login' first."))?
        .clone();

    match probe_team_membership(&config.endpoint, &token, &uuid) {
        TeamProbeOutcome::Member => {
            // UUID input has no local slug to persist; slug/zero-arg inputs
            // resolve through cached memberships and carry the slug forward.
            config.team_id = Some(uuid.clone());
            config.team_slug = target.slug().map(ToString::to_string);
            config.save_to_cas_dir(cas_root)?;

            // cas-1ced: eagerly resolve project canonical_id so the first
            // sync from a new clone doesn't go out with the wrong scope.
            // Resolution order: existing config.toml → git remote →
            // defer (do NOT default to the working-directory basename,
            // that's the exact bug this task fixes).
            let slug = resolve_project_slug_for_team_set(cas_root);

            // cas-f07a (AC1): warn when the resolved slug is an under-populated
            // bucket while another team project holds significantly more data.
            // Best-effort — a network failure silently skips the check; the
            // team_id is already persisted so the overall command still succeeds.
            let resolved_id_opt = match &slug {
                SlugResolution::FromConfig(s) | SlugResolution::FromGitRemote(s) => {
                    Some(s.as_str())
                }
                SlugResolution::NotResolved => None,
            };
            if let Some(resolved_id) = resolved_id_opt {
                if let Some(projects) = fetch_team_projects(&config.endpoint, &token, &uuid) {
                    if let Some((richer_id, resolved_count, richer_count)) =
                        check_bucket_ambiguity(resolved_id, &projects)
                    {
                        eprintln!(
                            "\nWarning: project bucket '{resolved_id}' has only \
                             {resolved_count} items. Team project '{richer_id}' has \
                             {richer_count} — you may be connected to the wrong \
                             bucket. Run `cas cloud project set {richer_id}` to \
                             pin the correct slug.\n"
                        );
                    }
                }
            }

            if cli.json {
                let (resolved, source) = match &slug {
                    SlugResolution::FromConfig(s) => (Some(s.as_str()), "config_toml"),
                    SlugResolution::FromGitRemote(s) => (Some(s.as_str()), "git_remote"),
                    SlugResolution::NotResolved => (None, "deferred"),
                };
                let out = serde_json::json!({
                    "status": "ok",
                    "team_id": uuid,
                    "team_slug": target.slug(),
                    "team_name": target.name(),
                    "canonical_id": resolved,
                    "canonical_id_source": source,
                });
                println!("{}", out);
            } else {
                let theme = ActiveTheme::default();
                let mut out = io::stdout();
                let mut fmt = Formatter::stdout(&mut out, theme);
                let success_color = fmt.theme().palette.status_success;
                fmt.newline()?;
                fmt.write_colored("  \u{2713} ", success_color)?;
                fmt.write_raw("Active team set")?;
                fmt.newline()?;
                if let TeamSetTarget::CachedTeam { query, team } = &target {
                    fmt.write_muted("  Resolved: ")?;
                    match query {
                        Some(q) => {
                            fmt.write_raw("'")?;
                            fmt.write_raw(q)?;
                            fmt.write_raw("' \u{2192} ")?;
                        }
                        None => {
                            fmt.write_raw("single cached team '")?;
                            fmt.write_raw(&team.slug)?;
                            fmt.write_raw("' \u{2192} ")?;
                        }
                    }
                    fmt.write_raw(&team.id)?;
                    fmt.write_raw(" (")?;
                    fmt.write_raw(&team.name)?;
                    fmt.write_raw(")")?;
                    fmt.newline()?;
                }
                fmt.write_muted("  UUID: ")?;
                fmt.write_raw(&uuid)?;
                fmt.newline()?;
                match &slug {
                    SlugResolution::FromConfig(s) => {
                        fmt.write_muted("  Project slug: ")?;
                        fmt.write_raw(s)?;
                        fmt.write_muted(" (from .cas/config.toml)")?;
                        fmt.newline()?;
                    }
                    SlugResolution::FromGitRemote(s) => {
                        fmt.write_muted("  Project slug: ")?;
                        fmt.write_raw(s)?;
                        fmt.write_muted(" (derived from git remote)")?;
                        fmt.newline()?;
                    }
                    SlugResolution::NotResolved => {
                        fmt.write_muted(
                            "  Slug resolution deferred — run `cas cloud project set <canonical-id>`",
                        )?;
                        fmt.newline()?;
                    }
                }
            }
            Ok(())
        }
        TeamProbeOutcome::Unauthorized => {
            anyhow::bail!("Token invalid or expired. Run 'cas login' to re-authenticate.")
        }
        TeamProbeOutcome::NotAMember => {
            anyhow::bail!("You are not a member of team {uuid}.")
        }
        TeamProbeOutcome::NotFound => {
            anyhow::bail!("Team {uuid} not found on {}.", config.endpoint)
        }
        TeamProbeOutcome::Error(msg) => {
            anyhow::bail!("Failed to verify team membership: {msg}")
        }
    }
}

fn load_user_cloud_config_or_default() -> CloudConfig {
    user_level_cloud_json_path()
        .and_then(|p| CloudConfig::load_from(&p).ok())
        .unwrap_or_default()
}

pub(super) fn find_team_display<'a>(
    team_id: &str,
    project: &'a CloudConfig,
    user: &'a CloudConfig,
) -> (Option<&'a str>, Option<&'a str>) {
    if project.team_id.as_deref() == Some(team_id) {
        if let Some(slug) = project.team_slug.as_deref() {
            return (Some(slug), None);
        }
    }
    if let Some(team) = user.teams.iter().find(|t| t.id == team_id) {
        return (Some(team.slug.as_str()), Some(team.name.as_str()));
    }
    (None, None)
}

pub(super) fn execute_team_auto(
    cmd: &CloudTeamAutoCommands,
    cli: &Cli,
    cas_root: &Path,
) -> anyhow::Result<()> {
    let mut config = CloudConfig::load_from_cas_dir(cas_root)?;
    match cmd {
        CloudTeamAutoCommands::On => config.team_auto_promote = Some(true),
        CloudTeamAutoCommands::Off => config.team_auto_promote = Some(false),
        CloudTeamAutoCommands::Clear => config.team_auto_promote = None,
    }
    config.save_to_cas_dir(cas_root)?;

    let user_config = load_user_cloud_config_or_default();
    let effective_team = config.active_team_id_with_user_config(Some(&user_config));

    if cli.json {
        let (team_slug, team_name) = effective_team
            .as_deref()
            .map(|id| find_team_display(id, &config, &user_config))
            .unwrap_or((None, None));
        println!(
            "{}",
            serde_json::json!({
                "status": "ok",
                "team_auto_promote": config.team_auto_promote,
                "effective_team_id": effective_team,
                "effective_team_slug": team_slug,
                "effective_team_name": team_name,
            })
        );
        return Ok(());
    }

    let theme = ActiveTheme::default();
    let mut out = io::stdout();
    let mut fmt = Formatter::stdout(&mut out, theme);
    let success_color = fmt.theme().palette.status_success;
    let warning_color = fmt.theme().palette.status_warning;
    fmt.newline()?;
    fmt.write_colored("  \u{2713} ", success_color)?;
    match cmd {
        CloudTeamAutoCommands::On => fmt.write_raw("Team auto-promotion enabled")?,
        CloudTeamAutoCommands::Off => fmt.write_raw("Team auto-promotion disabled")?,
        CloudTeamAutoCommands::Clear => fmt.write_raw("Team auto-promotion override cleared")?,
    }
    fmt.newline()?;

    match effective_team.as_deref() {
        Some(team_id) => {
            let (team_slug, team_name) = find_team_display(team_id, &config, &user_config);
            fmt.write_muted("  Effective team: ")?;
            match (team_slug, team_name) {
                (Some(slug), Some(name)) => {
                    fmt.write_raw(name)?;
                    fmt.write_raw(" (")?;
                    fmt.write_raw(slug)?;
                    fmt.write_raw(")")?;
                }
                (Some(slug), None) => fmt.write_raw(slug)?,
                _ => fmt.write_raw(team_id)?,
            }
            fmt.newline()?;
            fmt.write_muted("  UUID: ")?;
            fmt.write_raw(team_id)?;
            fmt.newline()?;
        }
        None => {
            fmt.write_colored("  \u{26A0} ", warning_color)?;
            if matches!(cmd, CloudTeamAutoCommands::On) {
                fmt.write_raw(
                    "No effective team resolved. Set a user default with `cas cloud team default <slug>` or refresh memberships with `cas login`.",
                )?;
            } else {
                fmt.write_raw("Effective scope: personal")?;
            }
            fmt.newline()?;
        }
    }

    Ok(())
}

pub(super) fn print_personal_scope_notice(cli: &Cli, notice: &PersonalScopeNotice) {
    if cli.json {
        eprintln!(
            "{}",
            serde_json::json!({
                "event": "personal_scope_team_available",
                "team_id": notice.team_id,
                "team_slug": notice.team_slug,
                "team_name": notice.team_name,
            })
        );
    } else {
        eprintln!("{}", notice.message());
    }
}

/// Report the automatic team-scope adoption (cas-c117).
///
/// Adoption promotes this project's memories, tasks, rules and skills from
/// personal to team scope, so it is never silent: the user is told which team
/// was adopted and how to undo it. The quiet outcomes (already scoped, opted
/// out, not logged in) print nothing — routine syncs keep their output.
pub(super) fn print_team_scope_adoption(cli: &Cli, adoption: &crate::cloud::TeamScopeAdoption) {
    use crate::cloud::TeamScopeAdoption;

    match adoption {
        TeamScopeAdoption::Adopted(team) => {
            if cli.json {
                eprintln!(
                    "{}",
                    serde_json::json!({
                        "team_scope_adoption": {
                            "status": "adopted",
                            "team_id": team.team_id,
                            "team_slug": team.team_slug,
                            "team_name": team.team_name,
                        }
                    })
                );
            } else {
                eprintln!(
                    "  \u{2713} Team scope enabled for this project: {} ({})\n    \
                     This project's memories, tasks and skills now sync to your team. \
                     Run `cas cloud team auto off` to keep it personal.",
                    team.team_name, team.team_slug
                );
            }
        }
        TeamScopeAdoption::NoResolvableTeam { membership_count } if *membership_count > 1 => {
            // Genuinely ambiguous: Cassy will not guess which of several teams a
            // project belongs to, and silence here would reproduce exactly the
            // "why is nothing shared?" confusion this task exists to remove.
            if cli.json {
                eprintln!(
                    "{}",
                    serde_json::json!({
                        "team_scope_adoption": {
                            "status": "ambiguous",
                            "membership_count": membership_count,
                        }
                    })
                );
            } else {
                eprintln!(
                    "  \u{25CF} This project is personal: you belong to {membership_count} teams \
                     and no default is set.\n    Run `cas cloud team default <slug>` to pick one, \
                     or `cas cloud team auto off` to silence this."
                );
            }
        }
        other => {
            tracing::debug!(outcome = ?other, "team scope adoption made no change");
        }
    }
}

/// Outcome of the eager slug-resolution flow run by `cas cloud team set`
/// (cas-1ced).
///
/// Three states, in priority order:
///  - `FromConfig` — `.cas/config.toml [project] canonical_id` already
///    held a value. We leave it alone (source of truth).
///  - `FromGitRemote` — derived from `git remote get-url origin`. The
///    helper writes it to `.cas/config.toml` so subsequent resolves are
///    `FromConfig`.
///  - `NotResolved` — neither yielded a value. The handler keeps the
///    "deferred" message and explicitly does NOT default to the
///    working-directory basename (that's the bug this task fixes).
#[doc(hidden)]
pub enum SlugResolution {
    FromConfig(String),
    FromGitRemote(String),
    NotResolved,
}

/// Run the slug-resolution flow against `cas_root`. Reads config.toml
/// first; falls back to git-remote derivation; persists the derived value
/// to config.toml on success. Best-effort write: a write failure
/// downgrades the result to `NotResolved` rather than failing the team
/// set as a whole (the team_id was already persisted by the caller).
fn resolve_project_slug_for_team_set(cas_root: &Path) -> SlugResolution {
    if let Some(slug) = crate::cloud::canonical_id_from_config_toml(cas_root) {
        return SlugResolution::FromConfig(slug);
    }
    if let Some(slug) = crate::cloud::derive_canonical_id_from_git_remote(cas_root)
        .and_then(|remote| crate::cloud::canonical_project_id(&remote))
    {
        if crate::cloud::set_canonical_id_in_config_toml(cas_root, &slug).is_ok() {
            return SlugResolution::FromGitRemote(slug);
        }
    }
    SlugResolution::NotResolved
}

/// Fetch the team's project list from `/api/teams/{uuid}/projects`. Best-effort:
/// returns `None` on any network or parse failure so the caller can skip the
/// ambiguity check without failing the overall operation.
///
/// Note: `probe_team_membership` already hits this endpoint to validate
/// membership — this is a second call that reads the body. The endpoint is
/// cheap (read-only, small payload) and `cas cloud team set` is a rare
/// interactive command, so two round-trips are acceptable.
fn fetch_team_projects(
    endpoint: &str,
    token: &str,
    team_uuid: &str,
) -> Option<Vec<crate::cloud::TeamProject>> {
    let url = format!("{endpoint}/api/teams/{team_uuid}/projects");
    ureq::get(&url)
        .timeout(TEAM_PROBE_TIMEOUT)
        .set("Authorization", &format!("Bearer {token}"))
        .call()
        .ok()?
        .into_json::<crate::cloud::TeamProjectsResponse>()
        .ok()
        .map(|r| r.projects)
}

/// Check whether the resolved `canonical_id` is an under-populated bucket
/// compared to the richest other project in the team. Returns
/// `Some((richer_id, resolved_count, richer_count))` when:
///   - `resolved_id` appears in `projects`, AND
///   - there is at least one OTHER project with ≥ 50 memories, AND
///   - the resolved project holds < 10 % of the richest other project's count.
///
/// The 10 % / 50-memory thresholds are conservative so the warning only fires
/// when the evidence strongly suggests the wrong bucket was chosen (e.g. 666
/// memories vs 19 285). New projects (0 memories) that genuinely haven't
/// synced yet will trigger the warning when another bucket is large — callers
/// should frame the warning as advisory, not conclusive.
///
/// Pure function (no IO) — tested independently in the unit-test module.
pub(crate) fn check_bucket_ambiguity(
    resolved_id: &str,
    projects: &[crate::cloud::TeamProject],
) -> Option<(String, u32, u32)> {
    let resolved = projects
        .iter()
        .find(|p| project_ids_match(&p.canonical_id, resolved_id))?;

    let richest = projects
        .iter()
        .filter(|p| !project_ids_match(&p.canonical_id, resolved_id))
        .max_by_key(|p| p.memory_count)?;

    if richest.memory_count >= 50
        && (resolved.memory_count as u64) * 10 < richest.memory_count as u64
    {
        Some((
            richest.canonical_id.clone(),
            resolved.memory_count,
            richest.memory_count,
        ))
    } else {
        None
    }
}

/// Pure-data variant of `execute_team_show` — builds the JSON payload
/// without doing IO. Used by `execute_team_show` and exposed (via the
/// `_for_test` wrapper) so integration tests can assert on the shape
/// without capturing stdout. cas-1ced.
///
/// cas-f07a (AC2): uses `resolve_canonical_id` (full 3-step chain) so the
/// output is never `null` for an active project — the folder name is the
/// minimum returned when no explicit pin exists.
fn team_show_json(cas_root: &Path) -> anyhow::Result<serde_json::Value> {
    let config = CloudConfig::load_from_cas_dir(cas_root)?;
    let canonical_id = crate::cloud::resolve_canonical_id(cas_root);
    let team = resolve_team_display_for_show(&config);
    Ok(serde_json::json!({
        "team_id": team.team_id,
        "team_slug": team.team_slug,
        "team_name": team.team_name,
        "canonical_id": canonical_id,
    }))
}

/// The team identity `cas cloud team show` displays, resolved exactly the
/// way `cas cloud team auto` resolves it (cas-c117, field-report finding #6).
struct ResolvedTeamDisplay {
    team_id: Option<String>,
    team_slug: Option<String>,
    team_name: Option<String>,
}

/// Resolve the displayed team identity from the project config first and the
/// user-level membership cache second.
///
/// Before this, `team show` printed only `config.team_slug`, which
/// `cas cloud team set <uuid>` leaves as `None` (a raw UUID carries no slug —
/// see `execute_team_set`). The result was `Team slug: <not resolved>`
/// immediately after `cas cloud team auto on` had printed
/// "Effective team: Petra Stella (petra-stella)" for the very same UUID,
/// because `team auto` resolves through [`find_team_display`] and the
/// user-level `teams[]` cache. Both surfaces now share that resolution.
///
/// The project-level `team_id` still wins over the user-level effective team
/// so an explicit `cas cloud team set` is never hidden by the auto-promotion
/// kill switch.
fn resolve_team_display_for_show(config: &CloudConfig) -> ResolvedTeamDisplay {
    let user_config = load_user_cloud_config_or_default();
    let team_id = config
        .team_id
        .clone()
        .or_else(|| config.active_team_id_with_user_config(Some(&user_config)));

    match team_id {
        Some(id) => {
            let (slug, name) = find_team_display(&id, config, &user_config);
            ResolvedTeamDisplay {
                team_slug: slug.map(ToString::to_string),
                team_name: name.map(ToString::to_string),
                team_id: Some(id),
            }
        }
        None => ResolvedTeamDisplay {
            team_id: None,
            team_slug: None,
            team_name: None,
        },
    }
}

/// Test-only entrypoint that returns the rendered JSON string. `pub` so
/// `cas-cli/tests/team_set_slug_resolution_test.rs` can assert on the
/// composed output (team UUID + resolved project slug) without capturing
/// stdout. `#[doc(hidden)]` so it doesn't pollute the public API surface.
#[doc(hidden)]
pub fn execute_team_show_for_test(_cli: &Cli, cas_root: &Path) -> anyhow::Result<String> {
    let value = team_show_json(cas_root)?;
    Ok(value.to_string())
}

fn execute_team_show(cli: &Cli, cas_root: &Path) -> anyhow::Result<()> {
    let config = CloudConfig::load_from_cas_dir(cas_root)?;
    // cas-c117 finding #6: resolve the slug the same way `team auto` does —
    // project config first, user-level membership cache second — so the two
    // commands can never disagree about the same UUID.
    let resolved = resolve_team_display_for_show(&config);

    match (&resolved.team_id, &resolved.team_slug) {
        (Some(id), slug) => {
            // cas-f07a (AC2): use the full resolution chain so the slug is
            // never shown as "<not resolved>" for an active project.  The
            // 3-step chain is: config.toml → folder name → path hash.  Only
            // the config-toml step was called before this fix; the folder-name
            // fallback makes the output actionable even without an explicit
            // pin.
            let canonical_id = crate::cloud::resolve_canonical_id(cas_root);
            if cli.json {
                let out = serde_json::json!({
                    "team_id": id,
                    "team_slug": slug,
                    "team_name": resolved.team_name,
                    "canonical_id": canonical_id,
                });
                println!("{}", out);
            } else {
                let theme = ActiveTheme::default();
                let mut out = io::stdout();
                let mut fmt = Formatter::stdout(&mut out, theme);
                fmt.newline()?;
                fmt.write_muted("  Team ID:      ")?;
                fmt.write_raw(id)?;
                fmt.newline()?;
                fmt.write_muted("  Team slug:    ")?;
                match (slug.as_deref(), resolved.team_name.as_deref()) {
                    (Some(slug), Some(name)) => {
                        fmt.write_raw(slug)?;
                        fmt.write_raw(" (")?;
                        fmt.write_raw(name)?;
                        fmt.write_raw(")")?;
                    }
                    (Some(slug), None) => fmt.write_raw(slug)?,
                    // Unresolved now means the membership cache is stale, not
                    // that the team is unknown — say so instead of leaving a
                    // bare sentinel the user cannot act on.
                    (None, _) => fmt.write_raw(
                        "<not resolved — run `cas login` to refresh team memberships>",
                    )?,
                }
                fmt.newline()?;
                fmt.write_muted("  Project slug: ")?;
                fmt.write_raw(canonical_id.as_deref().unwrap_or("<not resolved>"))?;
                fmt.newline()?;
            }
        }
        (None, _) => {
            if cli.json {
                let out = serde_json::json!({
                    "team_id": serde_json::Value::Null,
                });
                println!("{}", out);
            } else {
                let theme = ActiveTheme::default();
                let mut out = io::stdout();
                let mut fmt = Formatter::stdout(&mut out, theme);
                let warning_color = fmt.theme().palette.status_warning;
                fmt.newline()?;
                fmt.write_colored("  \u{25CF} ", warning_color)?;
                fmt.write_raw("No team configured")?;
                fmt.newline()?;
                fmt.write_raw("  Run ")?;
                fmt.write_accent("cas cloud team set <uuid>")?;
                fmt.write_raw(" to set the active team.")?;
                fmt.newline()?;
            }
        }
    }
    Ok(())
}

fn execute_team_clear(cli: &Cli, cas_root: &Path) -> anyhow::Result<()> {
    let mut config = CloudConfig::load_from_cas_dir_inheriting_user_credentials(cas_root)?;
    let was_set = config.team_id.is_some();
    config.clear_team();
    config.save_to_cas_dir(cas_root)?;

    if cli.json {
        let out = serde_json::json!({ "status": "ok", "was_set": was_set });
        println!("{}", out);
    } else {
        let theme = ActiveTheme::default();
        let mut out = io::stdout();
        let mut fmt = Formatter::stdout(&mut out, theme);
        let success_color = fmt.theme().palette.status_success;
        fmt.newline()?;
        fmt.write_colored("  \u{2713} ", success_color)?;
        fmt.write_raw(if was_set {
            "Active team cleared"
        } else {
            "No team was configured"
        })?;
        fmt.newline()?;
        // cas-c117: sync now adopts a resolvable team automatically, so
        // clearing alone is not "make this project personal" — say so rather
        // than letting the next sync silently re-adopt.
        fmt.write_muted(
            "  The next sync re-adopts your default team. Run `cas cloud team auto off` to keep this project personal.",
        )?;
        fmt.newline()?;
    }
    Ok(())
}

pub(super) fn execute_projects(args: &CloudProjectsArgs, cli: &Cli, cas_root: &Path) -> anyhow::Result<()> {
    let config = CloudConfig::load_from_cas_dir_inheriting_user_credentials(cas_root)?;
    let token = config
        .token
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Not logged in. Run 'cas login' first"))?;

    // Resolve team_id: --team flag overrides config
    let team_id = args
        .team
        .as_deref()
        .or(config.team_id.as_deref())
        .or(config.team_slug.as_deref());

    let team_id = match team_id {
        Some(id) => id,
        None => {
            if cli.json {
                println!(r#"{{"status":"error","message":"No team configured"}}"#);
            } else {
                let theme = ActiveTheme::default();
                let mut out = io::stdout();
                let mut fmt = Formatter::stdout(&mut out, theme);
                let warning_color = fmt.theme().palette.status_warning;
                fmt.write_colored("  \u{25CF} ", warning_color)?;
                fmt.write_raw("No team configured. Run ")?;
                fmt.write_accent("cas cloud team set <uuid>")?;
                fmt.write_raw(" first.")?;
                fmt.newline()?;
            }
            return Ok(());
        }
    };

    let url = format!("{}/api/teams/{}/projects", config.endpoint, team_id);

    match ureq::get(&url)
        .set("Authorization", &format!("Bearer {token}"))
        .call()
    {
        Ok(resp) => {
            let body: crate::cloud::TeamProjectsResponse = resp.into_json()?;

            if cli.json {
                println!("{}", serde_json::to_string(&body.projects)?);
            } else {
                let theme = ActiveTheme::default();
                let mut out = io::stdout();
                let mut fmt = Formatter::stdout(&mut out, theme);

                fmt.newline()?;
                let team_display = args
                    .team
                    .as_deref()
                    .or(config.team_slug.as_deref())
                    .unwrap_or(team_id);
                fmt.write_muted("  Team: ")?;
                fmt.write_accent(team_display)?;
                fmt.newline()?;
                fmt.newline()?;

                if body.projects.is_empty() {
                    fmt.write_muted("  No projects found.")?;
                    fmt.newline()?;
                } else {
                    // Calculate column widths for aligned output
                    let max_name = body
                        .projects
                        .iter()
                        .map(|p| p.name.len())
                        .max()
                        .unwrap_or(0)
                        .max(4);
                    let max_canonical = body
                        .projects
                        .iter()
                        .map(|p| p.canonical_id.len())
                        .max()
                        .unwrap_or(0)
                        .max(4);

                    for project in &body.projects {
                        let contrib_label = if project.contributor_count == 1 {
                            "contributor"
                        } else {
                            "contributors"
                        };
                        let mem_label = if project.memory_count == 1 {
                            "memory"
                        } else {
                            "memories"
                        };
                        fmt.write_raw(&format!(
                            "    {:<name_w$}   {:<canonical_w$}   {} {:<14}  {} {}",
                            project.name,
                            project.canonical_id,
                            project.contributor_count,
                            contrib_label,
                            project.memory_count,
                            mem_label,
                            name_w = max_name,
                            canonical_w = max_canonical,
                        ))?;
                        fmt.newline()?;
                    }
                }
                fmt.newline()?;
            }
        }
        Err(ureq::Error::Status(401, _)) => {
            if cli.json {
                println!(r#"{{"status":"error","message":"Invalid or expired token"}}"#);
            } else {
                let theme = ActiveTheme::default();
                let mut err = io::stderr();
                let mut fmt = Formatter::stderr(&mut err, theme);
                let error_color = fmt.theme().palette.status_error;
                fmt.write_colored("  \u{2717} ", error_color)?;
                fmt.write_raw("Session expired")?;
                fmt.newline()?;
                fmt.write_raw("  Run ")?;
                fmt.write_accent("cas login")?;
                fmt.write_raw(" to re-authenticate")?;
                fmt.newline()?;
            }
        }
        Err(ureq::Error::Status(403, _)) => {
            anyhow::bail!("You're not a member of this team.");
        }
        Err(e) => {
            anyhow::bail!("Failed to fetch projects: {e}");
        }
    }

    Ok(())
}

pub(super) fn execute_team_memories(
    args: &CloudTeamMemoriesArgs,
    cli: &Cli,
    cas_root: &Path,
) -> anyhow::Result<()> {
    use crate::cloud::{TeamMemoriesResponse, TeamProjectsResponse};
    use crate::ui::components::{Spinner, clear_inline, render_inline_view};

    let mut config = CloudConfig::load_from_cas_dir_inheriting_user_credentials(cas_root)?;

    let team_id = config
        .team_id
        .as_ref()
        .ok_or_else(|| {
            anyhow::anyhow!("No team configured. Run `cas cloud team set <uuid>` first.")
        })?
        .clone();

    let canonical_id = crate::cloud::resolve_canonical_id_for_sync(cas_root)
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;

    let token = config
        .token
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Not logged in. Run 'cas login' first."))?
        .clone();

    let theme = ActiveTheme::default();
    let prev_lines = if !cli.json {
        let spinner = Spinner::new("Pulling team memories...");
        render_inline_view(&spinner, &theme)?
    } else {
        0u16
    };

    // Step 1: Find the project UUID by listing team projects
    let projects_url = format!("{}/api/teams/{}/projects", config.endpoint, team_id);
    let projects_resp = ureq::get(&projects_url)
        .set("Authorization", &format!("Bearer {token}"))
        .timeout(Duration::from_secs(30))
        .call();

    let projects_body: TeamProjectsResponse = match projects_resp {
        Ok(resp) => resp.into_json()?,
        Err(ureq::Error::Status(401, _)) => {
            if prev_lines > 0 {
                clear_inline(prev_lines)?;
            }
            anyhow::bail!("Session expired. Run `cas login` to re-authenticate.");
        }
        Err(ureq::Error::Status(403, _)) => {
            if prev_lines > 0 {
                clear_inline(prev_lines)?;
            }
            anyhow::bail!("You're not a member of this team.");
        }
        Err(e) => {
            if prev_lines > 0 {
                clear_inline(prev_lines)?;
            }
            anyhow::bail!("Failed to list team projects: {e}");
        }
    };

    let project = projects_body
        .projects
        .iter()
        .find(|p| project_ids_match(&p.canonical_id, &canonical_id));

    let project_uuid = match project {
        Some(p) => p.id.clone(),
        None => {
            if prev_lines > 0 {
                clear_inline(prev_lines)?;
            }
            // cas-c117: the old wording ("run `cas cloud sync` to register
            // it") was circular — the user reaches this line precisely after
            // a green sync. Sync now registers the project or fails loudly,
            // so the only remaining explanation is a bucket mismatch: name
            // the ids involved instead of repeating the instruction.
            anyhow::bail!(
                "Project '{canonical_id}' is not registered with team {team_id} on {}. \
                 `cas cloud sync` registers it (and now fails loudly if the server refuses), \
                 so if a sync just succeeded this project is most likely pinned to a different \
                 bucket than the team's. Compare `cas cloud team show` with `cas cloud projects` \
                 and pin the right one with `cas cloud project set <canonical-id>`.",
                config.endpoint
            );
        }
    };

    // Step 2: Fetch team memories for this project
    let mut memories_url = format!(
        "{}/api/teams/{}/projects/{}/memories",
        config.endpoint, team_id, project_uuid
    );

    if !args.full {
        if let Some(since) = config.get_team_memory_sync(&canonical_id) {
            memories_url = format!("{memories_url}?since={since}");
        }
    }

    let memories_resp = ureq::get(&memories_url)
        .set("Authorization", &format!("Bearer {token}"))
        .timeout(Duration::from_secs(60))
        .call();

    let body: TeamMemoriesResponse = match memories_resp {
        Ok(resp) => resp.into_json()?,
        Err(ureq::Error::Status(401, _)) => {
            if prev_lines > 0 {
                clear_inline(prev_lines)?;
            }
            anyhow::bail!("Session expired. Run `cas login` to re-authenticate.");
        }
        Err(ureq::Error::Status(403, _)) => {
            if prev_lines > 0 {
                clear_inline(prev_lines)?;
            }
            anyhow::bail!("You're not a member of this team.");
        }
        Err(ureq::Error::Status(404, _)) => {
            if prev_lines > 0 {
                clear_inline(prev_lines)?;
            }
            anyhow::bail!(
                "Project not found in this team (project_not_found). Run `cas cloud sync` to register this project."
            );
        }
        Err(e) => {
            if prev_lines > 0 {
                clear_inline(prev_lines)?;
            }
            anyhow::bail!("Failed to fetch team memories: {e}");
        }
    };

    let entry_count = body.memories.entries.len();
    let rule_count = body.memories.rules.len();
    let skill_count = body.memories.skills.len();
    let contributor_count = body.contributors.len();

    // Dry run: just show counts
    if args.dry_run {
        if prev_lines > 0 {
            clear_inline(prev_lines)?;
        }

        if cli.json {
            println!(
                "{}",
                serde_json::json!({
                    "dry_run": true,
                    "entries": entry_count,
                    "rules": rule_count,
                    "skills": skill_count,
                    "contributors": contributor_count,
                })
            );
        } else {
            let mut out = io::stdout();
            let mut fmt = Formatter::stdout(&mut out, theme);
            fmt.write_accent("  \u{2192} ")?;
            fmt.write_raw(&format!(
                "Would pull: {} entries, {} rules, {} skills from {} contributors",
                entry_count, rule_count, skill_count, contributor_count
            ))?;
            fmt.newline()?;
        }
        return Ok(());
    }

    // Check if there's anything to merge
    if entry_count == 0 && rule_count == 0 && skill_count == 0 {
        if prev_lines > 0 {
            clear_inline(prev_lines)?;
        }
        if cli.json {
            println!(r#"{{"status":"ok","message":"up_to_date"}}"#);
        } else {
            let mut out = io::stdout();
            let mut fmt = Formatter::stdout(&mut out, theme);
            let success_color = fmt.theme().palette.status_success;
            fmt.write_colored("  \u{2713} ", success_color)?;
            fmt.write_raw("Team memories are up to date.")?;
            fmt.newline()?;
        }
        return Ok(());
    }

    // Merge into local stores using LWW.
    // cas-7fbb: apply remote team memories without re-enqueueing to SyncQueue.
    let store = open_store_local(cas_root)?;
    let rule_store = open_rule_store_local(cas_root)?;
    let skill_store = open_skill_store_local(cas_root)?;

    let mut entries_merged = 0usize;
    let mut entries_skipped = 0usize;
    let mut rules_merged = 0usize;
    let mut rules_skipped = 0usize;
    let mut skills_merged = 0usize;
    let mut skills_skipped = 0usize;

    // Merge entries (LWW by last_accessed or created)
    for entry in body.memories.entries {
        match store.get(&entry.id) {
            Ok(local) => {
                let local_time = local.last_accessed.unwrap_or(local.created);
                let remote_time = entry.last_accessed.unwrap_or(entry.created);
                if remote_time > local_time {
                    store.update(&entry)?;
                    entries_merged += 1;
                } else {
                    entries_skipped += 1;
                }
            }
            Err(_) => {
                store.add(&entry)?;
                entries_merged += 1;
            }
        }
    }

    // Merge rules (LWW by last_accessed or created)
    for rule in body.memories.rules {
        match rule_store.get(&rule.id) {
            Ok(local) => {
                let local_time = local.last_accessed.unwrap_or(local.created);
                let remote_time = rule.last_accessed.unwrap_or(rule.created);
                if remote_time > local_time {
                    rule_store.update(&rule)?;
                    rules_merged += 1;
                } else {
                    rules_skipped += 1;
                }
            }
            Err(_) => {
                rule_store.add(&rule)?;
                rules_merged += 1;
            }
        }
    }

    // Merge skills (LWW by updated_at)
    for skill in body.memories.skills {
        match skill_store.get(&skill.id) {
            Ok(local) => {
                if skill.updated_at > local.updated_at {
                    skill_store.update(&skill)?;
                    skills_merged += 1;
                } else {
                    skills_skipped += 1;
                }
            }
            Err(_) => {
                skill_store.add(&skill)?;
                skills_merged += 1;
            }
        }
    }

    // Save sync timestamp
    if let Some(pulled_at) = &body.pulled_at {
        config.set_team_memory_sync(&canonical_id, pulled_at);
        config.save_to_cas_dir(cas_root)?;
    }

    if prev_lines > 0 {
        clear_inline(prev_lines)?;
    }

    if cli.json {
        println!(
            "{}",
            serde_json::json!({
                "status": "ok",
                "entries": { "merged": entries_merged, "skipped": entries_skipped },
                "rules": { "merged": rules_merged, "skipped": rules_skipped },
                "skills": { "merged": skills_merged, "skipped": skills_skipped },
                "contributors": contributor_count,
            })
        );
    } else {
        let mut out = io::stdout();
        let mut fmt = Formatter::stdout(&mut out, theme);
        fmt.success("Team memories synced")?;
        if entries_merged > 0 {
            fmt.write_raw(&format!("    {} entries merged", entries_merged))?;
            fmt.newline()?;
        }
        if rules_merged > 0 {
            fmt.write_raw(&format!("    {} rules merged", rules_merged))?;
            fmt.newline()?;
        }
        if skills_merged > 0 {
            fmt.write_raw(&format!("    {} skills merged", skills_merged))?;
            fmt.newline()?;
        }
        if entries_skipped + rules_skipped + skills_skipped > 0 {
            fmt.write_muted(&format!(
                "    {} skipped (local newer)",
                entries_skipped + rules_skipped + skills_skipped
            ))?;
            fmt.newline()?;
        }
    }

    Ok(())
}
