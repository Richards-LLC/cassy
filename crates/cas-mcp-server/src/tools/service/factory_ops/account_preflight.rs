//! Account, config-dir and hosted-route preflight run before a worker spawn.

use super::*;

pub(super) const OPENCODE_PREFLIGHT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Validate every OpenCode selector before it reaches the spawn queue. A local
/// one needs its server up, never a hosted key.
pub(super) fn preflight_opencode_specs(specs: &[cas_mux::WorkerSpec]) -> Result<(), String> {
    let mut selectors = std::collections::BTreeSet::new();
    let mut flags_checked = false;
    for spec in specs {
        if spec.cli != cas_mux::SupervisorCli::OpenCode {
            continue;
        }
        // Ahead of the receipt gate, which would call a broken upgrade
        // "pending conformance".
        if !std::mem::replace(&mut flags_checked, true) {
            cas_mux::check_opencode_install()?;
        }
        let Some(model) = spec.model.as_deref() else {
            continue;
        };
        let claim = require_supported_selector(model, None)?;
        let identity = claim.serving_identity;
        match claim.route {
            OpenCodeRoute::HostedTokenPlan | OpenCodeRoute::HostedPayg => {
                selectors.insert(model.to_string());
            }
            OpenCodeRoute::Local => {
                preflight_local_endpoint(&identity.endpoint, &identity.model, OPENCODE_PREFLIGHT_TIMEOUT)?;
            }
            OpenCodeRoute::Hosted => {
                return Err(
                    "legacy OpenCode hosted route cannot pass the support-claim gate".to_string(),
                );
            }
        }
    }
    for selector in selectors {
        preflight_hosted_from_env(&selector, OPENCODE_PREFLIGHT_TIMEOUT)?;
    }
    Ok(())
}

/// Whether this harness has account-directory plumbing at all.
///
/// Claude scopes accounts with `CLAUDE_CONFIG_DIR`, Codex with `CODEX_HOME`
/// (cas-9cc3). Grok has no equivalent yet, so a config_dir aimed at a grok
/// worker is reported rather than silently dropped.
pub(super) fn account_dir_supported(cli: cas_mux::SupervisorCli) -> bool {
    matches!(
        cli,
        cas_mux::SupervisorCli::Claude | cas_mux::SupervisorCli::Codex
    )
}

/// The requesting supervisor's own account directory for this harness.
///
/// Provider-aware on purpose: applying a Claude supervisor's
/// `CLAUDE_CONFIG_DIR` to a codex worker would point `CODEX_HOME` at a
/// `.claude-*` directory, which is worse than no selection at all.
pub(super) fn requester_account_dir(cli: cas_mux::SupervisorCli) -> Option<String> {
    match cli {
        cas_mux::SupervisorCli::Claude => std::env::var("CLAUDE_CONFIG_DIR").ok(),
        cas_mux::SupervisorCli::Codex => std::env::var("CODEX_HOME").ok().filter(|value| !value.is_empty()),
        _ => None,
    }
}

/// The requesting supervisor's independent Claude secure-storage selector.
/// This is intentionally captured separately from `CLAUDE_CONFIG_DIR`: an
/// operator may select a config profile while retaining a credential store
/// elsewhere, and unset/empty/set must survive the queue boundary distinctly.
pub(super) fn requester_secure_storage_dir(cli: cas_mux::SupervisorCli) -> Option<String> {
    match cli {
        cas_mux::SupervisorCli::Claude => std::env::var("CLAUDE_SECURESTORAGE_CONFIG_DIR").ok(),
        _ => None,
    }
}

/// Resolve and validate an explicit Claude config directory before its spawn
/// request reaches the daemon.  A partial profile otherwise starts a PTY that
/// cannot load Cassy' worker contract, then fails sixty seconds later with no
/// actionable cause (GH #270).
pub(super) fn preflight_claude_config_dir(raw: &str) -> Result<(), String> {
    preflight_claude_config_dir_with(raw, cfg!(target_os = "macos"), |service| {
        let budget = std::time::Duration::from_secs(2);
        let mut command = crate::bounded_process::Command::new("/usr/bin/security");
        // Metadata only: never request, expose or copy the stored password.
        command.args(["find-generic-password", "-s", service]);
        crate::bounded_process::run_command(
            &mut command,
            crate::bounded_process::Deadline::after(budget),
            budget,
        )
        .is_ok_and(|output| output.status.success())
    })
}

