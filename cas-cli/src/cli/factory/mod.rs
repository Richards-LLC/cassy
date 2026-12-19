//! Factory session management
//!
//! Spawns a native terminal multiplexer TUI with:
//! - Director (native panel) - monitors events, displays tasks/agents/activity
//! - Supervisor - plans epics, assigns tasks, handles merges
//! - Workers - execute tasks (read-only, inject only)

mod args;
mod ci_watch_dry_run;
mod cloud_attach;
mod daemon;
mod doctor;
mod gc;
pub(crate) mod crown;
pub(crate) mod hold;
mod lifecycle;
pub(crate) mod parity;
pub(crate) mod probe_comm;
mod queries;
pub(crate) mod reexec;
mod remote_attach;
#[cfg(test)]
mod session_tests;
// cas-728b: pub(crate) (not private) so the director's stall-detection
// confirmation step (ui/factory/director/events.rs) can call
// resolve_worker/transcript_mtime_age directly — the same transcript-mtime
// liveness signal `cas factory is-wedged` reads (cas-4513).
pub(crate) mod wedged;
mod worktree_ops;

use crate::cli::Cli;
use crate::config::Config;
use crate::orchestration::names::generate_unique;
use crate::ui::factory::{
    FactoryConfig, NotifyBackend, NotifyConfig, attach, find_session_for_project,
    generate_session_name,
};
use crate::worktree::GitOperations;
use anyhow::{Result, bail};
use cas_factory::routing::{CapabilitySnapshot, validate_lane_request};
use cas_factory::spec_resolver::{ConfigSources, resolve_specs, resolve_supervisor_spec};
use std::io::IsTerminal;

pub use args::{AttachArgs, FactoryArgs, FactoryCommands, FactoryGcCommands, KillAllArgs, KillArgs};
pub use lifecycle::{execute_kill, execute_kill_all};
pub(crate) use lifecycle::{EndSessionOutcome, end_supervisor_session};
#[cfg(test)]
pub(crate) use lifecycle::end_session_by_name;
pub use queries::execute_list;

/// Name the Codex account home at the last decision point before a factory
/// attaches or starts. The profile shortcut already announces it during early
/// environment setup, but keeping it next to the session choice prevents that
/// account fact from being separated from the prompt by preflight output.
fn codex_account_home_suffix(supervisor_cli: &str) -> String {
    if supervisor_cli != "codex" {
        return String::new();
    }
    let home = std::env::var_os("CODEX_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".codex")));
    home.map(|home| format!(" (Codex account home: {})", home.display()))
        .unwrap_or_default()
}

/// cas-0bf4: bridge the `[factory]` `cargo_build_jobs` + `nice_cargo` config
/// knobs into process env so that worker PTY spawns (see `cas-pty`
/// `PtyConfig::{claude,codex}`) read them.
///
/// This runs from `cli::run` *before* `initialize_telemetry()` spawns its
/// background PostHog thread. That is load-bearing: `std::env::set_var`
/// in a multi-threaded process is undefined behaviour (Rust edition 2024
/// gated it behind `unsafe` precisely for this reason). Keep the call
/// site single-threaded.
///
/// Shell-level overrides already present in the parent env always win:
/// `CAS_FACTORY_CARGO_BUILD_JOBS=<N>` and `CAS_FACTORY_NICE_WORKER=1`.
/// Case-insensitive `"auto"` matches pass through to the cas-pty
/// auto-compute path.
pub fn apply_resource_contention_env(cas_root: Option<&std::path::Path>) {
    // cas-c614: enforce the single-thread SAFETY precondition at runtime so a
    // future refactor that relocates this call (e.g. into a daemon fork path
    // that is already multi-threaded) cannot silently re-introduce UB.
    //
    // Two layers of defence:
    //   1. `ENV_BRIDGE_INVOKED` hard-fails on the SECOND call, regardless of
    //      build profile. Two call sites both running after thread-spawn is
    //      the exact failure mode the task description warns about.
    //   2. `debug_assert!` on the Linux thread count catches the regression
    //      under `cargo test` / debug builds without paying a release-build
    //      /proc/self/stat read on every startup.
    if ENV_BRIDGE_INVOKED.set(()).is_err() {
        panic!(
            "apply_resource_contention_env called more than once; the second \
             call would std::env::set_var from a potentially multi-threaded \
             context (UB per Rust 2024). See cas-c614 / cas-0bf4."
        );
    }
    debug_assert!(
        check_single_threaded_precondition().is_ok(),
        "apply_resource_contention_env invoked post-thread-spawn; \
         std::env::set_var is UB in a multi-threaded process (Rust 2024). \
         See cas-c614 / cas-0bf4."
    );

    let Some(cas_root) = cas_root else {
        return;
    };
    let Ok(cfg) = Config::load(cas_root) else {
        return;
    };
    let pairs = resource_contention_env(&cfg.factory(), |name| std::env::var(name).is_ok());
    // SAFETY: caller (cli::run) invokes this before the telemetry thread is
    // spawned, so the process is still single-threaded. That is the whole
    // reason this function exists as a separate entry point rather than
    // living inline in `factory::execute`. The guards above enforce the
    // invariant at runtime — see cas-c614.
    unsafe {
        for (name, value) in pairs {
            std::env::set_var(name, value);
        }
    }
}

/// The build-knob variables [`apply_resource_contention_env`] exports for
/// `factory`, skipping any `is_set` reports present. cas-31ec: these are
/// operator build knobs, not agent identity; the operator-only launch gate
/// must not read them as an agent marker.
pub(crate) fn resource_contention_env(
    factory: &crate::config::FactoryConfig,
    is_set: impl Fn(&str) -> bool,
) -> Vec<(&'static str, String)> {
    let mut pairs = Vec::new();
    let trimmed = factory.cargo_build_jobs.trim();
    if !is_set("CAS_FACTORY_CARGO_BUILD_JOBS")
        && !trimmed.is_empty()
        && !trimmed.eq_ignore_ascii_case("auto")
    {
        pairs.push(("CAS_FACTORY_CARGO_BUILD_JOBS", trimmed.to_string()));
    }
    if !is_set("CAS_FACTORY_NICE_WORKER") && factory.nice_cargo {
        pairs.push(("CAS_FACTORY_NICE_WORKER", "1".to_string()));
    }
    // Shell/exec output cap for every Claude and Codex pane; cas-pty reads it
    // when it builds each launch. 0 exports nothing, so the harness keeps its
    // own default.
    if !is_set(cas_pty::TOOL_OUTPUT_TOKENS_ENV) && factory.tool_output_tokens > 0 {
        pairs.push((
            cas_pty::TOOL_OUTPUT_TOKENS_ENV,
            factory.tool_output_tokens.to_string(),
        ));
    }
    pairs
}

/// cas-c614: detection result for the `apply_resource_contention_env`
/// single-thread precondition check. `Ok(())` means the precondition holds
/// (or could not be proven to fail on this platform); `Err(count)` means we
/// observed >1 OS threads before the env-mutation call.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PreconditionError {
    /// /proc/self/stat reported `num_threads` > 1.
    ThreadsAlreadySpawned { count: u32 },
}

/// Guard latch preventing a second call to `apply_resource_contention_env`.
/// Separate from thread-count detection: it catches the "two code paths both
/// invoke the bridge, one of them after thread-spawn" failure mode even on
/// platforms where `current_num_threads` returns `None`.
static ENV_BRIDGE_INVOKED: std::sync::OnceLock<()> = std::sync::OnceLock::new();

/// Returns `Ok(())` when the process appears single-threaded (or the thread
/// count cannot be determined — fail-open on non-Linux). Returns
/// `Err(PreconditionError::ThreadsAlreadySpawned{..})` when a `/proc/self/stat`
/// read shows `num_threads` > 1.
///
/// Linux-only: on macOS / BSD / Windows we return `Ok(())` because there is
/// no equally cheap thread-count probe; the guard still catches bugs on the
/// primary developer + CI platform (Linux), which is the platform that
/// stamped the adversarial-review P0.
pub(crate) fn check_single_threaded_precondition() -> Result<(), PreconditionError> {
    match current_num_threads() {
        Some(n) if n > 1 => Err(PreconditionError::ThreadsAlreadySpawned { count: n }),
        _ => Ok(()),
    }
}

/// Reads `num_threads` from `/proc/self/stat` (field 20). Returns `None` on
/// non-Linux targets or when the file cannot be read/parsed — callers treat
/// `None` as "cannot prove a violation" and fall through.
#[cfg(target_os = "linux")]
fn current_num_threads() -> Option<u32> {
    let data = std::fs::read_to_string("/proc/self/stat").ok()?;
    parse_num_threads_from_proc_stat(&data)
}

#[cfg(not(target_os = "linux"))]
fn current_num_threads() -> Option<u32> {
    None
}

/// Parses the `num_threads` field from a `/proc/<pid>/stat` line.
///
/// /proc/<pid>/stat is a space-separated record where field 2 (`comm`) is
/// parenthesised and may itself contain spaces and parentheses. We split on
/// the **last** `)` so anything after is safely whitespace-delimited.
/// `num_threads` is field 20 in the overall record (4th after `comm`), which
/// is index 17 after the split since the trailing fields start at index 0 =
/// field 3 (`state`).
#[cfg(target_os = "linux")]
fn parse_num_threads_from_proc_stat(data: &str) -> Option<u32> {
    let after_comm = data.rsplit_once(')')?.1.trim_start();
    // Index map (0-based, relative to after_comm):
    //   0 -> field 3 (state)
    //   1 -> field 4 (ppid)
    //   ...
    //   17 -> field 20 (num_threads)
    after_comm.split_ascii_whitespace().nth(17)?.parse().ok()
}

/// cas-2567: the `--worker-cli` layer handed to the spec cascade. An explicit
/// flag, Claude included, overrides the config layers below it. Only an
/// implicit Claude (no flag, no config harness) leaves the slots to config.
pub(crate) fn worker_cli_cascade_flag(
    cli: cas_mux::SupervisorCli,
    explicit: bool,
) -> Option<cas_mux::SupervisorCli> {
    (explicit || cli != cas_mux::SupervisorCli::Claude).then_some(cli)
}

/// cas-2567: initial workers take the names their `--worker-spec` entries
/// give them. Without this a named spec still launched at its slot, but under
/// a generated name, so nothing addressed to the requested name reached it.
fn apply_worker_spec_names(
    worker_names: &mut [String],
    specs: &[cas_mux::WorkerSpec],
    supervisor_name: &str,
) -> Result<()> {
    for (slot, spec) in specs.iter().enumerate() {
        let Some(name) = spec
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
        else {
            continue;
        };
        if name == supervisor_name {
            bail!("--worker-spec name '{name}' is the supervisor's name");
        }
        if let Some(existing) = worker_names.get_mut(slot) {
            *existing = name.to_string();
        }
    }
    let mut seen = std::collections::HashSet::new();
    for name in worker_names.iter() {
        if !seen.insert(name.as_str()) {
            bail!("--worker-spec names must be unique; '{name}' is used twice");
        }
    }
    Ok(())
}

/// cas-dc08: the supervisor name (a worker host's own name replaces the
/// generated one) and the initial worker names that avoid it.
fn initial_fleet_names(
    minions: bool,
    count: usize,
    host_name: Option<&str>,
    names: &crate::factory_isolation::WorkerNameRegistry,
) -> (String, Vec<String>) {
    let generated = if minions {
        crate::orchestration::names::generate_minion_supervisor()
    } else {
        crate::orchestration::names::generate()
    };
    let supervisor = host_name.map(str::to_string).unwrap_or(generated);
    let workers = generate_worker_names(minions, count, &supervisor, names);
    (supervisor, workers)
}

/// cas-dc08 (N1): generated initial worker names skip the supervisor's name
/// and any that would share a registered worker's or a factory branch's
/// namespace.
fn generate_worker_names(
    minions: bool,
    count: usize,
    supervisor: &str,
    names: &crate::factory_isolation::WorkerNameRegistry,
) -> Vec<String> {
    let reject = |name: &str| name == supervisor || names.overlap(name).is_some();
    if minions {
        crate::orchestration::names::generate_minion_unique(count, &reject)
    } else {
        generate_unique(count, &reject)
    }
}

/// cas-dc08 (N1): every final initial worker name, after `--worker-spec`
/// names replace generated ones, stays clear of registered workers, factory
/// branches and the names launched beside it.
fn refuse_overlapping_worker_names(
    names: &mut crate::factory_isolation::WorkerNameRegistry,
    worker_names: &[String],
) -> Result<()> {
    for name in worker_names {
        if let Some(overlap) = names.overlap(name) {
            bail!("{overlap} No worker was launched.");
        }
        names.workers.push(name.clone());
    }
    Ok(())
}

/// Resolve direct-CLI workers through the same registry lane seam used by the
/// MCP `spawn_workers` request. Identity/account metadata is allowed to remain
/// per-worker, but recipe controls are rejected so lane fallback cannot be
/// silently combined with an explicit override.
fn resolve_lane_worker_specs(
    lane: &str,
    slots: usize,
    worker_names: &[String],
    worker_cli_explicit: bool,
    worker_spec_jsons: &[String],
    snapshot: &CapabilitySnapshot,
) -> Result<(Vec<cas_mux::WorkerSpec>, String)> {
    resolve_lane_worker_specs_with_quota(
        lane,
        slots,
        worker_names,
        worker_cli_explicit,
        worker_spec_jsons,
        snapshot,
        None,
        chrono::Utc::now(),
    )
}

/// Same as [`resolve_lane_worker_specs`], incorporating live Home Gateway
/// provider quota headroom for frontier lanes (`standard`/`heavy`) and
/// hub-catalogue evidence for gateway-routed Codex.
#[allow(clippy::too_many_arguments)]
fn resolve_lane_worker_specs_with_quota(
    lane: &str,
    slots: usize,
    worker_names: &[String],
    worker_cli_explicit: bool,
    worker_spec_jsons: &[String],
    snapshot: &CapabilitySnapshot,
    quota: Option<&crate::provider_quota::ProviderQuotaSnapshot>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(Vec<cas_mux::WorkerSpec>, String)> {
    if slots == 0 {
        bail!("lane spawn requires at least one worker slot");
    }
    if worker_spec_jsons.len() > slots {
        bail!(
            "--worker-spec has {} entries but this spawn has only {slots} worker slot(s)",
            worker_spec_jsons.len()
        );
    }
    validate_lane_request(lane, worker_cli_explicit, false, false)
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;

    let mut effective_snapshot = snapshot.clone();
    let (preferred, excluded) = crate::factory_auth_health::apply_frontier_quota_preference(
        lane,
        &mut effective_snapshot,
        quota,
        now,
    )
    .map_err(anyhow::Error::msg)?;
    let primary = cas_factory::resolve_lane_with_preference(
        lane,
        &CapabilitySnapshot::default(),
        &preferred,
        &excluded,
    )
    .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    let codex_uses_hub_catalogue = snapshot.availability.iter().any(|(identity, evidence)| {
        identity.harness == "codex"
            && evidence.reason.as_deref().is_some_and(|reason| {
                reason.starts_with(crate::factory_auth_health::HUB_CATALOGUE_EVIDENCE)
            })
    });
    let decision = if primary.spec.cli == cas_mux::SupervisorCli::Codex && !codex_uses_hub_catalogue
    {
        primary
    } else {
        cas_factory::resolve_lane_with_preference(lane, &effective_snapshot, &preferred, &excluded)
            .map_err(|error| anyhow::anyhow!(error.to_string()))?
    };
    let decisions: Vec<_> = (0..slots).map(|_| decision.clone()).collect();
    let recipe_id = decisions
        .first()
        .map(|decision| decision.recipe_id.clone())
        .unwrap_or_else(|| "none".to_string());
    let mut warnings = decisions
        .iter()
        .flat_map(|decision| decision.warnings.iter().cloned())
        .collect::<Vec<_>>();
    warnings.sort();
    warnings.dedup();
    let mut specs = decisions
        .into_iter()
        .enumerate()
        .map(|(slot, decision)| {
            let mut spec = decision.spec;
            if let Some(name) = worker_names.get(slot) {
                spec.name = Some(name.clone());
            }
            spec
        })
        .collect::<Vec<_>>();

    for (slot, json) in worker_spec_jsons.iter().enumerate() {
        let value: serde_json::Value = serde_json::from_str(json).map_err(|error| {
            anyhow::anyhow!("invalid --worker-spec JSON for lane mode: {error}")
        })?;
        let object = value.as_object().ok_or_else(|| {
            anyhow::anyhow!("invalid --worker-spec JSON: every entry must be an object")
        })?;
        let explicit_fields = ["cli", "model", "effort"]
            .into_iter()
            .filter(|field| object.get(*field).is_some_and(|value| !value.is_null()))
            .collect::<Vec<_>>();
        if !explicit_fields.is_empty() {
            return Err(anyhow::anyhow!(
                "lane={:?} cannot be combined with explicit {} recipe field(s) in --worker-spec[{}]; choose --lane or an explicit cli/model/effort recipe",
                lane.trim(),
                explicit_fields.join(", "),
                slot
            ));
        }
        if let Some(name) = object.get("name") {
            specs[slot].name = Some(
                name.as_str()
                    .ok_or_else(|| {
                        anyhow::anyhow!("invalid --worker-spec[{slot}].name: expected a string")
                    })?
                    .to_string(),
            );
        }
        if let Some(config_dir) = object.get("config_dir") {
            specs[slot].config_dir = Some(
                config_dir
                    .as_str()
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "invalid --worker-spec[{slot}].config_dir: expected a string"
                        )
                    })?
                    .to_string(),
            );
        }
    }

    for spec in &specs {
        cas_factory::validate_explicit(spec, &effective_snapshot)
            .map_err(|error| anyhow::anyhow!("Failed to validate lane routing spec: {error}"))?;
    }

    let mut notice = format!("lane={} resolved recipe={recipe_id}", lane.trim());
    for warning in warnings {
        notice.push_str(&format!("; warning: {warning}"));
    }
    Ok((specs, notice))
}

/// Complete gateway-aware CLI `--lane` resolution: balances frontier lanes by
/// live Home Gateway quota only when gateway routing is enabled, resolves
/// per-account/hub models, and verifies every selected gateway harness
/// (including `agy` model support) fail-closed.
fn resolve_cli_lane_specs(
    cas_root: &std::path::Path,
    lane: &str,
    slots: usize,
    worker_names: &[String],
    worker_cli_explicit: bool,
    worker_spec_jsons: &[String],
    lane_capability: &crate::factory_auth_health::LaneCapabilityContext,
) -> Result<(Vec<cas_mux::WorkerSpec>, String)> {
    let quota_now = chrono::Utc::now();
    let provider_quota = (lane_capability.any_gateway_harness
        && cas_factory::is_frontier_balanced_lane(lane))
    .then(|| crate::provider_quota::read_for_root(Some(cas_root), false))
    .filter(|snapshot| snapshot.is_ok());
    let (mut specs, _) = resolve_lane_worker_specs_with_quota(
        lane,
        slots,
        worker_names,
        worker_cli_explicit,
        worker_spec_jsons,
        &lane_capability.snapshot,
        provider_quota.as_ref(),
        quota_now,
    )?;
    if let Some(home) = dirs::home_dir() {
        crate::account_registry::resolve_worker_accounts(&mut specs, &home)?;
    }
    let codex_hub_models = lane_capability
        .gateway_models_by_cli
        .get(&cas_mux::SupervisorCli::Codex)
        .map(Vec::as_slice);
    let (recipe, warnings) = crate::factory_auth_health::resolve_lane_account_models_with_quota(
        lane,
        &mut specs,
        &lane_capability.snapshot,
        codex_hub_models,
        provider_quota.as_ref(),
        quota_now,
    )
    .map_err(anyhow::Error::msg)?;
    let mut verified_gateway = std::collections::BTreeSet::new();
    for spec in &specs {
        if !cas_mux::gateway::routes_worker_client(cas_root, spec.cli.backend().name()) {
            continue;
        }
        let model_key = (spec.cli == cas_mux::SupervisorCli::Agy)
            .then(|| spec.model.clone())
            .flatten();
        if !verified_gateway.insert((spec.cli, model_key.clone())) {
            continue;
        }
        if model_key.is_none() && lane_capability.gateway_models_by_cli.contains_key(&spec.cli) {
            continue;
        }
        cas_mux::gateway::verify_worker_route(
            cas_root,
            spec.cli.backend().name(),
            model_key.as_deref(),
        )
        .map_err(|reason| anyhow::anyhow!("spawn refused: {reason}"))?;
    }
    if let Some(home) = dirs::home_dir() {
        crate::account_registry::resolve_worker_accounts(&mut specs, &home)?;
    }
    let mut notice = format!(
        "lane={} resolved recipe={recipe}{}",
        lane.trim(),
        warnings
            .into_iter()
            .map(|warning| format!("; Warning: {warning}"))
            .collect::<String>()
    );
    if let Some(summary) = provider_quota
        .as_ref()
        .and_then(|quota| quota.format_compact_summary(quota_now))
    {
        notice.push_str(&format!("; quota: {summary}"));
    }
    Ok((specs, notice))
}

/// Build the registry-backed fallback recipe for a selected harness. The
/// supervisor keeps the dedicated supervisor lane's Claude recipe (Fable),
/// while workers use the per-harness stock defaults.
fn default_spec_for_harness(
    cli: cas_mux::SupervisorCli,
    supervisor: bool,
) -> Result<cas_mux::WorkerSpec> {
    if supervisor && cli == cas_mux::SupervisorCli::Claude {
        return cas_factory::resolve_lane("supervisor", &CapabilitySnapshot::default())
            .map(|decision| decision.spec)
            .map_err(|error| anyhow::anyhow!(error.to_string()));
    }

    Ok(cas_mux::WorkerSpec {
        name: None,
        cli,
        model: Some(cas_factory::default_worker_model_for_cli(cli).to_string()),
        effort: Some(cas_factory::default_worker_effort_for_cli(cli)),
        config_dir: None,
        requester_config_dir: None,
        requester_secure_storage_dir: None,
        ..Default::default()
    })
}

/// Match a JSON worker override to the same slot selected by the shared
/// resolver, including name-matched entries that consume no new cursor slot.
fn worker_json_override_has_field(
    worker_spec_jsons: &[String],
    specs: &[cas_mux::WorkerSpec],
    slot: usize,
    field: &str,
) -> bool {
    let mut cursor = 0usize;
    for json in worker_spec_jsons {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
            continue;
        };
        let Some(object) = value.as_object() else {
            continue;
        };
        let named_target = object
            .get("name")
            .and_then(serde_json::Value::as_str)
            .and_then(|name| {
                specs
                    .iter()
                    .position(|spec| spec.name.as_deref() == Some(name))
            });
        let target = named_target.or_else(|| (cursor < specs.len()).then_some(cursor));
        let Some(target) = target else {
            continue;
        };
        if target == slot
            && object
                .get(field)
                .is_some_and(|value| !value.is_null())
        {
            return true;
        }
        let name_matched = object.get("name").is_some() && target < cursor;
        if !name_matched && target == cursor {
            cursor += 1;
        }
    }
    false
}