// The platform credential store is the external boundary; temp-dir tests never
// consult a developer's Keychain, even when run on macOS.
pub(super) fn preflight_claude_config_dir_with(
    raw: &str,
    macos: bool,
    keychain_item_exists: impl Fn(&str) -> bool,
) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("config_dir is empty; expected a Claude configuration directory".to_string());
    }
    let selector = cas_pty::expand_claude_selector(trimmed);
    let path = std::path::Path::new(&selector);
    let settings_error = |error: &dyn std::fmt::Display| {
        format!("config_dir preflight failed: missing or unreadable settings.json: {error}")
    };
    match std::fs::read_to_string(path.join("settings.json")) {
        Ok(contents) => {
            serde_json::from_str::<serde_json::Value>(&contents)
                .map_err(|error| settings_error(&error))?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(settings_error(&error)),
    }
    if macos {
        let service = claude_profile_keychain_service(&selector);
        if !keychain_item_exists(&service)
            && !std::fs::File::open(path.join(".credentials.json"))
                .is_ok_and(|file| file.metadata().is_ok_and(|metadata| metadata.is_file()))
        {
            return Err(format!(
                "config_dir preflight failed: missing or unreadable Claude Keychain credentials (service {service})"
            ));
        }
    } else {
        std::fs::File::open(path.join(".credentials.json")).map_err(|error| {
            format!("config_dir preflight failed: missing or unreadable .credentials.json: {error}")
        })?;
    }
    for name in ["agents", "skills"] {
        let candidate = path.join(name);
        let resolved = candidate.canonicalize().map_err(|error| {
            format!("config_dir preflight failed: missing or unresolved {name}: {error}")
        })?;
        if !resolved.is_dir() {
            return Err(format!(
                "config_dir preflight failed: {name} must resolve to a directory"
            ));
        }
    }
    Ok(())
}

/// Claude Code 2.1.312's HW(): an explicit config selector scopes the
/// credentials service by the first eight SHA-256 hex digits of its NFC text.
/// Do not canonicalize: symlink spellings select distinct credential stores.
/// This gate only receives explicit config_dir values; unscoped accounts do
/// not enter it. cas-pty binds explicit profiles to the same storage selector.
pub(super) fn claude_profile_keychain_service(config_dir: &str) -> String {
    use sha2::{Digest, Sha256};
    use unicode_normalization::UnicodeNormalization;

    let normalized: String = config_dir.nfc().collect();
    let hash = format!("{:x}", Sha256::digest(normalized.as_bytes()));
    format!("Claude Code-credentials-{}", &hash[..8])
}

/// Resolve and validate an explicit Codex account directory (a `CODEX_HOME`
/// override) before its spawn request reaches the daemon (cas-4a5e).
///
/// The Codex analog of [`preflight_claude_config_dir`], but deliberately a
/// SEPARATE, harder failure than [`cas_factory::apply_codex_fallback`]'s
/// generic "codex isn't available anywhere, fall back to claude" path: an
/// explicit `config_dir` is the caller naming ONE specific account, not
/// asking "is codex usable at all" — a typo'd or wrong directory must fail
/// here, by name, rather than being silently absorbed into a rewrite to
/// `claude`. Before this existed, that silent rewrite is exactly how the
/// original incident produced a triply misleading error: a codex account
/// directory surviving onto a claude-rewritten spec, checked by
/// [`preflight_claude_config_dir`] against files (`settings.json`,
/// `.credentials.json`) a codex directory never has — wrong provider, wrong
/// file, wrong cause. Once the CLI is confirmed installed, call this before
/// account-dependent fallback so a bad explicit directory is rejected
/// outright instead of ever reaching that rewrite.
///
/// Only checks `auth.json` directly under the (tilde-expanded) directory —
/// the `CODEX_HOME` layout `push_codex_home_env` (cas-pty) actually spawns
/// with, NOT the `~/.codex` default-home layout.
pub fn preflight_codex_config_dir(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("config_dir is empty; expected a Codex CODEX_HOME directory".to_string());
    }
    let path = trimmed.strip_prefix('~').map_or_else(
        || std::path::PathBuf::from(trimmed),
        |suffix| {
            dirs::home_dir()
                .map(|home| home.join(suffix.trim_start_matches('/')))
                .unwrap_or_else(|| std::path::PathBuf::from(trimmed))
        },
    );
    let auth_path = path.join("auth.json");
    // `File::open` on a plain directory succeeds on Linux (you can open a
    // directory fd read-only) — an explicit `is_file()` metadata check is
    // required here, matching `codex_auth_present_at`'s probe semantics, or
    // a directory literally named `auth.json` would misread as "logged in".
    match std::fs::metadata(&auth_path) {
        Ok(meta) if meta.is_file() => Ok(()),
        Ok(_) => Err(format!(
            "config_dir preflight failed: {} exists but is not a file (expected Codex's auth.json)",
            auth_path.display()
        )),
        Err(error) => Err(format!(
            "config_dir preflight failed: missing or unreadable auth.json at {}: {error} \
             (expected a Codex CODEX_HOME directory — run `codex login` under this \
             CODEX_HOME, or check for a typo in config_dir)",
            auth_path.display()
        )),
    }
}