/// Reconcile direct-CLI worker specs after the final worker harness is known.
/// Role-level `[llm]` model/effort values are inherited; factory recipe fields
/// and per-worker JSON fields remain explicit and fail closed when crossed.
fn normalize_worker_specs(
    specs: &mut [cas_mux::WorkerSpec],
    sources: &ConfigSources,
) -> Result<()> {
    let configured = (0..specs.len())
        .map(|slot| {
            Ok((
                cas_factory::worker_slot_model_configured(slot, sources)
                    .map_err(|error| anyhow::anyhow!(error.to_string()))?,
                cas_factory::worker_slot_effort_configured(slot, sources)
                    .map_err(|error| anyhow::anyhow!(error.to_string()))?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let json_model_explicit = (0..specs.len())
        .map(|slot| {
            worker_json_override_has_field(&sources.worker_spec_jsons, specs, slot, "model")
        })
        .collect::<Vec<_>>();
    let json_effort_explicit = (0..specs.len())
        .map(|slot| {
            worker_json_override_has_field(&sources.worker_spec_jsons, specs, slot, "effort")
        })
        .collect::<Vec<_>>();

    for (slot, spec) in specs.iter_mut().enumerate() {
        let model_explicit = configured[slot].0 || json_model_explicit[slot];
        let effort_explicit = configured[slot].1 || json_effort_explicit[slot];
        let default = default_spec_for_harness(spec.cli, false)?;
        cas_factory::normalize_spec_for_harness(spec, &default, model_explicit, effort_explicit)
            .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    }
    Ok(())
}

/// Reconcile the supervisor spec after the final supervisor harness is known.
/// The global role model is inherited and repaired; explicit factory/JSON
/// model values are rejected when they belong to another harness.
fn normalize_supervisor_spec(
    spec: &mut cas_mux::WorkerSpec,
    sources: &ConfigSources,
) -> Result<()> {
    let model_explicit = cas_factory::supervisor_model_configured(sources)
        .map_err(|error| anyhow::anyhow!(error.to_string()))?
        || sources.supervisor_spec_json.as_deref().is_some_and(|json| {
            serde_json::from_str::<serde_json::Value>(json)
                .ok()
                .and_then(|value| value.get("model").cloned())
                .is_some_and(|value| !value.is_null())
        });
    let effort_explicit = cas_factory::supervisor_effort_configured(sources)
        .map_err(|error| anyhow::anyhow!(error.to_string()))?
        || sources.supervisor_spec_json.as_deref().is_some_and(|json| {
            serde_json::from_str::<serde_json::Value>(json)
                .ok()
                .and_then(|value| value.get("effort").cloned())
                .is_some_and(|value| !value.is_null())
        });
    let default = default_spec_for_harness(spec.cli, true)?;
    cas_factory::normalize_spec_for_harness(spec, &default, model_explicit, effort_explicit)
        .map_err(|error| anyhow::anyhow!(error.to_string()))
}

fn apply_config_cli_defaults(
    args: &FactoryArgs,
    effective_cas_dir: Option<&std::path::Path>,
) -> (FactoryArgs, bool, bool) {
    let worker_cli_explicit = args.worker_cli.is_some();
    let supervisor_cli_from_cli = args.supervisor_cli_is_explicit();
    let mut effective_args = args.clone();
    if let Some(cas_dir) = effective_cas_dir {
        if let Ok(cfg) = Config::load(cas_dir) {
            let llm = cfg.llm();
            if !supervisor_cli_from_cli {
                effective_args.supervisor_cli =
                    Some(llm.harness_for_role("supervisor").to_string());
            }
            if effective_args.worker_cli.is_none() {
                effective_args.worker_cli = Some(llm.harness_for_role("worker").to_string());
            }
        }
    }
    (effective_args, supervisor_cli_from_cli, worker_cli_explicit)
}

/// Convert a resolved recipe into the scalar fields consumed by the pane
/// launcher. Keeping this derived from the spec prevents a stale role-level
/// LLM value from re-entering after normalization.
fn launch_fields_from_spec(
    spec: &cas_mux::WorkerSpec,
) -> (cas_mux::SupervisorCli, Option<String>, Option<String>) {
    (
        spec.cli,
        spec.model.clone(),
        spec.effort
            .map(|effort| spec.cli.backend().effort_arg(effort).to_string()),
    )
}

pub fn execute(args: &FactoryArgs, cli: &Cli, cas_root: Option<&std::path::Path>) -> Result<()> {
    if let Some(ref cmd) = args.command {
        return match cmd {
            FactoryCommands::DesignReviewLift { epic, reason } => {
                let lifted = cas_root.ok_or_else(|| anyhow::anyhow!("No Cassy project; run cas init first"))
                    .and_then(|root| crate::epic_design_review::lift(root, epic, reason));
                if let Err(error) = lifted {
                    if cli.json {
                        println!("{}", serde_json::json!({"status": "error", "message": crate::cli::json_error_message(&error)}));
                        return Err(crate::cli::JsonReportedFailure(error).into());
                    }
                    return Err(error);
                }
                if cli.json {
                    println!("{}", serde_json::json!({"epic": epic, "status": "resumed"}));
                } else {
                    println!("Epic {epic}: design review pause lifted.\nStaffing can resume.");
                }
                Ok(())
            }
            FactoryCommands::HandoffCheck { schema } => {
                println!("{}", crate::ui::factory::daemon::reexec::handoff_check(*schema)?);
                Ok(())
            }
            FactoryCommands::Reexec { session } => reexec::execute(session.as_deref(), cli),
            FactoryCommands::Hold { command } => hold::execute(command, cli, cas_root),
            FactoryCommands::Crown { command } => crown::execute(command, cas_root),
            FactoryCommands::CiWatchDryRun { minutes, session } => {
                let root = cas_root.ok_or_else(|| anyhow::anyhow!("ci-watch-dry-run requires a Cassy project"))?;
                println!("{}", ci_watch_dry_run::ci_watch_dry_run(root, session, *minutes)?);
                Ok(())
            }
            FactoryCommands::ShadowReview { request } => {
                let root = cas_root.ok_or_else(|| anyhow::anyhow!("shadow review requires a Cassy project"))?;
                if std::fs::metadata(request)?.len() > 512 * 1024 {
                    anyhow::bail!("shadow review request exceeds 512 KiB");
                }
                let payload = std::fs::read_to_string(request)?;
                let core = crate::mcp::CasCore::with_daemon(root.to_path_buf(), None, None);
                let result = core.shadow_review_inner(Some(&payload)).map_err(anyhow::Error::msg)?;
                println!("{result}");
                Ok(())
            }
            FactoryCommands::RecoverBranch { task_id, request } => {
                let root = cas_root.ok_or_else(|| anyhow::anyhow!("branch recovery requires a Cassy project"))?;
                if std::fs::metadata(request)?.len() > 16 * 1024 {
                    anyhow::bail!("branch recovery request exceeds 16 KiB");
                }
                let payload = std::fs::read_to_string(request)?;
                let core = crate::mcp::CasCore::with_daemon(root.to_path_buf(), None, None);
                let receipt = crate::supervisor_branch_recovery::recover(&core, task_id, &payload)?;
                if cli.json { println!("{}", serde_json::to_string(&receipt)?); }
                else { println!("{}", receipt.render()); }
                Ok(())
            }
            FactoryCommands::RecordTestReceipt { task_id, request } => {
                let root = cas_root.ok_or_else(|| anyhow::anyhow!("test receipt requires a Cassy project"))?;
                println!("{}", crate::factory_worker_check::record_supervisor_test_from_cli(root, task_id, &request)?);
                Ok(())
            }
            FactoryCommands::WorkerCheck {
                cas_root,
                detach: true,
                completion_id: _,
                isolated_test_env,
                test_env,
                cargo_args,
            } => crate::factory_worker_check::execute_detached(cas_root, cargo_args, isolated_test_env.as_deref(), test_env),
            FactoryCommands::WorkerCheck {
                cas_root,
                detach: false,
                completion_id,
                isolated_test_env,
                test_env,
                cargo_args,
            } => {
                let execute = || crate::factory_worker_check::execute(cas_root, cargo_args, isolated_test_env.as_deref(), test_env);
                // cas-22c6: a foreground check holds its checkout like a detached one.
                let id = match completion_id {
                    Some(id) => Some(id.clone()),
                    None => crate::factory_worker_runs::attend(
                        cas_root,
                        &std::env::current_dir()?,
                        crate::factory_worker_check::stdout_log_path().as_deref(),
                        std::process::id(),
                        chrono::Utc::now(),
                    )?,
                };
                match id {
                    Some(id) => crate::factory_worker_runs::monitor(cas_root, &id, execute),
                    None => execute(),
                }
            },
            FactoryCommands::WorkerRunBegin { cas_root, repo, pid } => {
                if let Some(id) = crate::factory_worker_runs::attend(cas_root, repo, None, *pid, chrono::Utc::now())? {
                    println!("{id}");
                }
                Ok(())
            }
            FactoryCommands::WorkerRunEnd { cas_root, id, code } => {
                crate::factory_worker_runs::finish(cas_root, id, *code, chrono::Utc::now())
            }
            FactoryCommands::ScratchCheckout { cas_root, task_id, dispatch_id, head } => {
                let checkout = crate::factory_review_scratch::create(
                    cas_root, &std::env::current_dir()?, task_id, dispatch_id.as_deref(), head,
                )?;
                if cli.json {
                    println!("{}", serde_json::json!({"path": checkout.path, "task_id": task_id, "dispatch_id": dispatch_id, "head": head}));
                } else {
                    println!("{}", checkout.path.display());
                }
                Ok(())
            }
            FactoryCommands::VerifierTest { cas_root, task_id, dispatch_id, head, cargo_args } =>
                crate::factory_worker_check::execute_verifier(cas_root, task_id, dispatch_id.as_deref(), head, cargo_args),
            FactoryCommands::Doctor { fix } => doctor::execute(args, cli, cas_root, *fix),
            FactoryCommands::Preflight {
                cas_root: sub_cas_root,
            } => execute_unified_preflight(cli, sub_cas_root.as_deref().or(cas_root)),
            FactoryCommands::Gc { command } => gc::execute(command, cli, cas_root),
            FactoryCommands::Daemon {
                session,
                cwd,
                workers,
                no_worktrees,
                worktree_root,
                notify,
                supervisor_cli,
                worker_cli,
                tabbed,
                record,
                no_phone_home,
                foreground,
                boot_progress,
                supervisor_name,
                worker_names,
                worker_spec_jsons,
                supervisor_spec_json,
            } => daemon::execute_daemon(
                session,
                cwd,
                *workers,
                *no_worktrees,
                worktree_root.clone(),
                *notify,
                *tabbed,
                *record,
                !*no_phone_home,
                supervisor_cli
                    .as_deref()
                    .map(parse_supervisor_cli)
                    .transpose()?,
                parse_supervisor_cli(worker_cli)?,
                *foreground,
                *boot_progress,
                supervisor_name.clone(),
                worker_names.clone(),
                worker_spec_jsons.clone(),
                supervisor_spec_json.clone(),
                args.worker_host.clone(),
            ),
            FactoryCommands::CheckStaleness { branch, fetch } => {
                worktree_ops::execute_check_staleness(branch.as_deref(), *fetch)
            }
            FactoryCommands::Sync { branch } => worktree_ops::execute_sync(branch.as_deref()),
            FactoryCommands::Sessions { attachable_only } => {
                queries::execute_sessions(cli, *attachable_only)
            }
            FactoryCommands::Agents {
                session,
                project_dir,
                all,
                cas_root,
            } => queries::execute_agents(
                cli,
                session.as_deref(),
                project_dir.as_deref(),
                *all,
                cas_root.as_deref(),
            ),
            FactoryCommands::Activity {
                session,
                project_dir,
                all,
                limit,
                cas_root,
            } => queries::execute_activity(
                cli,
                session.as_deref(),
                project_dir.as_deref(),
                *all,
                *limit,
                cas_root.as_deref(),
            ),
            FactoryCommands::WorkerStatus {
                session,
                cas_root,
                summary,
            } => queries::execute_worker_status(
                cli,
                session.as_deref(),
                cas_root.as_deref(),
                *summary,
            ),
            FactoryCommands::Status {
                session,
                project_dir,
                activity_limit,
                cas_root,
            } => queries::execute_status(
                cli,
                session.as_deref(),
                project_dir.as_deref(),
                *activity_limit,
                cas_root.as_deref(),
            ),
            FactoryCommands::Targets {
                session,
                project_dir,
            } => queries::execute_targets(cli, session.as_deref(), project_dir.as_deref()),
            FactoryCommands::Message {
                session,
                project_dir,
                target,
                message,
                kind,
                options,
                from,
                no_wrap,
                wait_ack,
                timeout_ms,
                cas_root,
            } => queries::execute_message(
                cli,
                session.as_deref(),
                project_dir.as_deref(),
                target,
                message,
                kind.as_deref(),
                options,
                from,
                *no_wrap,
                *wait_ack,
                *timeout_ms,
                cas_root.as_deref(),
            ),
            FactoryCommands::Parity { jsonl } => parity::execute_parity(jsonl.clone()),
            FactoryCommands::ProbeComm {
                jsonl,
                cas_root: sub_cas_root,
                artifact_root,
                allow_active_cas_root,
                adapter,
                delivery_slo_ms,
                selection_slo_ms,
                normal_transport_p95_slo_ms,
                normal_transport_max_slo_ms,
                urgent_transport_p95_slo_ms,
                urgent_transport_max_slo_ms,
                wake_p95_slo_ms,
                reaction_p95_slo_ms,
                inject_transport_failure,
                inject_slo_failure,
            } => probe_comm::execute_probe_comm(
                jsonl.clone(),
                sub_cas_root.clone(),
                artifact_root.clone(),
                cas_root,
                *allow_active_cas_root,
                *adapter,
                *delivery_slo_ms,
                *selection_slo_ms,
                *normal_transport_p95_slo_ms,
                *normal_transport_max_slo_ms,
                *urgent_transport_p95_slo_ms,
                *urgent_transport_max_slo_ms,
                *wake_p95_slo_ms,
                *reaction_p95_slo_ms,
                probe_comm::parse_probe_failure(
                    inject_transport_failure.as_deref(),
                    inject_slo_failure.as_deref(),
                )?,
            ),
            FactoryCommands::IsWedged {
                worker,
                json,
                cas_root: sub_cas_root,
            } => wedged::execute_is_wedged(sub_cas_root.as_deref().or(cas_root), worker, *json),
            FactoryCommands::Approve {
                worker,
                request,
                cas_root: sub_cas_root,
            } => wedged::execute_answer_permission(
                sub_cas_root.as_deref().or(cas_root),
                worker,
                request.as_deref(),
                true,
                None,
            ),
            FactoryCommands::Deny {
                worker,
                request,
                reason,
                cas_root: sub_cas_root,
            } => wedged::execute_answer_permission(
                sub_cas_root.as_deref().or(cas_root),
                worker,
                request.as_deref(),
                false,
                reason.as_deref(),
            ),
            FactoryCommands::Debug {
                worker,
                tail,
                cas_root: sub_cas_root,
            } => wedged::execute_debug(sub_cas_root.as_deref().or(cas_root), worker, *tail),
            FactoryCommands::Kill {
                worker,
                force,
                cas_root: sub_cas_root,
            } => wedged::execute_kill(sub_cas_root.as_deref().or(cas_root), worker, *force),
        };
    }

    if args.cleanup {
        return worktree_ops::execute_cleanup(args);
    }

    if args.workers > 6 {
        bail!("Maximum 6 workers supported in factory mode");
    }

    let cwd = std::env::current_dir()?;
    // Resolve the launch project once from Git's toplevel. Every default
    // factory path below (config, session matching, and worker cwd) must agree
    // with worker-status, even when the operator starts in a repository
    // subdirectory. Explicit CAS_ROOT / --cas-root remains authoritative.
    let project_root = crate::store::find_git_toplevel(&cwd).unwrap_or_else(|_| cwd.clone());
    let resolved_cas_root = cas_root
        .map(std::path::PathBuf::from)
        .or_else(|| crate::store::find_cas_root_from(&cwd).ok());

    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        let hints = noninteractive_factory_hints(args, &project_root, resolved_cas_root.as_deref());
        let mut msg = String::from(
            "Factory mode requires an interactive terminal.\n\n\
             Run this command in a terminal (not a non-interactive shell/pipe).\n\
             For automation, use non-interactive commands like `cas list`, `cas status`, or `cas factory status`.",
        );
        if !hints.is_empty() {
            msg.push_str("\n\nBefore launching factory interactively:");
            for hint in hints {
                msg.push_str(&format!("\n  - {hint}"));
            }
        }
        bail!(crate::gates::tag("G-150",msg));
    }
    // cas-3c26: a PTY wrapper (`script -qc`) satisfies the terminal check above,
    // so an agent could still stand up its own factory. Launching one is the
    // operator's.
    if let Some(refusal) = crate::config::operator_policy::operator_action_refusal(
        "Launching a factory",
        "run `cas factory` yourself from your own terminal",
        &crate::config::operator_policy::InvocationContext::from_process(),
    ) {
        bail!(refusal);
    }
    if args.check_launch {
        println!("launch check: the operator may launch a factory");
        return Ok(());
    }

    // Apply [llm] config harness defaults when CLI args were not supplied.
    // CLI args explicitly set by the user take precedence over config values.
    //
    // cas-7f2c / cas-ef1d: `supervisor_cli` is `Option<String>` (plus
    // `supervisor_cli_explicit` for provider shortcuts), so an explicit
    // `--supervisor-cli claude` is distinguishable from omission even when
    // `[llm.supervisor]` or `[factory.supervisor]` sets another harness.
    // Remembered before the config fill turns an absent flag into a harness.
    let cas_dir_buf = project_root.join(".cas");
    let effective_cas_dir = resolved_cas_root.as_deref().or_else(|| {
        if cas_dir_buf.exists() {
            Some(cas_dir_buf.as_path())
        } else {
            None
        }
    });
    let (mut effective_args, supervisor_cli_from_cli, worker_cli_explicit) =
        apply_config_cli_defaults(args, effective_cas_dir);

    // cas-7f2c: persist the chosen provider to ~/.cas/config.toml when
    // --default is set.
    if effective_args.set_default {
        use crate::cli::provider_default::set_supervisor_harness;
        use crate::store::known_repos::host_cas_dir;

        let host_dir = host_cas_dir();
        if let Err(e) = std::fs::create_dir_all(&host_dir) {
            eprintln!("Warning: could not create ~/.cas/: {e}");
        } else {
            // Do not turn a malformed host config into defaults before this
            // mutation: saving those defaults would destroy the original.
            let mut global_cfg = Config::load(&host_dir)?;
            let chosen = effective_args.supervisor_cli_or_default().to_string();
            set_supervisor_harness(&mut global_cfg, &chosen);
            if let Err(e) = global_cfg.save(&host_dir) {
                eprintln!("Warning: could not persist supervisor default: {e}");
            } else {
                println!("supervisor default set to {chosen}");
            }
        }
    }
    let worker_host = if let Some(train) = effective_args.worker_host.as_deref() {
        let root = crate::store::find_cas_root_from(&project_root)?;
        let host = crate::factory_session_scope::WorkerHost::resolve(&root, train).map_err(anyhow::Error::msg)?;
        if host.machine == cas_types::Agent::get_or_generate_machine_id() {
            bail!("Worker-host mode requires a train owner on another machine");
        }
        effective_args.name = Some(host.session.clone());
        if let Ok(bytes) = std::fs::read(crate::ui::factory::metadata_path(&host.session)) {
            let metadata: crate::ui::factory::SessionMetadata = serde_json::from_slice(&bytes)?;
            if metadata.worker_host.is_none() && crate::ui::factory::daemon_identity_is_live(&metadata) {
                bail!("This session hosts a supervisor; stop it safely before starting a worker host");
            }
        }
        Some(host)
    } else { None };
    let args = &effective_args;

    let (session_name, preflight) =
        match prepare_factory_session(args, &project_root, resolved_cas_root.as_deref())? {
            FactorySessionAction::Attach(name) => return attach(Some(name)),
            FactorySessionAction::Launch {
                session_name,
                preflight,
            } => (session_name, preflight),
        };

    // Determine theme variant early so we can use themed names
    let theme_variant = {
        let cd = project_root.join(".cas");
        let cr = resolved_cas_root.as_deref().or_else(|| {
            if cd.exists() {
                Some(cd.as_path())
            } else {
                None
            }
        });
        cr.and_then(|r| Config::load(r).ok())
            .and_then(|c| c.theme.as_ref().map(|t| t.variant))
            .unwrap_or_default()
    };
    let is_minions = theme_variant == crate::ui::theme::ThemeVariant::Minions;

    // cas-dc08 (N1): generated worker names skip any that would share a
    // registered worker's or a factory branch's namespace.
    let mut names = crate::factory_isolation::WorkerNameRegistry::load(&preflight.cas_root, &project_root)
        .map_err(|error| anyhow::anyhow!("cannot launch: {error}"))?;
    let (supervisor_name, mut worker_names) = initial_fleet_names(
        is_minions,
        args.workers as usize,
        worker_host.as_ref().map(|host| host.name.as_str()),
        &names,
    );
    let orphans_killed = lifecycle::cleanup_orphaned_daemons();
    if orphans_killed > 0 {
        tracing::info!("Cleaned up {} orphaned daemon(s)", orphans_killed);
    }

    if args.name.is_some() && args.worker_host.is_none() {
        match lifecycle::kill_session_if_running(&session_name) {
            Ok(true) => tracing::info!("Killed existing session: {}", session_name),
            Ok(false) => {}
            Err(e) => {
                return Err(anyhow::anyhow!(
                    "Failed to kill existing session '{session_name}': {e}"
                ));
            }
        }
    }

    let notify_config = NotifyConfig {
        enabled: args.notify,
        backend: NotifyBackend::detect(),
        also_bell: args.bell,
    };

    let cas_config = Config::load(&preflight.cas_root).unwrap_or_default();
    let auto_prompt = cas_config.orchestration().auto_prompt;
    let llm = cas_config.llm();
    // cas-9829: activity-based stall detection threshold, `[factory]
    // stall_threshold_secs` in `.cas/config.toml`.
    let stall_threshold_secs = cas_config.factory().stall_threshold_secs;

    // cas-0bf4: the factory.cargo_build_jobs + factory.nice_cargo config
    // bridge now fires in cli::run BEFORE the telemetry background thread
    // is spawned (see `apply_resource_contention_env` below + its call
    // site in `cli::run`). Doing the `std::env::set_var` here is UB in a
    // multi-threaded process — adversarial review cas-0bf4 P0 flagged
    // that `initialize_telemetry` spawns a PostHog thread before this
    // point. No-op at this site; the env is already set by the time
    // worker PTYs spawn.

    // Resolve per-worker specs from the cascade (cas-2992): config files,
    // CLI flags, and per-worker JSON overrides in priority order.
    let (mut resolved_worker_specs, worker_fallback_model, lane_route_notice) = {
        if let Some(lane) = args.lane.as_deref() {
            let (specs, notice) = resolve_cli_lane_specs(
                &preflight.cas_root,
                lane,
                args.workers as usize,
                &worker_names,
                worker_cli_explicit,
                &args.worker_spec,
                &preflight.lane_capability,
            )?;
            (specs, None, Some(notice))
        } else {
            // EPIC cas-8888 (cas-9a31, Phase 1) SILENT SITE — audited: this
            // `!= Claude` check is harness-agnostic by construction ("only pass
            // an explicit override when it's not the Claude default"), so Grok
            // already flows through correctly as `Some(Grok)` — no code change
            // needed here.
            let sources = ConfigSources {
                cli_flag: worker_cli_cascade_flag(preflight.worker_cli, worker_cli_explicit),
                model_flag: llm.model_for_role("worker").map(String::from),
                effort_flag: llm
                    .reasoning_effort_for_role("worker")
                    .and_then(|s| s.parse().ok()),
                config_dir_flag: None,
                worker_spec_jsons: args.worker_spec.clone(),
                supervisor_spec_json: None,
                user_config: None, // auto-resolve from home dir
                project_config: Some(preflight.cas_root.join("config.toml")),
            };
            let fallback_model = cas_factory::configured_factory_default_model(&sources)
                .map_err(|e| anyhow::anyhow!("Failed to resolve factory defaults: {e}"))?;
            let mut specs = resolve_specs(args.workers as usize, sources.clone())
                .map_err(|e| anyhow::anyhow!("Failed to resolve worker specs: {e}"))?;
            normalize_worker_specs(&mut specs, &sources)?;
            apply_worker_spec_names(&mut worker_names, &specs, &supervisor_name)?;
            (specs, fallback_model, None)
        }
    };
    refuse_overlapping_worker_names(&mut names, &worker_names)?;

    if args.lane.is_none()
        && let Some(home) = dirs::home_dir()
    {
        crate::account_registry::resolve_worker_accounts(&mut resolved_worker_specs, &home)?;
    }
    if let Some(notice) = lane_route_notice.as_deref() {
        tracing::info!(target: "cas::factory", "Factory lane route: {notice}");
        let theme = crate::ui::theme::ActiveTheme::default();
        let mut stdout = std::io::stdout();
        let mut fmt = crate::ui::components::Formatter::stdout(&mut stdout, theme);
        fmt.info(&format!("Factory lane route: {notice}"))?;
    }

    // cas-7199 / cas-a487: any resolved worker spec that landed on Codex
    // (built-in default since cas-fbac, project config, CLI flag, or a
    // per-worker --worker-spec/[[factory.workers]] override — this single
    // post-cascade check catches all of those regardless of which layer
    // set it) must actually be usable. Default mode rewrites to Claude
    // with a loud, non-suppressible notice; --strict-cli / [factory]
    // strict_cli bails instead. An incompatible Codex model is replaced by
    // the cascaded `[factory.defaults].model`, if configured.
    let strict_cli = args.strict_cli || cas_config.factory().strict_cli;
    let codex_via_gateway = cas_mux::gateway::routes_worker_client(&preflight.cas_root, "codex");
    let codex_fallback_notices = if args.lane.is_some() {
        // Lane resolution owns capability-aware substitution and warning
        // semantics. The legacy Codex-only fallback must not rewrite a lane
        // decision behind the lane receipt's back.
        Vec::new()
    } else if codex_via_gateway
        && resolved_worker_specs.iter().any(|spec| spec.cli == cas_mux::SupervisorCli::Codex)
    {
        // Home Gateway routes Codex workers without requiring local auth.json;
        // fail closed if the hub is unreachable or the codex binary is absent.
        cas_mux::gateway::verify_worker_route(&preflight.cas_root, "codex", None)
            .map_err(|reason| anyhow::anyhow!("spawn refused: {reason}"))?;
        if !cas_factory::probe::codex_binary_present() {
            cas_factory::apply_codex_fallback(
                &mut resolved_worker_specs,
                strict_cli,
                worker_fallback_model.as_deref(),
            )
            .map_err(|e| anyhow::anyhow!("{e}"))?
        } else {
            Vec::new()
        }
    } else {
        cas_factory::apply_codex_fallback(
            &mut resolved_worker_specs,
            strict_cli,
            worker_fallback_model.as_deref(),
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?
    };
    for notice in &codex_fallback_notices {
        tracing::warn!(target: "cas::factory", "{notice}");
    }
    if !codex_fallback_notices.is_empty() {
        let theme = crate::ui::theme::ActiveTheme::default();
        let mut stdout = std::io::stdout();
        let mut fmt = crate::ui::components::Formatter::stdout(&mut stdout, theme);
        for notice in &codex_fallback_notices {
            fmt.warning(notice)?;
        }
    }

    // Resolve supervisor spec from the cascade (cas-1948): [factory.supervisor] TOML
    // + --supervisor-cli/model/effort CLI flags + --supervisor-spec JSON override.
    let (mut resolved_supervisor_spec, supervisor_fallback_model) = {
        // Resolve supervisor spec from the full cascade: user/project [llm] +
        // [llm.supervisor] + [factory.defaults] + [factory.supervisor] +
        // explicit CLI flag + --supervisor-spec JSON override.
        let sources = ConfigSources {
            cli_flag: supervisor_cli_from_cli.then_some(preflight.supervisor_cli),
            model_flag: None,
            effort_flag: None,
            config_dir_flag: None,
            worker_spec_jsons: vec![],
            supervisor_spec_json: args.supervisor_spec.clone(),
            user_config: None, // auto-resolve from home dir
            project_config: Some(preflight.cas_root.join("config.toml")),
        };
        let fallback_model = cas_factory::configured_factory_default_model(&sources)
            .map_err(|e| anyhow::anyhow!("Failed to resolve factory defaults: {e}"))?;
        let mut spec = resolve_supervisor_spec(sources.clone())
            .map_err(|e| anyhow::anyhow!("Failed to resolve supervisor spec: {e}"))?;
        if spec.config_dir.is_none() {
            spec.config_dir = args
                .supervisor_config_dir
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned());
        }
        normalize_supervisor_spec(&mut spec, &sources)?;
        (spec, fallback_model)
    };

    if let Some(home) = dirs::home_dir() {
        crate::account_registry::resolve_worker_accounts(std::slice::from_mut(&mut resolved_supervisor_spec), &home)?;
    }

    let supervisor_cli_name = resolved_supervisor_spec.cli.backend().name();
    let supervisor_via_gateway =
        cas_mux::gateway::routes_supervisor_client(Some(&preflight.cas_root), supervisor_cli_name);
    if supervisor_via_gateway {
        cas_mux::gateway::verify_supervisor_route(
            Some(&preflight.cas_root),
            supervisor_cli_name,
            resolved_supervisor_spec.model.as_deref(),
        )
        .map_err(|reason| anyhow::anyhow!("supervisor launch refused: {reason}"))?;
    }

    let supervisor_codex_fallback_notices = if supervisor_via_gateway
        && resolved_supervisor_spec.cli == cas_mux::SupervisorCli::Codex
    {
        if !cas_factory::probe::codex_binary_present() {
            cas_factory::apply_codex_fallback_for_supervisor(
                &mut resolved_supervisor_spec,
                strict_cli,
                supervisor_fallback_model.as_deref(),
            )
            .map_err(|e| anyhow::anyhow!("{e}"))?
        } else {
            Vec::new()
        }
    } else {
        cas_factory::apply_codex_fallback_for_supervisor(
            &mut resolved_supervisor_spec,
            strict_cli,
            supervisor_fallback_model.as_deref(),
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?
    };
    for notice in &supervisor_codex_fallback_notices {
        tracing::warn!(target: "cas::factory", "{notice}");
    }
    if !supervisor_codex_fallback_notices.is_empty() {
        let theme = crate::ui::theme::ActiveTheme::default();
        let mut stdout = std::io::stdout();
        let mut fmt = crate::ui::components::Formatter::stdout(&mut stdout, theme);
        for notice in &supervisor_codex_fallback_notices {
            fmt.warning(notice)?;
        }
    }

    // Build native Agent Teams spawn configs so agents start with Teams CLI flags.
    let (teams_configs, lead_session_id) = if worker_host.is_some() { (Default::default(), String::new()) } else {
        use crate::ui::factory::daemon::runtime::teams::TeamsManager;
        TeamsManager::build_configs_for_mux(&session_name, &supervisor_name, &worker_names)
    };

    let (_, worker_model, worker_effort) = resolved_worker_specs
        .first()
        .map(launch_fields_from_spec)
        .unwrap_or((preflight.worker_cli, None, None));
    let (supervisor_cli, supervisor_model, supervisor_effort) =
        launch_fields_from_spec(&resolved_supervisor_spec);

    let config = FactoryConfig {
        cwd: project_root.clone(),
        workers: args.workers as usize,
        worker_names: worker_names.clone(),
        supervisor_name: Some(supervisor_name.clone()),
        worker_host: args.worker_host.clone(),
        supervisor_cli,
        worker_cli: preflight.worker_cli,
        supervisor_model,
        worker_model,
        supervisor_effort,
        worker_effort,
        resolved_worker_specs,
        resolved_supervisor_spec: Some(resolved_supervisor_spec),
        enable_worktrees: preflight.enable_worktrees,
        worktree_root: args.worktree_root.clone(),
        notify: notify_config,
        tabbed_workers: args.tabbed,
        auto_prompt,
        record: args.record,
        session_id: if args.record {
            Some(session_name.clone())
        } else {
            None
        },
        teams_configs,
        lead_session_id: (!lead_session_id.is_empty()).then_some(lead_session_id),
        minions_theme: is_minions,
        stall_threshold_secs,
        stall_after_secs: cas_config.factory().stall_after_secs,
        ai_enrichment: cas_config.factory().ai_enrichment,
    };

    if let Some(host) = worker_host.as_ref() {
        crate::ui::factory::validate_daemon_start(&session_name, &project_root)?;
        let root = crate::store::find_cas_root_from(&project_root)?;
        // Workers need this route while registering. PID zero records a
        // pending launch, never a claim that a daemon is already running.
        let mut metadata = crate::ui::factory::create_metadata(&session_name, 0,
            &supervisor_name, &worker_names, Some(&host.train), project_root.to_str(), None);
        metadata.worker_host = Some(host.clone());
        metadata.pinned_epic_id = Some(host.train.clone());
        crate::ui::factory::SessionManager::new().save_daemon_metadata(metadata, &root)?;
    }

    let phone_home = !args.no_phone_home;

    if args.legacy {
        daemon::execute_legacy_daemon(session_name, config, phone_home)
    } else {
        daemon::run_factory_with_daemon(session_name, config, phone_home)
    }
}

fn execute_unified_preflight(cli: &Cli, cas_root: Option<&std::path::Path>) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let project_root = crate::store::find_git_toplevel(&cwd).unwrap_or(cwd);
    let detected_cas_root = crate::store::find_cas_root_from(&project_root)
        .unwrap_or_else(|_| project_root.join(".cas"));
    let cas_root = cas_root.unwrap_or(&detected_cas_root);
    let report =
        crate::factory_preflight::collect_factory_preflight(&project_root, cas_root, false, None);
    if cli.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "{}",
            crate::factory_preflight::render_factory_preflight_human(&report)
        );
    }
    if report.factory_blocked {
        anyhow::bail!("factory preflight found critical blockers");
    }
    Ok(())
}

/// Attach to an existing factory session (local or remote via SSH)
pub fn execute_attach(args: &AttachArgs) -> Result<()> {
    if let Some(ref remote_target) = args.remote {
        {
            // If target contains ':', use SSH mode (device:factory-id)
            if remote_target.contains(':') {
                return remote_attach::execute_remote_attach(remote_target, args.worker.as_deref());
            }
            // Otherwise use cloud relay (just factory-id)
            return cloud_attach::execute_cloud_attach(remote_target);
        }
    }

    // If no name given and multiple sessions exist, show interactive picker
    let name = match &args.name {
        Some(n) => Some(n.clone()),
        None => {
            let manager = crate::ui::factory::SessionManager::new();
            let sessions = manager.list_sessions()?;
            let attachable: Vec<_> = sessions.iter().filter(|s| s.can_attach()).collect();
            if attachable.len() > 1 {
                let items: Vec<_> = attachable
                    .iter()
                    .map(|s| lifecycle::session_picker_item(s))
                    .collect();
                match crate::cli::interactive::pick("Attach to session", &items)? {
                    Some(idx) => Some(attachable[idx].name.clone()),
                    None => return Ok(()),
                }
            } else {
                None // let attach() handle single/zero sessions
            }
        }
    };

    attach(name)
}

/// Validate Cassy is initialized in the current project
fn validate_cas_root(
    cwd: &std::path::Path,
    cas_root: Option<&std::path::Path>,
) -> Result<std::path::PathBuf> {
    match cas_root {
        Some(root) => {
            let root = root.to_path_buf();
            let cas_parent = root.parent().unwrap_or(&root);
            let is_in_cwd = cas_parent == cwd;
            let is_git_root_ancestor = {
                let mut check = cwd.to_path_buf();
                loop {
                    if check.join(".git").exists() {
                        break check == cas_parent;
                    }
                    if !check.pop() {
                        break false;
                    }
                }
            };

            if !is_in_cwd && !is_git_root_ancestor {
                bail!(
                    "Cassy is not initialized in this project.\n\n\
                    Found Cassy at: {}\n\
                    Current directory: {}\n\n\
                    Run 'cas init' in this project first.",
                    root.display(),
                    cwd.display()
                );
            }
            Ok(root)
        }
        None => {
            if let Ok(root) = crate::store::find_cas_root_from(cwd) {
                return Ok(root);
            }
            bail!(
                "no Cassy store here; run `cas init`.\n\n\
                Factory mode requires Cassy for task coordination.\n\n\
                Initialize Cassy in this repository first."
            );
        }
    }
}

fn noninteractive_factory_hints(
    args: &FactoryArgs,
    cwd: &std::path::Path,
    cas_root: Option<&std::path::Path>,
) -> Vec<String> {
    let mut hints = Vec::new();

    if validate_cas_root(cwd, cas_root).is_err() {
        hints.push("Initialize Cassy first with `cas doctor --fix` (or `cas init`).".to_string());
    }

    if args.workers > 0 && !args.no_worktrees {
        if !GitOperations::is_git_available() {
            hints.push("Install git to enable worker worktree isolation.".to_string());
        } else {
            match GitOperations::detect_repo_root(cwd) {
                Ok(repo_root) => {
                    let git = GitOperations::new(repo_root);
                    if !git.has_commits().unwrap_or(false) {
                        hints.push(
                            "Create an initial commit before launching workers: `git add . && git commit -m \"Initial commit\"`."
                                .to_string(),
                        );
                    }
                }
                Err(_) => hints.push(
                    "Initialize git for worker worktrees: `git init && git add . && git commit -m \"Initial commit\"` (or use `--no-worktrees`)."
                        .to_string(),
                ),
            }
        }
    }

    hints
}

fn is_claude_installed() -> bool {
    crate::bounded_process::Command::new("claude")
        .arg("--version")
        .output()
        .is_ok()
}

/// EPIC cas-8888 (cas-9a31, Phase 1): Grok isn't yet a stock/default CLI
/// (no auto-upgrade or fallback targets it), but an explicit `--cli grok` /
/// `--worker-cli grok` request needs a real installed check.
fn is_grok_installed() -> bool {
    crate::bounded_process::Command::new("grok")
        .arg("--version")
        .output()
        .is_ok()
}

fn is_opencode_installed() -> bool {
    crate::bounded_process::Command::new("opencode")
        .arg("--version")
        .output()
        .is_ok()
}

fn is_agy_installed() -> bool {
    crate::bounded_process::Command::new("agy")
        .arg("--version")
        .output()
        .is_ok()
}

fn parse_supervisor_cli(value: &str) -> Result<cas_mux::SupervisorCli> {
    value.parse::<cas_mux::SupervisorCli>().map_err(|_| {
        anyhow::anyhow!("Invalid CLI '{value}'. Use 'claude', 'codex', 'grok', 'opencode' or 'agy'.")
    })
}

struct FactoryPreflight {
    cas_root: std::path::PathBuf,
    supervisor_cli: cas_mux::SupervisorCli,
    worker_cli: cas_mux::SupervisorCli,
    lane_capability: crate::factory_auth_health::LaneCapabilityContext,
    enable_worktrees: bool,
    notices: Vec<String>,
}

fn resolve_cli_choice(
    role: &str,
    requested: &str,
    claude_installed: bool,
    grok_installed: bool,
    codex_available: impl FnOnce() -> bool,
) -> Result<cas_mux::SupervisorCli> {
    let parsed = parse_supervisor_cli(requested)?;

    // cas-1c3a / cas-5eaf: `apply_codex_fallback` remains the post-cascade
    // authority for codex -> claude and strict-mode policy. Preflight only
    // consults the SAME shared binary+auth probe when Claude is absent, so it
    // can reject the otherwise-unrecoverable "neither harness is available"
    // case. When Claude can serve as fallback, Codex passes through for the
    // resolver to decide after the full config cascade.
    match parsed {
        cas_mux::SupervisorCli::Codex if claude_installed || codex_available() => Ok(parsed),
        cas_mux::SupervisorCli::Codex => bail!(
            "{role} 'codex' is unavailable (a runnable Codex CLI and \
             ~/.codex/auth.json login are required), and fallback 'claude' is \
             not installed. Run `codex login` after installing Codex, or install \
             Claude with: npm install -g @anthropic-ai/claude-cli"
        ),
        cas_mux::SupervisorCli::Claude if claude_installed => Ok(parsed),
        cas_mux::SupervisorCli::Claude => bail!(
            "{role} 'claude' is not installed. Install with: npm install -g @anthropic-ai/claude-cli"
        ),
        cas_mux::SupervisorCli::Grok if grok_installed => Ok(parsed),
        cas_mux::SupervisorCli::Grok => bail!(
            "{role} 'grok' is not installed. Install the xAI Grok Build CLI: \
             curl -fsSL https://x.ai/cli/install.sh | bash"
        ),
        cas_mux::SupervisorCli::OpenCode if is_opencode_installed() => Ok(parsed),
        cas_mux::SupervisorCli::OpenCode => {
            bail!("{role} 'opencode' is not installed. Install the OpenCode CLI before spawning")
        }
        cas_mux::SupervisorCli::Agy if is_agy_installed() => Ok(parsed),
        cas_mux::SupervisorCli::Agy => bail!(
            "{role} 'agy' is not installed. Install the Antigravity CLI: \
             curl -fsSL https://antigravity.google/cli/install.sh | bash"
        ),
    }
}

enum FactorySessionAction {
    Attach(String),
    Launch {
        session_name: String,
        preflight: FactoryPreflight,
    },
}

fn prepare_factory_session(
    args: &FactoryArgs,
    project_root: &std::path::Path,
    cas_root: Option<&std::path::Path>,
) -> Result<FactorySessionAction> {
    let mut replacement = None;
    let codex_home = if cas_mux::gateway::routes_supervisor_client(
        cas_root,
        args.supervisor_cli_or_default(),
    ) {
        String::new()
    } else {
        codex_account_home_suffix(args.supervisor_cli_or_default())
    };
    if !codex_home.is_empty() {
        let theme = crate::ui::theme::ActiveTheme::default();
        let mut stdout = std::io::stdout();
        let mut fmt = crate::ui::components::Formatter::stdout(&mut stdout, theme);
        fmt.info(&format!("Resolving factory session{codex_home}"))?;
    }

    // Choose attach before launch-only checks or diagnostics. Defer an accepted
    // --new replacement until preflight succeeds so a refusal keeps the daemon.
    if !args.legacy && args.name.is_none() {
        let project_dir = project_root.to_string_lossy();
        if let Ok(Some(session)) = find_session_for_project(&project_dir, None) {
            if session.can_attach() {
                if args.start_new {
                    // --new: kill existing session before starting fresh
                    let theme = crate::ui::theme::ActiveTheme::default();
                    let mut stdout = std::io::stdout();
                    let mut fmt = crate::ui::components::Formatter::stdout(&mut stdout, theme);
                    fmt.info(&format!(
                        "Found running session: {} (workers: {}, pid: {}){codex_home}",
                        session.name,
                        session.worker_count(),
                        session.metadata.daemon_pid
                    ))?;
                    if crate::cli::interactive::confirm(
                        "Kill existing session and start fresh?",
                        true,
                    )? {
                        replacement = Some(session.name);
                    } else {
                        fmt.info("Attaching to existing session instead.")?;
                        fmt.newline()?;
                        return Ok(FactorySessionAction::Attach(session.name));
                    }
                } else if args.attach {
                    // --attach: skip prompt, attach directly
                    let theme = crate::ui::theme::ActiveTheme::default();
                    let mut stdout = std::io::stdout();
                    let mut fmt = crate::ui::components::Formatter::stdout(&mut stdout, theme);
                    fmt.info(&format!(
                        "Attaching to running session: {}{codex_home}",
                        session.name
                    ))?;
                    fmt.newline()?;
                    return Ok(FactorySessionAction::Attach(session.name));
                } else {
                    // Default: prompt user
                    let theme = crate::ui::theme::ActiveTheme::default();
                    let mut stdout = std::io::stdout();
                    let mut fmt = crate::ui::components::Formatter::stdout(&mut stdout, theme);
                    fmt.info(&format!(
                        "Found running session: {} (workers: {}, pid: {}){codex_home}",
                        session.name,
                        session.worker_count(),
                        session.metadata.daemon_pid
                    ))?;
                    if crate::cli::interactive::confirm("Attach to existing session?", true)? {
                        fmt.newline()?;
                        return Ok(FactorySessionAction::Attach(session.name));
                    } else {
                        fmt.info(&format!(
                            "Starting new session...{codex_home} (use --new to skip this prompt)"
                        ))?;
                        fmt.newline()?;
                    }
                }
            }
        }
    }

    let preflight = preflight_factory_launch(args, project_root, cas_root)?;
    let theme = crate::ui::theme::ActiveTheme::default();
    let mut stdout = std::io::stdout();
    let mut fmt = crate::ui::components::Formatter::stdout(&mut stdout, theme);
    for note in &preflight.notices {
        fmt.info(note)?;
    }
    if let Some(name) = replacement {
        lifecycle::kill_session_if_running(&name)?;
        fmt.info(&format!("Killed. Starting new session...{codex_home}"))?;
        fmt.newline()?;
    }
    let session_name = args
        .name
        .clone()
        .unwrap_or_else(|| generate_session_name(Some(&project_root.to_string_lossy())));
    if let Err(error) =
        record_factory_launch_diagnostics(Some(&session_name), &preflight.cas_root, None)
    {
        eprintln!("Warning: could not write factory launch diagnostics: {error}");
    }
    Ok(FactorySessionAction::Launch {
        session_name,
        preflight,
    })
}

fn preflight_factory_launch(
    args: &FactoryArgs,
    cwd: &std::path::Path,
    cas_root: Option<&std::path::Path>,
) -> Result<FactoryPreflight> {
    check_factory_launch(args, cwd, cas_root).map_err(|error| {
        let default_root = cwd.join(".cas");
        match record_factory_launch_diagnostics(
            args.name.as_deref(),
            cas_root.unwrap_or(&default_root),
            Some(&error),
        ) {
            Ok(path) => anyhow::anyhow!("{error:#}\n\nLaunch diagnostics: {}", path.display()),
            Err(log_error) => anyhow::anyhow!(
                "{error:#}\n\nCould not write factory launch diagnostics: {log_error}"
            ),
        }
    })
}

fn record_factory_launch_diagnostics(
    session_name: Option<&str>,
    cas_root: &std::path::Path,
    refusal: Option<&anyhow::Error>,
) -> std::io::Result<std::path::PathBuf> {
    use std::io::Write;

    // daemon.log must remain stderr-only: boot recovery treats nonempty stderr
    // as a daemon failure. Keep launch diagnostics independently discoverable.
    let logging = Config::load(cas_root)
        .ok()
        .and_then(|config| config.logging)
        .unwrap_or_default();
    let log_dir = cas_root.join(&logging.log_dir);
    let path = match session_name {
        Some(name) => crate::ui::factory::session_log_dir(name).join("launch.log"),
        None if crate::store::detect::cas_store_present(cas_root) => {
            log_dir.join("factory-launch.log")
        }
        // A refusal must not create a project's .cas: init treats its presence
        // as initialization. Keep pre-init diagnostics in the host log directory.
        None => dirs::home_dir()
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "home directory unavailable for factory launch diagnostics",
                )
            })?
            .join(".cas")
            .join("logs")
            .join("factory-launch.log"),
    };
    std::fs::create_dir_all(path.parent().expect("launch log directory"))?;
    let now = chrono::Local::now();
    let runtime_log = crate::logging::log_path_for_date(&log_dir, now.date_naive());
    let mut record = format!(
        "\n[{}] Factory launch preflight\n\
         daemon.log records daemon stderr and can be empty.\n\
         Project runtime tracing: {}\n\
         Runtime logs rotate daily using the local date (cas-YYYY-MM-DD.log).\n",
        now.to_rfc3339(),
        runtime_log.display(),
    );
    if !logging.enabled {
        record.push_str("Project runtime file logging is disabled (logging.enabled=false).\n");
    }
    if let Some(error) = refusal {
        record.push_str(&format!("Refused before daemon startup:\n{error:#}\n"));
    } else {
        record.push_str("Preflight passed; daemon startup has not run yet.\n");
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    file.write_all(record.as_bytes())?;
    file.sync_data()?;
    Ok(path)
}