/// Bound on the account probes run before a spawn cuts a worktree. Two
/// harnesses at two seconds each is the worst case, and a spawn that waits
/// that long still beats a worker that heartbeats for half an hour without
/// ever taking a turn.
pub(super) const ACCOUNT_PREFLIGHT_BUDGET: std::time::Duration = std::time::Duration::from_secs(5);

/// Refuse a spawn whose harness account is logged out, before any worktree is
/// cut (cas-8a55).
///
/// `preflight_codex_config_dir` proves an `auth.json` exists; it cannot prove
/// the credential inside it still works. In the incident this exists for the
/// file was present and the refresh token behind it had been revoked, so four
/// worktrees were cut, four workers registered, and every first turn died in
/// about a second.
///
/// Codex uses its default home when no explicit or captured account is set.
/// Only an absent default or affirmative `Unavailable` refuses. `Unknown` — no CLI on PATH, a
/// probe that timed out, a harness with no account plumbing — must not block a
/// spawn: a preflight that fails closed on its own unreliability would ground
/// the factory over a slow binary.
pub fn preflight_account_auth(specs: &[cas_mux::WorkerSpec]) -> Result<(), String> {
    // cas-c8de: the account probes and the codex version probe share one
    // budget, so the whole preflight stays within it.
    let deadline = crate::bounded_process::Deadline::after(ACCOUNT_PREFLIGHT_BUDGET);
    let default_codex_home = dirs::home_dir().map(|home| home.join(".codex"));
    let needs_default = specs.iter().any(|spec| {
        spec.cli == cas_mux::SupervisorCli::Codex
            && spec
                .config_dir
                .as_deref()
                .filter(|dir| !dir.trim().is_empty())
                .is_none()
            && spec
                .requester_config_dir
                .as_deref()
                .filter(|dir| !dir.trim().is_empty())
                .is_none()
    });
    let mut default_evidence = None;
    let default_problem = if !needs_default { None } else {
        match default_codex_home.as_deref() {
            None => Some("the default Codex home cannot be resolved because HOME is unavailable".to_string()),
            Some(home) => match std::fs::metadata(home) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound =>
                    Some(format!("the default Codex home {} is missing; no account was selected", home.display())),
                Err(error) => Some(format!("the default Codex home {} is unreadable: {error}", home.display())),
                Ok(metadata) if !metadata.is_dir() => Some(format!("the default Codex home {} is not a directory", home.display())),
                Ok(_) => match home.to_str() {
                    None => Some("the default Codex home path is not valid UTF-8".to_string()),
                    Some(path) => {
                        let evidence = crate::capability::probe_account_auth(cas_mux::SupervisorCli::Codex, Some(path), deadline);
                        let problem = (evidence.availability == cas_factory::CapabilityAvailability::Unavailable)
                            .then(|| format!("the default Codex home {} is logged out: {}", home.display(),
                                evidence.reason.as_deref().unwrap_or("Codex reports no authenticated account")));
                        default_evidence = Some(evidence);
                        problem
                    }
                },
            },
        }
    };
    if let Some(problem) = default_problem {
        // The default home is already the implicit worker launch target. A
        // named account must still be selected by the caller when that default
        // is absent or logged out; Unknown retains the existing probe policy.
        // Capability can aggregate accounts; a worker must use one account
        // chosen by its caller. Never silently select a different login.
        let homes =
            dirs::home_dir().and_then(|home| crate::accounts::codex_homes(&home, None).ok());
        let logged_in = homes.map(|homes| {
            homes
                .into_iter()
                .filter(|home| {
                    home.to_str().is_some_and(|home| {
                        crate::capability::probe_account_auth(
                            cas_mux::SupervisorCli::Codex,
                            Some(home),
                            deadline,
                        )
                        .availability
                            == cas_factory::CapabilityAvailability::Available
                    })
                })
                .map(|home| home.display().to_string())
                .collect::<Vec<_>>()
        });
        let accounts = match logged_in {
            Some(homes) if !homes.is_empty() => homes.join(", "),
            Some(_) => "none confirmed; run `codex login` under the intended CODEX_HOME".into(),
            None => "account registry unreadable".into(),
        };
        return Err(format!(
            "spawn refused: {problem}. Pass config_dir with the intended CODEX_HOME, \
             or set the project worker config_dir in .cas/config.toml ([factory.defaults] or [[factory.workers]]) \
             for hub/Commander spawns. Registered logged-in Codex homes: {accounts}. \
             No worktree was created and no task was assigned."
        ));
    }
    preflight_account_auth_with(
        specs,
        |cli, account_dir| {
            if cli == cas_mux::SupervisorCli::Codex && account_dir.is_none()
                && let Some(evidence) = default_evidence.as_ref() { return evidence.clone(); }
            crate::capability::probe_account_auth(cli, account_dir, deadline)
        },
        || installed_codex_version(deadline),
    )?;
    preflight_codex_exec_host(specs, deadline)
}

/// GH #1870: a logged-in account still cannot run a command when Codex's
/// shell-execution host never starts. Refused as its own failure, so it never
/// reads as a login problem.
pub(super) fn preflight_codex_exec_host(
    specs: &[cas_mux::WorkerSpec],
    deadline: crate::bounded_process::Deadline,
) -> Result<(), String> {
    if !specs.iter().any(|spec| spec.cli == cas_mux::SupervisorCli::Codex) {
        return Ok(());
    }
    let host = crate::capability::probe_codex_exec_host(deadline);
    if host.availability != cas_factory::CapabilityAvailability::Unavailable {
        return Ok(());
    }
    Err(format!(
        "spawn refused: Codex shell execution is unavailable — {}. {} \
         No worktree was created and no task was assigned.",
        host.reason.unwrap_or_default(),
        host.remediation.unwrap_or_default(),
    ))
}

/// Probe-injected core of [`preflight_account_auth`], so the refusal policy is
/// testable without a CLI on PATH.
pub(super) fn preflight_account_auth_with(
    specs: &[cas_mux::WorkerSpec],
    probe: impl Fn(cas_mux::SupervisorCli, Option<&str>) -> cas_factory::CapabilityEvidence,
    codex_version: impl Fn() -> Option<String>,
) -> Result<(), String> {
    let mut seen: std::collections::BTreeSet<(cas_mux::SupervisorCli, Option<String>)> =
        std::collections::BTreeSet::new();
    for spec in specs {
        if !account_dir_supported(spec.cli) {
            continue;
        }
        // The account a worker will actually use: its own override first, the
        // requesting supervisor's captured account otherwise.
        let account_dir = spec
            .config_dir
            .clone()
            .or_else(|| spec.requester_config_dir.clone())
            .map(|dir| dir.trim().to_string())
            .filter(|dir| !dir.is_empty());
        if !seen.insert((spec.cli, account_dir.clone())) {
            continue;
        }
        let evidence = probe(spec.cli, account_dir.as_deref());
        if evidence.availability != cas_factory::CapabilityAvailability::Unavailable {
            continue;
        }
        let account = account_dir
            .as_deref()
            .map_or_else(|| default_account_label(spec.cli), str::to_string);
        let reason = evidence
            .reason
            .unwrap_or_else(|| "the account probe reported it unavailable".to_string());
        return Err(format!(
            "spawn refused: the {} account at {account} is not usable — {reason}. {} \
             No worktree was created and no task was assigned.",
            spec.cli.backend().name(),
            crate::factory_auth_health::auth_failure_remedy(spec.cli, account_dir.as_deref()),
        ));
    }
    preflight_codex_model_support(specs, chrono::Utc::now(), &codex_version)
}