// gate-audit[forward]: Factory launch collects initialization/input failures and target capacity policy; the preflight adapter preserves those diagnostics.
// gate[G-150 launch]: Factory launch preflight policy
fn check_factory_launch(
    args: &FactoryArgs,
    cwd: &std::path::Path,
    cas_root: Option<&std::path::Path>,
) -> Result<FactoryPreflight> {
    let mut failures: Vec<String> = Vec::new();
    let mut notices: Vec<String> = Vec::new();
    let mut missing_cas = false;
    let mut missing_git_repo = false;
    let mut missing_initial_commit = false;
    let mut missing_claude_commit = false;
    let mut missing_mcp_commit = false;

    let resolved_cas_root = match validate_cas_root(cwd, cas_root) {
        Ok(path) => Some(path),
        Err(_) => {
            failures.push("Cassy is not initialized in this project. Run `cas init`.".to_string());
            missing_cas = true;
            None
        }
    };

    if let Some(cas_root) = resolved_cas_root.as_deref() {
        // The shared store identifies the supervisor's main checkout even
        // when launch was requested from a linked worktree with private hooks.
        let project = cas_root.parent().unwrap_or(cwd);
        if GitOperations::detect_repo_root(project).is_ok()
            && let Err(error) = crate::cli::doctor::verify_git_hooks_path(project)
        {
            failures.push(error);
        }
        let config = Config::load(cas_root).unwrap_or_default();
        let policy = crate::factory_target_cache::TargetCachePolicy::from(config.factory());
        // cas-3f93: worker targets on `[factory] scratch_root` fill that
        // filesystem, so it is probed first; the checkout's own follows.
        let scratch_probe = crate::factory_scratch::configured_scratch_root(cas_root)
            .and_then(|root| crate::factory_scratch::existing_ancestor(&root).map(std::path::Path::to_path_buf));
        let scratch_pressure = scratch_probe.as_deref().and_then(|root| {
            match crate::factory_target_cache::capacity_status(root, policy) {
                Ok(capacity) if !capacity.pressure => None,
                result => Some((root, result)),
            }
        });
        let (probed, result) = scratch_pressure
            .unwrap_or_else(|| (cwd, crate::factory_target_cache::capacity_status(cwd, policy)));
        let filesystem = if probed == cwd {
            "filesystem".to_string()
        } else {
            format!("scratch filesystem at {}", probed.display())
        };
        match result {
            Ok(capacity) if capacity.pressure => {
                let warning = format!(
                    "Cargo target-cache disk pressure: {filesystem} is {}% used (factory high watermark {}%, low watermark {}%). Run cas factory gc report --full or --json (MCP gc_report full=true), review cache details, then explicitly run gc_cleanup force=true dry_run=false.",
                    capacity.used_percent,
                    capacity.high_watermark_percent,
                    capacity.low_watermark_percent,
                );
                if args.workers > 0 {
                    failures.push(format!(
                        "{warning} Worker launch is blocked before builds can reach ENOSPC; start supervisor-only with --workers 0 to inspect and reclaim."
                    ));
                } else {
                    notices.push(warning);
                }
            }
            Ok(_) => {}
            Err(error) => notices.push(format!(
                "Cargo target-cache capacity probe unavailable (cleanup will fail closed): {error}"
            )),
        }
    }

    let claude_installed = is_claude_installed();
    let grok_installed = is_grok_installed();
    let codex_supervisor_via_gateway =
        cas_mux::gateway::routes_supervisor_client(resolved_cas_root.as_deref(), "codex");
    let codex_worker_via_gateway = resolved_cas_root
        .as_deref()
        .is_some_and(|root| cas_mux::gateway::routes_worker_client(root, "codex"));

    let supervisor_cli = match resolve_cli_choice(
        "Supervisor CLI",
        args.supervisor_cli_or_default(),
        claude_installed || args.worker_host.is_some(),
        grok_installed || args.worker_host.is_some(),
        || {
            args.worker_host.is_some()
                || if codex_supervisor_via_gateway {
                    cas_factory::probe::codex_binary_present()
                } else {
                    cas_factory::probe::codex_available()
                }
        },
    ) {
        Ok(cli) => Some(cli),
        Err(e) => {
            failures.push(e.to_string());
            None
        }
    };
    let worker_cli = if args.workers > 0 {
        match resolve_cli_choice(
            "Worker CLI",
            args.worker_cli_or_default(),
            claude_installed,
            grok_installed,
            || {
                if codex_worker_via_gateway {
                    cas_factory::probe::codex_binary_present()
                } else {
                    cas_factory::probe::codex_available()
                }
            },
        ) {
            Ok(cli) => Some(cli),
            Err(e) => {
                failures.push(e.to_string());
                None
            }
        }
    } else {
        resolve_cli_choice(
            "Worker CLI",
            args.worker_cli_or_default(),
            claude_installed,
            grok_installed,
            || {
                if codex_worker_via_gateway {
                    cas_factory::probe::codex_binary_present()
                } else {
                    cas_factory::probe::codex_available()
                }
            },
        )
        .ok()
        .or(supervisor_cli)
    };

    let mut enable_worktrees = !args.no_worktrees;
    if enable_worktrees {
        if !GitOperations::is_git_available() {
            if args.workers == 0 {
                enable_worktrees = false;
                notices.push(
                    "Git not found; starting supervisor-only in shared-directory mode. Install git to enable worktree isolation."
                        .to_string(),
                );
            } else {
                failures.push(
                    "Git is required for default factory worktrees. Install git.".to_string(),
                );
            }
        } else {
            match GitOperations::detect_repo_root(cwd) {
                Ok(repo_root) => {
                    let git = GitOperations::new(repo_root);
                    if !git.has_commits().unwrap_or(false) {
                        if args.workers == 0 {
                            enable_worktrees = false;
                            notices.push(
                                "No initial commit detected; starting supervisor-only in shared-directory mode. Create a first commit to enable worktree isolation."
                                    .to_string(),
                            );
                        } else {
                            failures.push(
                                "Repository has no commits. Create an initial commit before starting factory."
                                    .to_string(),
                            );
                            missing_initial_commit = true;
                        }
                    }
                }
                Err(_) => {
                    if args.workers == 0 {
                        enable_worktrees = false;
                        notices.push(
                            "Not in a git repository; starting supervisor-only in shared-directory mode. Run `git init` + first commit to enable worktree isolation."
                                .to_string(),
                        );
                    } else {
                        failures.push(
                            "Default factory mode requires a git repository. Run `git init` or use `cas factory --no-worktrees`."
                                .to_string(),
                        );
                        missing_git_repo = true;
                    }
                }
            }
        }
    }

    // Check if .claude/ is committed (required for worktree-based workers)
    if enable_worktrees && !missing_git_repo && !missing_initial_commit {
        let claude_tracked = crate::bounded_process::Command::new("git")
            .args(["ls-files", "--error-unmatch", ".claude/settings.json"])
            .current_dir(cwd)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

        if !claude_tracked {
            if args.workers > 0 {
                failures.push(
                    ".claude/ directory is not committed. Workers need it in their worktrees."
                        .to_string(),
                );
                missing_claude_commit = true;
            } else {
                notices.push(
                    ".claude/ directory is not committed. Commit it before spawning workers: git add .claude/ CLAUDE.md .mcp.json .gitignore && git commit -m \"Configure Cassy\""
                        .to_string(),
                );
            }
        }
    }

    // Check if .mcp.json is committed (required for worktree-based workers)
    if enable_worktrees && !missing_git_repo && !missing_initial_commit {
        let mcp_tracked = crate::bounded_process::Command::new("git")
            .args(["ls-files", "--error-unmatch", ".mcp.json"])
            .current_dir(cwd)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

        if !mcp_tracked {
            if args.workers > 0 {
                failures.push(
                    ".mcp.json is not committed. Workers need it for MCP tool access in their worktrees."
                        .to_string(),
                );
                missing_mcp_commit = true;
            } else {
                notices.push(
                    ".mcp.json is not committed. Commit it before spawning workers: git add .mcp.json && git commit -m \"Configure CAS MCP\""
                        .to_string(),
                );
            }
        }
    }

    if !failures.is_empty() {
        let details = failures
            .iter()
            .map(|f| format!("  - {f}"))
            .collect::<Vec<_>>()
            .join("\n");

        let mut msg = String::from("Factory preflight failed:\n");
        msg.push_str(&details);

        let mut steps: Vec<String> = Vec::new();
        if missing_git_repo {
            steps.push("git init".to_string());
        }
        if missing_git_repo || missing_initial_commit {
            steps.push("git add .".to_string());
            steps.push("git commit -m \"Initial commit\"".to_string());
        }
        if missing_cas {
            steps.push("cas init".to_string());
        }
        if missing_claude_commit {
            steps.push("git add .claude/ CLAUDE.md .mcp.json .gitignore".to_string());
            steps.push("git commit -m \"Configure Cassy\"".to_string());
        }
        if missing_mcp_commit && !missing_claude_commit {
            steps.push("git add .mcp.json".to_string());
            steps.push("git commit -m \"Configure CAS MCP\"".to_string());
        }
        let launch = if args.no_worktrees {
            "cas factory --no-worktrees"
        } else {
            "cas"
        };
        if !steps.is_empty() {
            steps.push(launch.to_string());
            msg.push_str("\n\nQuick start:");
            for (i, step) in steps.iter().enumerate() {
                msg.push_str(&format!("\n  {}) {}", i + 1, step));
            }
        }
        bail!(msg);
    }

    let resolved_cas_root = resolved_cas_root.expect("preflight must set cas_root on success");
    let lane_capability = if let Some(lane) = args.lane.as_deref() {
        crate::factory_auth_health::collect_lane_capability_context(&resolved_cas_root, lane)
            .map_err(|reason| anyhow::anyhow!("spawn refused: {reason}"))?
    } else {
        crate::factory_auth_health::LaneCapabilityContext::default()
    };

    Ok(FactoryPreflight {
        cas_root: resolved_cas_root,
        supervisor_cli: supervisor_cli.expect("preflight must parse supervisor_cli on success"),
        worker_cli: worker_cli.expect("preflight must parse worker_cli on success"),
        lane_capability,
        enable_worktrees,
        notices,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::factory::FactoryConfig;

    #[test]
    fn worker_host_flag_selects_worker_startup_cas_b674() {
        let parsed = <Cli as clap::Parser>::try_parse_from([
            "cas", "factory", "--worker-host", "cas-train", "--workers", "1", "--new",
        ]);
        assert!(parsed.is_ok());
    }

    #[test]
    fn design_review_lift_refusal_keeps_the_requested_output_contract() {
        use clap::Parser;
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let project = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(project.path()).unwrap();
        for json in [false, true] {
            let cli = Cli::try_parse_from(if json { vec!["cas", "--json"] } else { vec!["cas"] }).unwrap();
            let args = FactoryArgs { command: Some(FactoryCommands::DesignReviewLift {
                epic: "cas-fixture".into(), reason: "fixture QA".into(),
            }), ..Default::default() };
            let error = execute(&args, &cli, Some(&root)).unwrap_err();
            assert!(error.to_string().contains("operator-only"), "{error}");
            assert_eq!(error.downcast_ref::<crate::cli::JsonReportedFailure>().is_some(), json,
                "JSON refusals must emit a single document and suppress a second stdout report");
            assert!(!root.join("operator/epic-design-review-lifts.json").exists());
        }
    }


    #[cfg(unix)]
    #[test]
    fn attach_reuses_session_without_speculative_launch_logs_cas_2688() {
        use crate::ui::factory::{SessionManager, create_metadata, socket_path};
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let project = env.home().join("project");
        let root = crate::store::init_cas_dir(&project).unwrap();
        std::fs::write(
            root.join("config.toml"),
            "[logging]\nlog_dir = 'runtime-traces'\n",
        )
        .unwrap();
        let manager = SessionManager::new();
        manager
            .save_metadata(&create_metadata(
                "running-session",
                std::process::id(),
                "supervisor",
                &[],
                None,
                Some(&project.to_string_lossy()),
                None,
            ))
            .unwrap();
        let _listener =
            std::os::unix::net::UnixListener::bind(socket_path("running-session")).unwrap();
        let session_logs = env.home().join(".cas/logs/factory");
        let session_dirs = || {
            std::fs::read_dir(&session_logs)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect::<std::collections::BTreeSet<_>>()
        };
        let before = session_dirs();
        let mut args = FactoryArgs {
            attach: true,
            // Attaching reuses a daemon; it must not probe a new launch's harness.
            supervisor_cli: Some("invalid-harness".into()),
            no_worktrees: true,
            ..Default::default()
        };
        let action = prepare_factory_session(&args, &project, Some(&root));
        assert_eq!(
            session_dirs(),
            before,
            "attach created a speculative session log directory"
        );
        match action {
            Ok(FactorySessionAction::Attach(name)) => assert_eq!(name, "running-session"),
            Err(error) => panic!("attach ran launch preflight: {error:#}"),
            _ => panic!("live session should be reused"),
        }
        assert!(
            !crate::ui::factory::session_log_dir("running-session")
                .join("launch.log")
                .exists()
        );

        // An actual unnamed launch refusal gets one project-scoped log, not a new session.
        args.legacy = true;
        // Keep the missing-store row outside HOME so its ancestor is not the host .cas.
        let uninitialized = tempfile::tempdir().unwrap();
        env.remove("CAS_ROOT");
        for (cwd, cas_root, refusal_path) in [
            (
                project.as_path(),
                Some(root.as_path()),
                root.join("runtime-traces/factory-launch.log"),
            ),
            (
                uninitialized.path(),
                None,
                env.home().join(".cas/logs/factory-launch.log"),
            ),
        ] {
            for _ in 0..2 {
                let error = prepare_factory_session(&args, cwd, cas_root).err().unwrap();
                let error = format!("{error:#}");
                assert!(
                    !uninitialized.path().join(".cas").exists(),
                    "refusal initialized {}",
                    cwd.display()
                );
                assert!(
                    error.contains(&refusal_path.display().to_string()),
                    "{error}"
                );
            }
            let refusals = std::fs::read_to_string(refusal_path).unwrap();
            assert_eq!(refusals.matches("Refused before daemon startup").count(), 2);
        }
        assert_eq!(
            session_dirs(),
            before,
            "unnamed refusals created session log directories"
        );
    }

    #[test]
    fn preflight_session_diagnostics_retain_refusal_and_runtime_log_cas_c1881() {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let project = env.home().join("project");
        let root = project.join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("config.toml"),
            "[logging]\nlog_dir = 'runtime-traces'\n",
        )
        .unwrap();
        let args = FactoryArgs {
            name: Some("preflight-diagnostics".into()),
            supervisor_cli: Some("invalid-harness".into()),
            no_worktrees: true,
            ..Default::default()
        };
        let session = args.name.as_deref().unwrap();
        let path = crate::ui::factory::session_log_dir(session).join("launch.log");
        let stderr = crate::ui::factory::daemon_log_path(session);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        for previous in ["", "previous daemon stderr\n"] {
            std::fs::write(&stderr, previous).unwrap();
            let previous_diagnostics = std::fs::read_to_string(&path).unwrap_or_default();
            let error = preflight_factory_launch(&args, &project, Some(&root))
                .err()
                .expect("invalid harness must refuse launch");
            let error = format!("{error:#}");
            assert!(error.contains("invalid-harness"), "{error}");
            let diagnostics = std::fs::read_to_string(&path).unwrap();
            assert!(
                diagnostics.starts_with(&previous_diagnostics),
                "{diagnostics}"
            );
            assert!(
                diagnostics.len() > previous_diagnostics.len(),
                "{diagnostics}"
            );
            assert!(diagnostics.contains("invalid-harness"), "{diagnostics}");
            assert!(
                diagnostics.contains("before daemon startup"),
                "{diagnostics}"
            );
            assert!(
                diagnostics.contains(&root.join("runtime-traces").display().to_string()),
                "{diagnostics}"
            );
            assert!(
                regex::Regex::new(r"runtime-traces[/\\]cas-\d{4}-\d{2}-\d{2}\.log")
                    .unwrap()
                    .is_match(&diagnostics),
                "{diagnostics}"
            );

            assert!(error.contains(&path.display().to_string()), "{error}");
            assert_eq!(std::fs::read_to_string(&stderr).unwrap(), previous);
        }
    }

    /// cas-31ec: `cas` exports its build knobs before the factory launch
    /// check runs. With `nice_cargo` and a pinned job count, an operator
    /// terminal carrying exactly what `apply_resource_contention_env` sets
    /// must still pass the operator-only launch gate.
    #[test]
    fn cas_31ec_self_set_build_knobs_do_not_refuse_the_factory_launch() {
        use crate::config::operator_policy::{InvocationContext, operator_action_refusal};
        let factory = crate::config::FactoryConfig {
            nice_cargo: true,
            cargo_build_jobs: "4".to_string(),
            ..Default::default()
        };
        let exported = resource_contention_env(&factory, |_| false);
        let names: Vec<_> = exported.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            names,
            [
                "CAS_FACTORY_CARGO_BUILD_JOBS",
                "CAS_FACTORY_NICE_WORKER",
                "CAS_FACTORY_TOOL_OUTPUT_TOKENS",
            ]
        );
        // Shell overrides win and are not re-exported.
        assert!(resource_contention_env(&factory, |_| true).is_empty());

        let operator = InvocationContext {
            env_names: ["HOME", "PATH", "TERM"]
                .into_iter()
                .chain(names.iter().copied())
                .map(str::to_string)
                .collect(),
            ancestors: vec!["-bash".into(), "/usr/bin/konsole".into()],
            stdin_is_terminal: true,
            stdout_is_terminal: true,
            cgroup: "0::/user.slice/app.slice/app-org.kde.konsole-1.scope/tab(2).scope".into(),
        };
        assert_eq!(
            operator_action_refusal(
                "Launching a factory",
                "run `cas factory` yourself from your own terminal",
                &operator,
            ),
            None
        );
    }

    /// The shell/exec output cap reaches cas-pty through one exported variable:
    /// 4000 tokens by default, nothing at 0 so each harness keeps its own cap.
    #[test]
    fn tool_output_cap_is_exported_from_the_config_key_and_absent_at_zero() {
        let cap = |factory: &crate::config::FactoryConfig| {
            resource_contention_env(factory, |_| false)
                .into_iter()
                .find(|(name, _)| *name == cas_pty::TOOL_OUTPUT_TOKENS_ENV)
                .map(|(_, value)| value)
        };
        let mut factory = crate::config::FactoryConfig::default();
        assert_eq!(cap(&factory).as_deref(), Some("4000"));
        factory.tool_output_tokens = 0;
        assert_eq!(cap(&factory), None);
    }

    #[test]
    fn taste_lane_cli_resolves_fable_5_2_high() {
        let (specs, _) = resolve_lane_worker_specs(
            "taste",
            1,
            &["taste-worker".to_string()],
            false,
            &[],
            &CapabilitySnapshot::default(),
        )
        .unwrap();
        assert_eq!(specs[0].name.as_deref(), Some("taste-worker"));
        assert_eq!(specs[0].cli, cas_mux::SupervisorCli::Claude);
        assert_eq!(specs[0].model.as_deref(), Some("claude-fable-5-2"));
        assert_eq!(specs[0].effort, Some(cas_mux::Effort::High));
    }

    #[test]
    fn supervisor_lane_cli_launch_summary_names_fable_fallback() {
        let registry = cas_factory::embedded_registry().unwrap();
        let now = cas_factory::CapabilitySnapshot::now_ms();
        let mut snapshot = CapabilitySnapshot::default();
        snapshot.record(
            cas_factory::recipe_route_identity(&registry.recipes["claude_opus_5_5_xhigh"], "default"),
            cas_factory::CapabilityEvidence::new(
                cas_factory::CapabilityAvailability::Unavailable,
                now,
            )
            .with_reason("Claude Opus account unavailable"),
        );
        snapshot.record(
            cas_factory::recipe_route_identity(&registry.recipes["claude_fable_5_2_medium"], "default"),
            cas_factory::CapabilityEvidence::new(
                cas_factory::CapabilityAvailability::Available,
                now,
            ),
        );

        let (specs, notice) = resolve_lane_worker_specs(
            "supervisor",
            1,
            &["supervisor-worker".to_string()],
            false,
            &[],
            &snapshot,
        )
        .expect("supervisor fallback should resolve");
        assert_eq!(specs[0].model.as_deref(), Some("claude-fable-5-2"));
        assert_eq!(specs[0].effort, Some(cas_mux::Effort::Medium));
    }

    // EPIC cas-8888 (cas-964a, Phase 3): resolve_cli_choice's Grok arm.
    #[test]
    fn resolve_cli_choice_grok_installed_passes_through() {
        let result = resolve_cli_choice("supervisor", "grok", true, true, || {
            panic!("Grok resolution must not probe Codex")
        });
        assert_eq!(result.unwrap(), cas_mux::SupervisorCli::Grok);
    }

    #[test]
    fn resolve_cli_choice_grok_missing_bails_with_installer_command() {
        let err = resolve_cli_choice("supervisor", "grok", true, false, || {
            panic!("Grok resolution must not probe Codex")
        })
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("'grok' is not installed"), "got: {msg}");
        assert!(
            msg.contains("curl -fsSL https://x.ai/cli/install.sh | bash"),
            "bail message should carry the exact installer command per cas-964a's AC, got: {msg}"
        );
    }

    #[test]
    fn resolve_cli_choice_grok_missing_does_not_silently_fall_back() {
        // An explicit `--cli grok` request that's not installed must bail
        // rather than silently swap to Claude.
        let result = resolve_cli_choice("supervisor", "grok", true, false, || {
            panic!("Grok resolution must not probe Codex")
        });
        assert!(result.is_err());
    }

    /// cas-7199 / cas-a487 (cas-e9e9 decision): missing `claude` must ALWAYS
    /// bail, never silently swap to `codex`. `apply_codex_fallback` is
    /// deliberately one-way and never touches Claude specs.
    #[test]
    fn resolve_cli_choice_claude_missing_never_falls_back_to_codex() {
        let err = resolve_cli_choice("supervisor", "claude", false, true, || {
            panic!("Claude resolution must not probe Codex")
        })
        .unwrap_err();
    }

    /// cas-1c3a: preflight must not classify Codex from binary presence or
    /// rewrite it. The post-cascade resolver owns the binary+auth probe,
    /// codex -> claude fallback, and strict-mode error.
    #[test]
    fn resolve_cli_choice_codex_defers_to_post_cascade_authority() {
        let result = resolve_cli_choice("supervisor", "codex", true, false, || {
            panic!("Codex availability is irrelevant when its Claude fallback is installed")
        });
        assert_eq!(
            result.unwrap(),
            cas_mux::SupervisorCli::Codex,
            "preflight must preserve Codex for apply_codex_fallback to probe"
        );
    }

    #[test]
    fn resolve_cli_choice_codex_available_without_claude_passes_through() {
        let result = resolve_cli_choice("supervisor", "codex", false, false, || true);
        assert_eq!(result.unwrap(), cas_mux::SupervisorCli::Codex);
    }

    #[test]
    fn resolve_cli_choice_codex_and_claude_unavailable_errors_clearly() {
        let err = resolve_cli_choice("Worker CLI", "codex", false, false, || false).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("'codex' is unavailable"), "got: {msg}");
        assert!(
            msg.contains("fallback 'claude' is not installed"),
            "must explain that neither requested nor fallback harness can run: {msg}"
        );
        assert!(
            msg.contains("codex login"),
            "must give Codex remediation: {msg}"
        );
        assert!(
            msg.contains("npm install -g @anthropic-ai/claude-cli"),
            "must give Claude remediation: {msg}"
        );
    }

    #[test]
    fn test_factory_config_default() {
        let config = FactoryConfig::default();
        assert_eq!(config.workers, 0);
        assert!(config.worker_names.is_empty());
        assert!(config.supervisor_name.is_none());
        assert_eq!(config.supervisor_cli, cas_mux::SupervisorCli::Claude);
        assert_eq!(config.worker_cli, cas_mux::SupervisorCli::Claude);
        assert!(config.enable_worktrees);
        assert!(config.worktree_root.is_none());
    }

    #[test]
    fn codex_supervisor_repairs_inherited_claude_recipe_before_pane_launch() {
        let sources = ConfigSources {
            user_config: Some(std::path::PathBuf::from(
                "/nonexistent/user/.cas/config.toml",
            )),
            project_config: Some(std::path::PathBuf::from(
                "/nonexistent/project/.cas/config.toml",
            )),
            cli_flag: Some(cas_mux::SupervisorCli::Codex),
            model_flag: Some("claude-fable-5-1".to_string()),
            effort_flag: Some(cas_mux::Effort::Medium),
            ..ConfigSources::default()
        };
        let mut spec = resolve_supervisor_spec(sources.clone()).unwrap();
        normalize_supervisor_spec(&mut spec, &sources).unwrap();

        assert_eq!(spec.cli, cas_mux::SupervisorCli::Codex);
        assert_eq!(spec.model.as_deref(), Some("gpt-6.3-astra"));
        // Repairing the inherited Claude model also selects Astra 6.3's
        // default effort; the inherited medium value is not explicit here.
        assert_eq!(spec.effort, Some(cas_mux::Effort::High));

        let (supervisor_cli, supervisor_model, supervisor_effort) =
            launch_fields_from_spec(&spec);
        let config = cas_mux::MuxConfig {
            cwd: std::path::PathBuf::from("/tmp/cas-test"),
            workers: 0,
            supervisor_cli,
            supervisor_model,
            supervisor_effort,
            include_director: false,
            ..cas_mux::MuxConfig::default()
        };
        let panes = cas_mux::Mux::factory_pane_configs(&config);
        let (_, supervisor) = panes
            .iter()
            .find(|(name, _)| name == &config.supervisor_name)
            .expect("supervisor pane config must be present");
        let model_idx = supervisor
            .args
            .iter()
            .position(|arg| arg == "--model")
            .expect("Codex supervisor must receive a model argument");
        assert_eq!(
            supervisor.args.get(model_idx + 1).map(String::as_str),
            Some("gpt-6.3-astra")
        );
        assert!(
            supervisor
                .args
                .iter()
                .any(|arg| arg == "model_reasoning_effort=high"),
            "Codex supervisor must receive the resolved Codex effort"
        );
    }

    #[test]
    fn agy_supervisor_without_a_model_override_gets_the_neon_default() {
        let sources = ConfigSources {
            user_config: Some(std::path::PathBuf::from(
                "/nonexistent/user/.cas/config.toml",
            )),
            project_config: Some(std::path::PathBuf::from(
                "/nonexistent/project/.cas/config.toml",
            )),
            cli_flag: Some(cas_mux::SupervisorCli::Agy),
            ..ConfigSources::default()
        };
        let mut spec = resolve_supervisor_spec(sources.clone()).unwrap();
        normalize_supervisor_spec(&mut spec, &sources).unwrap();

        assert_eq!(spec.cli, cas_mux::SupervisorCli::Agy);
        assert_eq!(spec.model.as_deref(), Some("gemini-4-neon-xhigh"));
        assert_eq!(spec.effort, Some(cas_mux::Effort::XHigh));

        // Agy serves other providers' models, so an explicit one is kept.
        let project = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(
            project.path(),
            "[factory.supervisor]\ncli = \"agy\"\nmodel = \"claude-opus-5-5\"\n",
        )
        .unwrap();
        let sources = ConfigSources {
            project_config: Some(project.path().to_path_buf()),
            cli_flag: None,
            ..sources
        };
        let mut spec = resolve_supervisor_spec(sources.clone()).unwrap();
        normalize_supervisor_spec(&mut spec, &sources).unwrap();
        assert_eq!(spec.model.as_deref(), Some("claude-opus-5-5"));
    }

    #[test]
    fn explicit_supervisor_cross_harness_model_refuses_before_pane_launch() {
        let project = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(
            project.path(),
            "[factory.supervisor]\ncli = \"codex\"\nmodel = \"claude-fable-5-1\"\n",
        )
        .unwrap();
        let sources = ConfigSources {
            user_config: Some(std::path::PathBuf::from(
                "/nonexistent/user/.cas/config.toml",
            )),
            project_config: Some(project.path().to_path_buf()),
            ..ConfigSources::default()
        };
        let mut spec = resolve_supervisor_spec(sources.clone()).unwrap();
        let error = normalize_supervisor_spec(&mut spec, &sources)
            .expect_err("explicit Claude model on Codex must be rejected")
            .to_string();
    }

    #[test]
    fn claude_supervisor_repairs_inherited_codex_recipe() {
        let sources = ConfigSources {
            user_config: Some(std::path::PathBuf::from(
                "/nonexistent/user/.cas/config.toml",
            )),
            project_config: Some(std::path::PathBuf::from(
                "/nonexistent/project/.cas/config.toml",
            )),
            model_flag: Some("gpt-5.6-luna".to_string()),
            effort_flag: Some(cas_mux::Effort::XHigh),
            ..ConfigSources::default()
        };
        let mut spec = resolve_supervisor_spec(sources.clone()).unwrap();
        normalize_supervisor_spec(&mut spec, &sources).unwrap();

        assert_eq!(spec.cli, cas_mux::SupervisorCli::Claude);
        assert_eq!(spec.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(spec.effort, Some(cas_mux::Effort::High));
    }

    #[test]
    fn test_factory_args_default_has_attach_false() {
        let args = FactoryArgs::default();
        assert!(!args.attach, "--attach should default to false");
        assert!(!args.start_new, "--new should default to false");
    }

    // cas-2992: --worker-spec flag integration
    #[test]
    fn test_factory_args_worker_spec_field_defaults_empty() {
        let args = FactoryArgs::default();
        assert!(
            args.worker_spec.is_empty(),
            "--worker-spec should default to empty vec"
        );
    }

    #[test]
    fn test_factory_args_worker_spec_feeds_resolve_specs() {
        // Verify that the --worker-spec JSONs are consumed by resolve_specs
        // to produce the correct resolved_worker_specs for a FactoryConfig.
        // This is a unit test of the resolver wiring, not the full execute() flow.
        let worker_spec_json = r#"{"cli":"codex"}"#.to_string();
        let args = FactoryArgs {
            workers: 2,
            worker_spec: vec![worker_spec_json],
            ..FactoryArgs::default()
        };

        let sources = ConfigSources {
            worker_spec_jsons: args.worker_spec.clone(),
            // Skip config files: pass non-existent paths so resolver treats them as absent
            user_config: Some(std::path::PathBuf::from(
                "/nonexistent/user/.cas/config.toml",
            )),
            project_config: Some(std::path::PathBuf::from(
                "/nonexistent/project/.cas/config.toml",
            )),
            ..Default::default()
        };
        let specs =
            resolve_specs(args.workers as usize, sources).expect("resolve_specs should succeed");

        assert_eq!(specs.len(), 2, "should produce one spec per worker");
        // First slot gets the JSON override (codex)
        assert_eq!(
            specs[0].cli,
            cas_mux::SupervisorCli::Codex,
            "first worker spec should be Codex from JSON override"
        );
        // Second slot falls back to builtin default (Claude) since only one spec JSON was given
        assert_eq!(
            specs[1].cli,
            cas_mux::SupervisorCli::Claude,
            "second worker spec should be Claude (builtin default)"
        );
    }

    #[test]
    fn test_factory_args_attach_and_new_are_independent() {
        // Both flags can be set independently
        let mut args = FactoryArgs::default();
        args.attach = true;
        assert!(args.attach);
        assert!(!args.start_new);

        let mut args = FactoryArgs::default();
        args.start_new = true;
        assert!(!args.attach);
        assert!(args.start_new);
    }

    #[test]
    fn test_session_manager_no_sessions() {
        // Characterization: find_session_for_project returns None when no sessions exist
        let manager = crate::ui::factory::SessionManager::new();
        let result = manager
            .find_session_for_project(None, "/nonexistent/project/path")
            .unwrap();
        assert!(result.is_none());
    }

    // ------------------------------------------------------------------
    // cas-c614: single-thread precondition guard tests
    // ------------------------------------------------------------------
    //
    // Scope: `check_single_threaded_precondition` and its parser helper.
    // We do **not** exercise `apply_resource_contention_env` directly
    // here because the `ENV_BRIDGE_INVOKED` OnceLock is process-global
    // and the real `cli::run` call site may already have latched it in
    // other test-harness configurations. The helper-level tests are
    // sufficient to prove that a post-thread-spawn invocation would
    // trip the debug-assert.

    /// Fixture mirroring the shape of a real /proc/<pid>/stat line with
    /// `num_threads = 1`. Field 20 (num_threads) is the fourth numeric
    /// after the closing `)` in this layout.
    #[cfg(target_os = "linux")]
    const PROC_STAT_FIXTURE_1_THREAD: &str = "12345 (cas) S 1 12345 12345 \
        0 -1 4194304 100 0 0 0 10 20 0 0 20 0 1 0 1000000 123456789 1024 \
        18446744073709551615 1 1 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0 0 0 \
        0 0 0 0 0 0 0\n";

    /// Same shape but with `num_threads = 4`.
    #[cfg(target_os = "linux")]
    const PROC_STAT_FIXTURE_4_THREADS: &str = "12345 (cas) S 1 12345 12345 \
        0 -1 4194304 100 0 0 0 10 20 0 0 20 0 4 0 1000000 123456789 1024 \
        18446744073709551615 1 1 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0 0 0 \
        0 0 0 0 0 0 0\n";

    /// Fixture with a comm field containing spaces and inner parens,
    /// which must be handled by splitting on the **last** `)`.
    #[cfg(target_os = "linux")]
    const PROC_STAT_FIXTURE_COMM_WITH_PARENS: &str = "42 (cas (factory)) S \
        1 42 42 0 -1 4194304 100 0 0 0 10 20 0 0 20 0 2 0 1000000 123456789 \
        1024 18446744073709551615 1 1 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0 0 \
        0 0 0 0 0 0 0 0\n";

    #[test]
    #[cfg(target_os = "linux")]
    fn parse_num_threads_from_proc_stat_reads_field_20_when_one() {
        assert_eq!(
            parse_num_threads_from_proc_stat(PROC_STAT_FIXTURE_1_THREAD),
            Some(1)
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn parse_num_threads_from_proc_stat_reads_field_20_when_many() {
        assert_eq!(
            parse_num_threads_from_proc_stat(PROC_STAT_FIXTURE_4_THREADS),
            Some(4)
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn parse_num_threads_from_proc_stat_handles_comm_with_spaces_and_parens() {
        assert_eq!(
            parse_num_threads_from_proc_stat(PROC_STAT_FIXTURE_COMM_WITH_PARENS),
            Some(2)
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn parse_num_threads_from_proc_stat_rejects_malformed() {
        assert_eq!(parse_num_threads_from_proc_stat(""), None);
        assert_eq!(parse_num_threads_from_proc_stat("no closing paren"), None);
        // Truncated after comm — no field 20.
        assert_eq!(parse_num_threads_from_proc_stat("1 (cas) S 1 1"), None);
    }

    /// CORE AC: the guard trips when invoked from a context that has
    /// already spawned a thread. Because the test harness itself may be
    /// multi-threaded (cargo runs tests on a thread pool), asserting
    /// from the test function's own thread is already sufficient proof
    /// that `>= 2` threads visibly trips the check. On non-Linux
    /// `current_num_threads` returns `None` and the helper is
    /// fail-open — in that case the invariant still holds vacuously.
    #[test]
    fn check_single_threaded_precondition_trips_when_threads_spawned() {
        // Spawn and join a helper thread to guarantee at least one
        // additional thread existed while the probe was inflight. On
        // Linux this deterministically produces num_threads >= 2 in
        // /proc/self/stat for the duration of the spawn.
        let handle = std::thread::spawn(|| check_single_threaded_precondition());
        let from_spawned = handle.join().expect("helper thread must join");

        #[cfg(target_os = "linux")]
        {
            // The helper thread itself runs inside a test harness that
            // has >1 OS threads (cargo's test runner + rayon + tokio
            // pools depending on features). So the probe from the
            // spawned worker must observe >1 threads.
            assert!(
                matches!(
                    from_spawned,
                    Err(PreconditionError::ThreadsAlreadySpawned { count }) if count > 1
                ),
                "expected ThreadsAlreadySpawned from spawned thread, got {:?}",
                from_spawned,
            );
        }

        #[cfg(not(target_os = "linux"))]
        {
            // On non-Linux the helper is fail-open; documenting that
            // explicitly so a future port knows it needs a platform-
            // specific probe.
            assert!(
                from_spawned.is_ok(),
                "non-Linux platforms fail-open: check_single_threaded_precondition \
                 must not invent errors it cannot prove",
            );
        }
    }

    /// cas-2567: parse `cas factory` flags the way the CLI does.
    fn parse_factory_flags(flags: &[&str]) -> FactoryArgs {
        use clap::{Args, FromArgMatches};
        let command = FactoryArgs::augment_args(clap::Command::new("cas factory"));
        let matches = command
            .try_get_matches_from(std::iter::once("cas factory").chain(flags.iter().copied()))
            .expect("factory flags parse");
        FactoryArgs::from_arg_matches(&matches).expect("factory args")
    }

    /// cas-2567 (AC1): `--worker-cli claude` must be distinguishable from no
    /// flag, or the stock codex worker floor silently replaces it.
    #[test]
    fn cas_2567_explicit_worker_cli_claude_is_distinguishable_from_no_flag() {
        assert_eq!(parse_factory_flags(&[]).worker_cli, None);
        assert_eq!(
            parse_factory_flags(&["--worker-cli", "claude"])
                .worker_cli
                .as_deref(),
            Some("claude")
        );
        assert_eq!(parse_factory_flags(&[]).worker_cli_or_default(), "claude");
    }

    #[test]
    fn explicit_supervisor_cli_claude_is_distinguishable_from_omission_cas_ef1d() {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let host_cas = env.home().join(".cas");
        std::fs::create_dir_all(&host_cas).unwrap();
        std::fs::write(
            host_cas.join("config.toml"),
            "[llm.supervisor]\nharness = \"codex\"\nmodel = \"gpt-6.3-astra\"\n",
        )
        .unwrap();
        let project = tempfile::tempdir().unwrap();
        let project_cas = project.path().join(".cas");
        std::fs::create_dir_all(&project_cas).unwrap();

        let omitted = parse_factory_flags(&[]);
        assert_eq!(omitted.supervisor_cli, None);
        assert!(!omitted.supervisor_cli_is_explicit());
        assert_eq!(omitted.supervisor_cli_or_default(), "claude");
        let (effective_omitted, from_cli_omitted, _) =
            apply_config_cli_defaults(&omitted, Some(&project_cas));
        assert!(!from_cli_omitted);
        assert_eq!(effective_omitted.supervisor_cli.as_deref(), Some("codex"));

        let explicit = parse_factory_flags(&["--supervisor-cli", "claude"]);
        assert_eq!(explicit.supervisor_cli.as_deref(), Some("claude"));
        assert!(explicit.supervisor_cli_is_explicit());
        let (effective_explicit, from_cli_explicit, _) =
            apply_config_cli_defaults(&explicit, Some(&project_cas));
        assert!(from_cli_explicit);
        assert_eq!(effective_explicit.supervisor_cli.as_deref(), Some("claude"));

        let sources = ConfigSources {
            cli_flag: from_cli_explicit.then_some(cas_mux::SupervisorCli::Claude),
            user_config: Some(host_cas.join("config.toml")),
            project_config: Some(project_cas.join("config.toml")),
            ..ConfigSources::default()
        };
        let mut spec = resolve_supervisor_spec(sources.clone()).unwrap();
        normalize_supervisor_spec(&mut spec, &sources).unwrap();
        assert_eq!(spec.cli, cas_mux::SupervisorCli::Claude);
        assert_eq!(spec.model.as_deref(), Some("claude-opus-5-5"));
    }

    /// cas-2567 (AC1): an explicit Claude reaches the cascade as a flag; an
    /// implicit Claude stays out of it so config layers still decide.
    #[test]
    fn cas_2567_worker_cli_cascade_flag_keeps_an_explicit_claude() {
        use cas_mux::SupervisorCli::{Claude, Codex};
        assert_eq!(worker_cli_cascade_flag(Claude, true), Some(Claude));
        assert_eq!(worker_cli_cascade_flag(Claude, false), None);
        assert_eq!(worker_cli_cascade_flag(Codex, false), Some(Codex));
        assert_eq!(worker_cli_cascade_flag(Codex, true), Some(Codex));
    }

    /// cas-2567 (AC1): a project that defaults its workers to Codex still
    /// launches Claude workers when the operator asks for Claude explicitly.
    #[test]
    fn cas_2567_explicit_claude_overrides_a_codex_project_default() {
        let project = tempfile::tempdir().unwrap();
        let config = project.path().join("config.toml");
        std::fs::write(&config, "[factory.defaults]\ncli = \"codex\"\n").unwrap();
        let sources = |explicit| ConfigSources {
            cli_flag: worker_cli_cascade_flag(cas_mux::SupervisorCli::Claude, explicit),
            user_config: Some(project.path().join("absent-user-config.toml")),
            project_config: Some(config.clone()),
            ..Default::default()
        };
        let explicit = resolve_specs(2, sources(true)).unwrap();
        assert!(
            explicit
                .iter()
                .all(|spec| spec.cli == cas_mux::SupervisorCli::Claude),
            "{explicit:?}"
        );
        let implicit = resolve_specs(2, sources(false)).unwrap();
        assert!(
            implicit
                .iter()
                .all(|spec| spec.cli == cas_mux::SupervisorCli::Codex),
            "without the flag the project default still decides: {implicit:?}"
        );
    }

    /// cas-2567 (AC3): `--worker-spec` names become the initial workers'
    /// names, and a clash is rejected instead of silently ignored.
    #[test]
    fn cas_2567_worker_spec_names_name_the_initial_workers() {
        let named = |name: Option<&str>| cas_mux::WorkerSpec {
            name: name.map(str::to_string),
            ..cas_mux::WorkerSpec::builtin_default()
        };
        let mut names = vec!["gen-one".to_string(), "gen-two".to_string()];
        apply_worker_spec_names(&mut names, &[named(Some("busy-bee")), named(None)], "lead")
            .unwrap();
        assert_eq!(names, vec!["busy-bee".to_string(), "gen-two".to_string()]);

        let mut names = vec!["gen-one".to_string(), "gen-two".to_string()];
        assert!(
            apply_worker_spec_names(&mut names, &[named(Some("gen-two")), named(None)], "lead")
                .is_err(),
            "two workers may not share a name"
        );
        let mut names = vec!["gen-one".to_string()];
        assert!(
            apply_worker_spec_names(&mut names, &[named(Some("lead"))], "lead").is_err(),
            "a worker may not take the supervisor's name"
        );
    }

    /// cas-dc08: generated initial worker names never take the supervisor's
    /// name. Every minion name is asked for, so an unchecked draw would.
    #[test]
    fn generated_worker_names_exclude_the_supervisor_name_cas_dc08() {
        let registry = crate::factory_isolation::WorkerNameRegistry::default();
        let names = generate_worker_names(true, 20, "kevin", &registry);
        assert_eq!(names.len(), 20, "{names:?}");
        assert!(!names.iter().any(|name| name == "kevin"), "{names:?}");
        // A worker host's own name is the final supervisor name, so it is the
        // one workers must avoid.
        let (supervisor, workers) = initial_fleet_names(true, 20, Some("kevin"), &registry);
        assert_eq!(supervisor, "kevin");
        assert_eq!(workers.len(), 20, "{workers:?}");
        assert!(!workers.iter().any(|name| name == "kevin"), "{workers:?}");
    }

    /// cas-dc08 (N1): a name a `--worker-spec` entry gives an initial worker
    /// is checked after it replaces the generated one, against registered
    /// workers, factory branches and the other names in the same launch.
    #[test]
    fn worker_spec_names_keep_clear_of_other_namespaces_cas_dc08() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let project = tempfile::tempdir().unwrap();
        let repo = project.path();
        let git = |args: &[&str]| {
            let output = crate::bounded_process::Command::new("git").args(args).current_dir(repo).output().unwrap();
            assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        };
        git(&["init", "-b", "main"]);
        git(&["-c", "user.name=f", "-c", "user.email=f@example.test", "commit", "--allow-empty", "-m", "base"]);
        git(&["update-ref", "refs/remotes/origin/factory/calm-lark", "HEAD"]);
        let root = crate::store::init_cas_dir(repo).unwrap();
        crate::store::open_agent_store(&root).unwrap().register(&cas_types::Agent::new_with_role(
            "swift-id".into(), "swift".into(), cas_types::AgentRole::Worker)).unwrap();
        let spec = |name: &str| cas_mux::WorkerSpec {
            name: Some(name.to_string()),
            ..cas_mux::WorkerSpec::builtin_default()
        };
        let launch = |spec_names: &[&str]| {
            let mut generated: Vec<String> = (1..=spec_names.len()).map(|at| format!("quick-otter-{at}")).collect();
            let specs: Vec<_> = spec_names.iter().map(|name| spec(name)).collect();
            apply_worker_spec_names(&mut generated, &specs, "lead")?;
            let mut names = crate::factory_isolation::WorkerNameRegistry::load(&root, repo).map_err(anyhow::Error::msg)?;
            refuse_overlapping_worker_names(&mut names, &generated)
        };
        launch(&["brave-owl-88", "keen-fox-1"]).expect("clear names launch");
        for (taken, why) in [
            (&["swift-hawk-3"][..], "registered worker swift"),
            (&["calm-lark-3"][..], "branch factory/calm-lark"),
            (&["keen-fox-1", "keen-fox-1-x"][..], "the first name of this launch"),
        ] {
            let error = launch(taken).expect_err(why).to_string();
            assert!(error.contains("WORKER_NAME_OVERLAPS"), "{why}: {error}");
        }
    }

    /// cas-bd5e0: CLI `--lane` skips local OAuth probes on gateway-only hosts,
    /// verifies gateway-routed harnesses fail-closed, balances frontier lanes
    /// by live hub quota when gateway is enabled, and never reads hub quota
    /// when gateway routing is off (`enabled = false` with `dashboard` set).
    #[cfg(unix)]
    #[test]
    fn cli_lane_uses_gateway_capability_and_quota_without_local_oauth_cas_bd5e0() {
        use std::io::{Read, Write};
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex};

        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        env.remove("CODEX_HOME");
        env.remove("CLAUDE_CONFIG_DIR");
        env.remove(cas_mux::gateway::ROUTE_ENV);

        let project = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(project.path()).unwrap();
        let key = env.home().join("cli-lane-gw.key");
        std::fs::write(&key, "fixture-cli-lane-key\n").unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();

        let gw_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", gw_listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut stream in gw_listener.incoming().flatten() {
                let mut req = [0u8; 2048];
                let _ = stream.read(&mut req);
                let body = r#"{"data":[{"id":"claude-opus-5-5"},{"id":"claude-fable-5-2"},{"id":"gpt-6.3-astra"},{"id":"gpt-6.2-sol"},{"id":"gemini-4-neon-xhigh"}]}"#;
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
            }
        });

        let now = chrono::Utc::now();
        let reset = (now + chrono::Duration::hours(6)).timestamp();
        let observed = now.to_rfc3339();
        let cooldown = (now + chrono::Duration::minutes(20)).to_rfc3339();
        let dash_hits = Arc::new(AtomicUsize::new(0));
        let dash_hits_srv = dash_hits.clone();
        let dash_body = Arc::new(Mutex::new(
            serde_json::json!({"files": [
                {"provider": "claude", "email": "c@example.com", "quota": {"observed_at": observed, "signals": {
                    "Anthropic-Ratelimit-Unified-7d-Utilization": "0.92", "Anthropic-Ratelimit-Unified-7d-Reset": reset
                }}},
                {"provider": "codex", "email": "x@example.com", "id_token": {"plan_type": "pro"}, "quota": {"observed_at": observed, "signals": {
                    "X-Codex-Primary-Window-Minutes": "10080", "X-Codex-Primary-Used-Percent": "25", "X-Codex-Primary-Reset-At": reset
                }}},
                {"provider": "antigravity", "email": "a@example.com", "next_retry_after": cooldown},
            ]})
            .to_string(),
        ));
        let dash_body_srv = dash_body.clone();
        let dash_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dashboard = format!("http://{}", dash_listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut stream in dash_listener.incoming().flatten() {
                let mut req = [0u8; 2048];
                let n = stream.read(&mut req).unwrap_or(0);
                let line = String::from_utf8_lossy(&req[..n])
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_string();
                let body = if line.starts_with("GET /v0/management/auth-files ") {
                    dash_hits_srv.fetch_add(1, Ordering::SeqCst);
                    dash_body_srv.lock().unwrap().clone()
                } else {
                    r#"{"items":[]}"#.to_string()
                };
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
            }
        });

        std::fs::create_dir_all(env.home().join(".cas")).unwrap();
        std::fs::write(
            env.home().join(".cas/config.toml"),
            format!(
                "[factory.gateway]\ndashboard = \"{dashboard}\"\ndashboard_key_file = \"{}\"\n",
                key.display()
            ),
        )
        .unwrap();
        let write_project_gw = |enabled: bool, url: &str| {
            std::fs::write(
                root.join("config.toml"),
                format!(
                    "[factory.gateway]\nenabled = {enabled}\nendpoint = \"{url}\"\nkey_file = \"{}\"\n",
                    key.display()
                ),
            )
            .unwrap();
        };
        write_project_gw(true, &endpoint);

        // 1. Gateway-only host with zero local OAuth logins on a stock project
        //    (no `[llm.worker]` override): `apply_config_cli_defaults` fills
        //    `effective_args.worker_cli = Some("codex")` with `worker_cli_explicit = false`,
        //    all 5 lanes resolve through Home Gateway, and frontier lanes pick
        //    Codex (75% left vs Claude 8%).
        for (lane, expected_cli, expected_model) in [
            ("standard", cas_mux::SupervisorCli::Codex, "gpt-6.3-astra"),
            ("heavy", cas_mux::SupervisorCli::Codex, "gpt-6.3-astra"),
            ("taste", cas_mux::SupervisorCli::Claude, "claude-fable-5-2"),
            ("light", cas_mux::SupervisorCli::Codex, "gpt-6.2-sol"),
            ("supervisor", cas_mux::SupervisorCli::Claude, "claude-opus-5-5"),
        ] {
            let raw_args = FactoryArgs {
                lane: Some(lane.to_string()),
                workers: 2,
                ..Default::default()
            };
            let (effective_args, _, worker_cli_explicit) =
                apply_config_cli_defaults(&raw_args, Some(&root));
            assert_eq!(
                effective_args.worker_cli.as_deref(),
                Some("codex"),
                "stock config must populate codex worker default without marking explicit"
            );
            assert!(!worker_cli_explicit, "{lane}");
            let ctx = crate::factory_auth_health::collect_lane_capability_context(&root, lane)
                .unwrap_or_else(|e| panic!("lane {lane} failed on gateway-only host: {e}"));
            assert!(ctx.any_gateway_harness, "{lane}");
            let (specs, notice) = resolve_cli_lane_specs(
                &root,
                effective_args.lane.as_deref().unwrap(),
                effective_args.workers as usize,
                &["w-1".into(), "w-2".into()],
                worker_cli_explicit,
                &effective_args.worker_spec,
                &ctx,
            )
            .unwrap_or_else(|e| panic!("resolve_cli_lane_specs({lane}) failed: {e}"));
            assert_eq!(specs.len(), 2, "{lane}");
            assert_eq!(specs[0].cli, expected_cli, "{lane}: {notice}");
            assert_eq!(specs[0].model.as_deref(), Some(expected_model), "{lane}: {notice}");
        }

        // Negative control: explicit `--worker-cli` (including `claude` or `codex`)
        // combined with `--lane` MUST be rejected.
        let std_ctx_for_reject =
            crate::factory_auth_health::collect_lane_capability_context(&root, "standard").unwrap();
        for explicit_cli in ["claude", "codex"] {
            let explicit_args = FactoryArgs {
                lane: Some("standard".to_string()),
                worker_cli: Some(explicit_cli.to_string()),
                workers: 1,
                ..Default::default()
            };
            let (effective_explicit, _, worker_cli_explicit) =
                apply_config_cli_defaults(&explicit_args, Some(&root));
            assert!(worker_cli_explicit, "{explicit_cli}");
            let err = resolve_cli_lane_specs(
                &root,
                effective_explicit.lane.as_deref().unwrap(),
                effective_explicit.workers as usize,
                &["w-reject".into()],
                worker_cli_explicit,
                &effective_explicit.worker_spec,
                &std_ctx_for_reject,
            )
            .expect_err("explicit --worker-cli combined with --lane must be refused");
            assert!(!err.to_string().is_empty(), "{explicit_cli}");
        }

        // Flip headroom so Claude leads -> standard and heavy shift to Claude.
        *dash_body.lock().unwrap() = serde_json::json!({"files": [
            {"provider": "claude", "email": "c@example.com", "quota": {"observed_at": observed, "signals": {
                "Anthropic-Ratelimit-Unified-7d-Utilization": "0.15", "Anthropic-Ratelimit-Unified-7d-Reset": reset
            }}},
            {"provider": "codex", "email": "x@example.com", "id_token": {"plan_type": "pro"}, "quota": {"observed_at": observed, "signals": {
                "X-Codex-Primary-Window-Minutes": "10080", "X-Codex-Primary-Used-Percent": "70", "X-Codex-Primary-Reset-At": reset
            }}},
            {"provider": "antigravity", "email": "a@example.com", "next_retry_after": cooldown},
        ]})
        .to_string();
        let std_ctx =
            crate::factory_auth_health::collect_lane_capability_context(&root, "standard").unwrap();
        let (std_specs, _) = resolve_cli_lane_specs(
            &root,
            "standard",
            1,
            &["w-claude".into()],
            false,
            &[],
            &std_ctx,
        )
        .unwrap();
        assert_eq!(std_specs[0].cli, cas_mux::SupervisorCli::Claude);
        assert_eq!(std_specs[0].model.as_deref(), Some("claude-opus-5-5"));

        // 2. Unreachable gateway fails closed before any worker spec resolves.
        let closed = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        write_project_gw(true, &format!("http://{closed}"));
        let err = crate::factory_auth_health::collect_lane_capability_context(&root, "standard")
            .expect_err("unreachable gateway must fail closed for CLI --lane");
        assert!(!err.is_empty());

        // 3. Direct mode (`enabled = false`) with `dashboard` still set:
        //    no frontier harness routes via gateway, and `resolve_cli_lane_specs`
        //    never touches the hub dashboard.
        write_project_gw(false, &endpoint);
        assert!(!cas_mux::gateway::routes_worker_client(&root, "claude"));
        assert!(!cas_mux::gateway::routes_worker_client(&root, "codex"));
        assert!(!cas_mux::gateway::routes_worker_client(&root, "agy"));
        let hits_before = dash_hits.load(Ordering::SeqCst);
        let registry = cas_factory::registry().unwrap();
        let now_ms = cas_factory::CapabilitySnapshot::now_ms();
        let mut direct_snapshot = CapabilitySnapshot::default();
        for recipe in registry
            .recipes
            .values()
            .filter(|recipe| recipe.harness == cas_mux::SupervisorCli::Claude)
        {
            direct_snapshot.record(
                cas_factory::recipe_route_identity(recipe, "default"),
                cas_factory::CapabilityEvidence::new(
                    cas_factory::CapabilityAvailability::Available,
                    now_ms,
                ),
            );
        }
        let direct_ctx = crate::factory_auth_health::LaneCapabilityContext {
            snapshot: direct_snapshot,
            gateway_models_by_cli: std::collections::HashMap::new(),
            any_gateway_harness: false,
        };
        let (direct_specs, _) = resolve_cli_lane_specs(
            &root,
            "standard",
            1,
            &["w-direct".into()],
            false,
            &[],
            &direct_ctx,
        )
        .unwrap();
        assert_eq!(direct_specs[0].cli, cas_mux::SupervisorCli::Claude);
        assert_eq!(
            dash_hits.load(Ordering::SeqCst),
            hits_before,
            "direct-mode CLI --lane must not query hub dashboard"
        );
    }
}

// Application bindings keep MCP and daemon services out of the workflows.
mod workflow_bindings {
    use std::path::{Path, PathBuf};

    use anyhow::Result;
    use cas_store::AgentStore;
    use cas_types::{Agent, Task, Verification, VerificationDispatch, WorkTarget};

    use crate::factory_autostaff;
    use crate::factory_binary_skew::{BinarySkewHooks, ServingState};
    use crate::factory_candidate_queue;
    use crate::factory_delivery_wake::{
        DeliveryReconciler, DeliveryWakeHooks, GitProbe,
    };
    use crate::factory_session_scope::{self, SessionScopeHooks};
    use crate::factory_standby;
    use crate::mcp::tools::core::task::{
        self,
        lifecycle::{close_ops, supervisor_push},
        repo_context,
    };
    use crate::mcp::{CasCore, CasService};
    use crate::ops::workflow_host::Host;
    use crate::ui::factory::daemon::runtime::{ci_watch, teams};
    use crate::ui::factory::{self as ui, SessionMetadata};

    impl DeliveryWakeHooks for Host {
        fn worker_supervisor_id(
            &self,
            agents: &dyn AgentStore,
            session: Option<&str>,
        ) -> Option<String> {
            supervisor_push::resolve_worker_supervisor(agents, session).map(|owner| owner.agent_id)
        }