/// Refuse a Codex spawn whose target account cannot run its model, before any
/// worktree is cut (cas-5e3c, GH #1130).
///
/// A ChatGPT-account Codex rejects models outside its catalogue with a 400 on
/// every turn, while the worker keeps heartbeating. The lane registry cannot
/// know which account a spawn targets, so the check reads that account's own
/// `models_cache.json`. Only an affirmative absence from a fresh catalogue
/// refuses; a missing or stale catalogue is not evidence.
pub(super) fn preflight_codex_model_support(
    specs: &[cas_mux::WorkerSpec],
    now: chrono::DateTime<chrono::Utc>,
    codex_version: &dyn Fn() -> Option<String>,
) -> Result<(), String> {
    use crate::factory_auth_health::{CodexModelSupport, codex_account_model_support};
    let mut seen = std::collections::BTreeSet::new();
    // cas-49d3: the codex that will run the worker, judged against the
    // catalogue. cas-c8de: probed at most once, and only when a catalogue
    // would otherwise refuse.
    let installed_codex: std::cell::OnceCell<Option<String>> = std::cell::OnceCell::new();
    let installed = || installed_codex.get_or_init(codex_version).clone();
    for spec in specs {
        if spec.cli != cas_mux::SupervisorCli::Codex {
            continue;
        }
        let Some(model) = spec.model.as_deref().map(str::trim).filter(|m| !m.is_empty()) else {
            continue;
        };
        let account_dir = spec
            .config_dir
            .clone()
            .or_else(|| spec.requester_config_dir.clone())
            .map(|dir| dir.trim().to_string())
            .filter(|dir| !dir.is_empty());
        if !seen.insert((account_dir.clone(), model.to_string())) {
            continue;
        }
        let Some(home) = codex_home_path(account_dir.as_deref()) else {
            continue;
        };
        if let CodexModelSupport::Unsupported { catalog, listed } =
            codex_account_model_support(&home, model, now, &installed)
        {
            let account = account_dir
                .as_deref()
                .map_or_else(|| default_account_label(spec.cli), str::to_string);
            return Err(format!(
                "spawn refused: the codex account at {account} is a ChatGPT account whose model catalogue ({}) \
                 does not list '{model}', so every turn would fail with \"model is not supported when using Codex \
                 with a ChatGPT account\". Listed: {}. {} If you did not ask for this model, change llm.worker.model or \
                 factory.defaults.model. No worktree was created and no task was assigned.",
                catalog.display(),
                listed.join(", "),
                crate::factory_auth_health::model_refusal_remedy(account_dir.as_deref()),
            ));
        }
    }
    Ok(())
}

/// cas-3857: move each Codex slot whose model is only the registry default
/// (`registry_model[slot]`) to the first registry fallback model its account's
/// catalogue can run, returning one notice per move. A slot the catalogue
/// rules out entirely keeps its model, so the preflight still refuses it; an
/// explicit or configured model is never touched.
pub(super) fn fall_back_registry_codex_models(
    specs: &mut [cas_mux::WorkerSpec],
    registry_model: &[bool],
    now: chrono::DateTime<chrono::Utc>,
    codex_version: &dyn Fn() -> Option<String>,
) -> Vec<String> {
    let installed_codex: std::cell::OnceCell<Option<String>> = std::cell::OnceCell::new();
    let installed = || installed_codex.get_or_init(codex_version).clone();
    let mut notices = Vec::new();
    for (slot, spec) in specs.iter_mut().enumerate() {
        if spec.cli != cas_mux::SupervisorCli::Codex || !registry_model.get(slot).copied().unwrap_or(false) {
            continue;
        }
        let Some(model) = spec.model.clone() else { continue };
        let account_dir = spec.config_dir.as_deref().or(spec.requester_config_dir.as_deref());
        let Some(home) = codex_home_path(account_dir.map(str::trim).filter(|dir| !dir.is_empty())) else { continue };
        if let Some(fallback) = crate::factory_auth_health::codex_model_for_account(&home, &model, now, &installed)
            && !fallback.eq_ignore_ascii_case(&model)
        {
            notices.push(format!(
                "slot {}: the codex account at {} does not list registry default {model}; using {fallback}",
                slot + 1,
                home.display(),
            ));
            spec.model = Some(fallback);
        }
    }
    notices
}

/// What to call the account when the caller named no directory.
pub(super) fn default_account_label(cli: cas_mux::SupervisorCli) -> String {
    match cli {
        cas_mux::SupervisorCli::Codex => "the default CODEX_HOME (~/.codex)".to_string(),
        cas_mux::SupervisorCli::Claude => "the default Claude configuration directory".to_string(),
        other => format!("the default {} account", other.backend().name()),
    }
}