        fn live_session_supervisors(&self, agents: &dyn AgentStore, session: &str) -> Vec<String> {
            crate::mcp::tools::service::orphan_recovery::live_session_supervisors(agents, session)
        }

        fn notice_recipient_id(&self, agents: &dyn AgentStore, session: Option<&str>) -> String {
            supervisor_push::resolve_notice_recipient(agents, session).id
        }

        fn supervisor_prefix(&self) -> &'static str {
            crate::mcp::tools::core::guidance::supervisor_prefix()
        }

        fn default_branch(&self, project: &Path) -> Result<String, String> {
            repo_context::resolve_default_branch(project)
        }

        fn effective_work_target(&self, task: &Task, epic: Option<&Task>) -> Option<WorkTarget> {
            close_ops::effective_close_work_target(task, epic)
        }

        fn parent_branch(
            &self,
            worktree: Option<String>,
            epic_branch: Option<String>,
            epic_target: Option<String>,
            project: &Path,
        ) -> Result<String, String> {
            close_ops::resolve_close_parent_branch(worktree, epic_branch, epic_target, project)
        }

        fn repo_context(
            &self,
            root: &Path,
            target: &WorkTarget,
        ) -> Result<(PathBuf, String), String> {
            let context = repo_context::resolve_repo_context(root, target)?;
            Ok((context.repo_root, context.target_branch))
        }

        fn repo_answers_to(&self, project: &Path, selector: &str) -> bool {
            repo_context::repo_answers_to(project, selector)
        }

        fn lead_only_merge_target(&self, root: &Path, task: &Task) -> Option<String> {
            let tasks = crate::store::open_task_store(root).ok()?;
            crate::mcp::tools::core::workflow::worktree_ops::merge_target::lead_only_merge_target(
                root, tasks.as_ref(), task,
            )
        }

        fn branch_matches(&self, branch: &str, assignee: &str, task_id: &str) -> bool {
            crate::mcp::tools::core::workflow::task_delivery_branch_matches(
                branch, assignee, task_id,
            )
        }

        fn commit_claims_another_task(&self, project: &Path, sha: &str, task: &Task) -> bool {
            let identity = close_ops::task_commit_identity(task, None);
            close_ops::task_attribution::commit_claims_another_task(project, sha, &identity)
        }

        fn task_owned_by_project(
            &self,
            task: &Task,
            root: &Path,
            project_id: Option<&str>,
        ) -> bool {
            task::task_owned_by_project(task, root, project_id)
        }

        fn is_release_train(&self, epic: &Task) -> bool {
            task::retired_trains::is_release_train(epic)
        }

        fn normalize_target(&self, target: &str) -> String {
            ci_watch::normalize_external_target_branch(target).to_string()
        }

        fn local_workflow_defined(&self, project: &Path, selector: &str) -> bool {
            ci_watch::local_workflow_defined(project, selector)
        }

        fn tip_ci_state(&self, project: &Path, sha: &str) -> &'static str {
            crate::mcp::tools::core::workflow::standing_ci_reads(|| {
                crate::mcp::tools::core::workflow::delivery_tip_ci_conclusion(sha, project)
            })
        }

        fn git_probe(&self, project: &Path, args: &[&str]) -> Option<GitProbe> {
            let args: Vec<_> = args.iter().map(|arg| arg.to_string()).collect();
            let output = ci_watch::run_external_git_command(project, &args).ok()?;
            Some(GitProbe {
                success: output.success,
                stdout: output.stdout,
            })
        }

        fn published_tip(&self, project: &Path, task: &Task) -> Option<(String, String)> {
            close_ops::parked_push::published_tip(project, task)
        }

        fn pushed_continuation(&self, project: &Path, task: &Task) -> Option<(String, String)> {
            close_ops::parked_push::pushed_continuation(project, task)
        }

        fn stage_landing_candidates(
            &self,
            root: &Path,
            project: &Path,
            target: &str,
            parked: &[crate::factory_delivery_wake::Parked],
        ) -> Result<(), String> {
            crate::mcp::tools::core::workflow::stage_parked(root, project, target, parked)
        }

        fn close_approved(
            &self,
            root: &Path,
            dispatch: Option<&VerificationDispatch>,
            legacy: Option<&Verification>,
        ) -> cas_store::Result<bool> {
            Ok(close_ops::close_cycle_verdict(root, dispatch, legacy)?
                .is_some_and(|verdict| verdict.status == cas_types::VerificationStatus::Approved))
        }

        fn reconciler(&self, root: &Path, agent: &Agent) -> Result<Box<dyn DeliveryReconciler>> {
            use crate::mcp::daemon::{EmbeddedDaemon, EmbeddedDaemonConfig};
            // The embedded daemon supplies the automatic verifier for a reconciled delivery.
            let daemon = EmbeddedDaemon::new(EmbeddedDaemonConfig {
                cas_root: root.to_path_buf(),
                cloud_sync_enabled: false,
                ..Default::default()
            });
            let core =
                CasCore::with_daemon(root.to_path_buf(), None, Some(std::sync::Arc::new(daemon)));
            core.bind_agent_identity(
                agent.id.clone(),
                crate::mcp::AgentIdentitySource::ServerInternal,
            )
            .map_err(|error| anyhow::anyhow!(error.to_string()))?;
            Ok(Box::new(core))
        }
    }

    impl BinarySkewHooks for Host {
        fn serving_state(&self, root: &Path, front_pid: u32) -> Option<ServingState> {
            let state = crate::mcp::serving_state(root, front_pid)?;
            Some(ServingState {
                backend_pid: state.backend_pid,
                harness_pid: state.harness_pid,
                backend_version: state.backend_version,
                front_version: state.front_version,
                front_build: state.front_build,
                deferred: state.deferred.is_some(),
                #[cfg(target_os = "linux")]
                front_pid: state.front_pid,
                #[cfg(target_os = "linux")]
                front_starttime: state.front_starttime,
                #[cfg(target_os = "linux")]
                backend_starttime: state.backend_starttime,
            })
        }
    }

    impl SessionScopeHooks for Host {
        fn decode_metadata(
            &self,
            bytes: &[u8],
        ) -> serde_json::Result<Box<dyn factory_session_scope::SessionMetadata>> {
            Ok(Box::new(serde_json::from_slice::<SessionMetadata>(bytes)?))
        }

        fn valid_session_name(&self, session: &str) -> bool {
            ui::valid_session_name(session)
        }
    }

    /// One autostaff pass's operator-authority spawner.
    struct AutostaffSpawner {
        service: CasService,
        ctx: crate::ops::fleet::FleetContext,
    }

    impl factory_autostaff::WorkerSpawner for AutostaffSpawner {
        fn spawn_worker(
            &self,
            request: serde_json::Value,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + '_>> {
            Box::pin(async move {
                let request = serde_json::from_value(request).map_err(|error| error.to_string())?;
                self.service
                    .factory_spawn_workers_in(&self.ctx, request)
                    .await
                    .map(|_| ())
                    .map_err(|error| error.message.to_string())
            })
        }
    }

    impl factory_autostaff::AutostaffHooks for crate::ops::delivery_host::Host {
        fn spawner(
            &self,
            _pass: &factory_autostaff::PolicyPass,
            root: &Path,
            session: &str,
        ) -> Box<dyn factory_autostaff::WorkerSpawner> {
            let core = CasCore::with_daemon(root.to_path_buf(), None, None);
            let service = CasService::new(
                core,
                #[cfg(feature = "mcp-proxy")]
                None,
            );
            let ctx = crate::ops::fleet::FleetContext::operator(session);
            Box::new(AutostaffSpawner { service, ctx })
        }

        fn morning_reply(&self, message: String) -> serde_json::Result<String> {
            serde_json::to_string(&ui::OperatorReplyPayload {
                answered_ids: Vec::new(),
                schema_version: 2,
                reply_to: None,
                message,
                summary: "Autostaff morning report".to_string(),
                device_id: "*".to_string(),
                operator_label: None,
                kind: ui::OperatorTurnKind::Status,
                options: Vec::new(),
                attachments: Vec::new(),
                reply_to_session: None,
                task_id: None,
            })
        }
    }

    impl factory_standby::StandbyResumer for crate::ops::delivery_host::Host {
        fn resume_from_env(&self, root: PathBuf, session: &str) -> factory_standby::ResumeFuture<'_> {
            let session = session.to_owned();
            Box::pin(async move {
                let core = CasCore::with_daemon(root, None, None);
                CasService::new(
                    core,
                    #[cfg(feature = "mcp-proxy")]
                    None,
                )
                .standby_resume_from_env(&session)
                .await
            })
        }
    }

    impl factory_candidate_queue::CandidateQueueHooks for crate::ops::delivery_host::Host {
        fn strip_deleted_suffix(&self, path: PathBuf) -> PathBuf {
            ui::strip_deleted_suffix(path)
        }

        fn candidate_task_dir(&self, root: &Path, task: &str) -> Result<PathBuf> {
            crate::cli::qa::candidate_task_dir(root, task)
        }

        fn provisioner_executable(&self) -> Result<PathBuf> {
            ui::provisioner_executable()
        }
    }

    impl crate::factory_permission_relay::PermissionRelayHooks for crate::ops::delivery_host::Host {
        fn redact_credentials(&self, text: &str) -> String {
            crate::mcp::tools::service::agent_search_system::system::redact_known_credentials(text)
        }

        fn lock_inbox(&self, path: &Path) -> Result<std::fs::File> {
            teams::open_locked_inbox(path)
        }

        fn replace_inbox(&self, path: &Path, contents: &[u8]) -> std::io::Result<()> {
            teams::replace_inbox_file(path, contents)
        }
    }

    impl crate::factory_isolation::IsolationHooks for Host {
        fn caller_prefix(&self) -> &'static str {
            crate::mcp::tools::core::guidance::caller_prefix()
        }
    }

    impl crate::factory_context_reset::TranscriptReader for crate::ops::delivery_host::Host {
        fn jsonl_tail(&self, path: &Path, window: u64) -> Option<(u64, String)> {
            crate::mcp::tools::service::worker_liveness::read_jsonl_tail(path, window)
        }
    }
}
