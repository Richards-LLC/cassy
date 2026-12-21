//! Spawn spec resolution: model/harness validation, lane specs, account recommendation and warnings.

use super::*;

/// cas-28a4 (GH #71): which worker CLI a model slug belongs to.
///
/// Deliberately conservative — an unrecognized slug returns `None` and is
/// accepted as-is, because this gate exists to catch obviously-crossed wires
/// (a Claude slug queued onto Codex), not to police the model catalog and
/// reject a model the day it ships.
pub(super) fn cli_for_model_slug(model: &str) -> Option<cas_mux::SupervisorCli> {
    cas_factory::model_harness(model)
}

/// cas-28a4 (GH #71): reject a model slug that belongs to a different CLI than
/// the one being spawned, naming both sides and the fix.
pub(super) fn validate_model_matches_cli(cli: cas_mux::SupervisorCli, model: &str) -> Result<(), String> {
    // Antigravity serves Gemini, Claude and open models under one route.
    if cli == cas_mux::SupervisorCli::Agy {
        return Ok(());
    }
    match cli_for_model_slug(model) {
        Some(model_cli) if model_cli != cli => Err(format!(
            "invalid spawn_workers combination: model {model:?} is a {} model but \
             cli={} was requested. \
             Pass cli={} to spawn it on its own harness, or choose a {} model (e.g. {}).",
            model_cli.backend().name(),
            cli.backend().name(),
            model_cli.backend().name(),
            cli.backend().name(),
            default_worker_model_for_cli(cli),
        )),
        _ => Ok(()),
    }
}

pub(super) fn is_frontier_model(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    model.contains("opus") || model.contains("fable") || model.contains("mythos")
}

pub(super) fn format_effort(effort: Option<cas_mux::Effort>) -> String {
    effort
        .map(|e| e.to_string())
        .unwrap_or_else(|| "(backend default)".to_string())
}

/// Build a JSON-serialized [`cas_mux::WorkerSpec`] from optional string overrides
/// supplied via the MCP `spawn_workers` action or the cloud protocol.
///
/// Returns `Err(String)` when a parameter value is invalid.
#[cfg(any(test, feature = "test-support"))]
pub fn build_spawn_spec_json(
    cli: Option<&str>,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<String, String> {
    build_spawn_spec_json_with_project_config(cli, model, effort, None)
}

pub fn build_spawn_spec_json_with_project_config(
    cli: Option<&str>,
    model: Option<&str>,
    effort: Option<&str>,
    project_config: Option<std::path::PathBuf>,
) -> Result<String, String> {
    let mut specs =
        build_spawn_specs_with_project_config(1, cli, model, effort, None, None, project_config)?;
    let spec = specs
        .pop()
        .ok_or_else(|| "failed to resolve worker spec: no worker slots returned".to_string())?;
    serde_json::to_string(&spec).map_err(|e| format!("failed to serialize WorkerSpec: {e}"))
}

/// Resolve provisional lane specs so account selection can precede the final
/// account-aware route decision.
///
/// Lane mode may still carry per-worker identity/account metadata, but it may
/// not smuggle in a partial explicit recipe through `workers=[...]`. Reject
/// those fields before queueing so the lane's fallback policy remains
/// unambiguous and explicit recipes retain their fail-closed behavior.
pub fn build_lane_spawn_specs(
    slots: usize,
    lane: &str,
    config_dir: Option<&str>,
    workers_json: Option<&str>,
    snapshot: &cas_factory::CapabilitySnapshot,
) -> Result<(Vec<cas_mux::WorkerSpec>, String, Vec<String>), String> {
    build_lane_spawn_specs_with_quota(
        slots,
        lane,
        config_dir,
        workers_json,
        snapshot,
        None,
        chrono::Utc::now(),
    )
}

/// Same as [`build_lane_spawn_specs`], incorporating live Home Gateway quota
/// headroom for frontier lanes (`standard`/`heavy`).
pub fn build_lane_spawn_specs_with_quota(
    slots: usize,
    lane: &str,
    config_dir: Option<&str>,
    workers_json: Option<&str>,
    snapshot: &cas_factory::CapabilitySnapshot,
    quota: Option<&crate::provider_quota::ProviderQuotaSnapshot>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(Vec<cas_mux::WorkerSpec>, String, Vec<String>), String> {
    let worker_spec_jsons = parse_spawn_worker_specs(workers_json, slots)?;
    if slots == 0 {
        return Err("lane spawn requires at least one worker slot".to_string());
    }
    validate_lane_request(lane, false, false, false).map_err(|error| error.to_string())?;

    let mut effective_snapshot = snapshot.clone();
    let (preferred, excluded) = crate::factory_auth_health::apply_frontier_quota_preference(
        lane,
        &mut effective_snapshot,
        quota,
        now,
    )?;

    // Bind direct-mode Codex accounts before consulting local model
    // availability. Pass an empty snapshot ONLY to detect direct-mode Codex
    // pre-binding; per-model cooldown fallback resolves strictly against
    // populated snapshots (`effective_snapshot` below or `account_snapshot` in
    // `resolve_lane_account_models_with_quota`).
    let primary = cas_factory::resolve_lane_with_preference(
        lane,
        &cas_factory::CapabilitySnapshot::default(),
        &preferred,
        &excluded,
    )
    .map_err(|error| error.to_string())?;
    let codex_uses_hub_catalogue = snapshot.availability.iter().any(|(identity, evidence)| {
        identity.harness == "codex"
            && evidence
                .reason
                .as_deref()
                .is_some_and(|reason| reason.starts_with(crate::factory_auth_health::HUB_CATALOGUE_EVIDENCE))
    });
    let decision = if primary.spec.cli == cas_mux::SupervisorCli::Codex && !codex_uses_hub_catalogue {
        primary
    } else {
        cas_factory::resolve_lane_with_preference(
            lane,
            &effective_snapshot,
            &preferred,
            &excluded,
        )
        .map_err(|error| error.to_string())?
    };
    let decisions: Vec<_> = (0..slots).map(|_| decision.clone()).collect();
    let recipe_id = decisions
        .first()
        .ok_or_else(|| "lane spawn has no worker slots".to_string())?
        .recipe_id
        .clone();
    let mut warnings = decisions
        .iter()
        .flat_map(|decision| decision.warnings.iter().cloned())
        .collect::<Vec<_>>();
    let mut specs = decisions
        .into_iter()
        .map(|decision| decision.spec)
        .collect::<Vec<_>>();

    for spec in &mut specs {
        if let Some(config_dir) = config_dir {
            spec.config_dir = Some(config_dir.to_string());
        }
    }

    for (slot, json) in worker_spec_jsons.iter().enumerate() {
        let value: serde_json::Value = serde_json::from_str(json)
            .map_err(|error| format!("invalid workers JSON entry: {error}"))?;
        let Some(object) = value.as_object() else {
            return Err("invalid workers JSON: every entry must be an object".to_string());
        };
        let explicit_fields = ["cli", "model", "effort"]
            .into_iter()
            .filter(|field| object.get(*field).is_some_and(|value| !value.is_null()))
            .collect::<Vec<_>>();
        if !explicit_fields.is_empty() {
            return Err(format!(
                "lane={:?} cannot be combined with explicit {} recipe field(s) in workers[{}]; choose lane= or an explicit cli/model/effort recipe",
                lane.trim(),
                explicit_fields.join(", "),
                slot
            ));
        }
        if let Some(name) = object.get("name") {
            let name = name
                .as_str()
                .ok_or_else(|| format!("invalid workers[{slot}].name: expected a string"))?;
            specs[slot].name = Some(name.to_string());
        }
        if let Some(config_dir) = object.get("config_dir") {
            let config_dir = config_dir
                .as_str()
                .ok_or_else(|| format!("invalid workers[{slot}].config_dir: expected a string"))?;
            specs[slot].config_dir = Some(config_dir.to_string());
        }
    }

    // Each decision currently has the same static warning set per slot. Keep
    // the receipt concise while retaining every distinct warning from a
    // capability-aware resolver.
    warnings.sort();
    warnings.dedup();
    Ok((specs, recipe_id, warnings))
}

/// Resolve one worker spec per spawn slot, applying the batch fields as
/// defaults and the optional `workers=[{...}]` entries as the final cascade
/// layer. This deliberately reuses `cas_factory::resolve_specs` rather than
/// introducing an MCP-only interpretation of worker configuration.
pub fn build_spawn_specs_with_project_config(
    slots: usize,
    cli: Option<&str>,
    model: Option<&str>,
    effort: Option<&str>,
    config_dir: Option<&str>,
    workers_json: Option<&str>,
    project_config: Option<std::path::PathBuf>,
) -> Result<Vec<cas_mux::WorkerSpec>, String> {
    resolve_spawn_specs_with_project_config(
        slots,
        cli,
        model,
        effort,
        config_dir,
        workers_json,
        project_config,
    )
    .map(|(specs, ..)| specs)
}

/// Canonical model ID for a frontier harness's bare unpinned default so hub
/// model-scoped cooldowns and `/v1/models` checks match canonical model IDs
/// (for example `claude-opus-5-6` instead of the short `opus` alias).
pub(super) fn canonical_frontier_model_for_cli(cli: cas_mux::SupervisorCli) -> String {
    if cli == cas_mux::SupervisorCli::Claude
        && let Ok(candidates) = cas_factory::lane_candidate_harnesses("standard")
        && let Some((_, models)) = candidates.into_iter().find(|(candidate, _)| *candidate == cli)
        && let Some(model) = models.into_iter().next()
    {
        return model;
    }
    default_worker_model_for_cli(cli).to_string()
}

pub(super) fn resolve_spawn_specs_with_project_config(
    slots: usize,
    cli: Option<&str>,
    model: Option<&str>,
    effort: Option<&str>,
    config_dir: Option<&str>,
    workers_json: Option<&str>,
    project_config: Option<std::path::PathBuf>,
) -> Result<(Vec<cas_mux::WorkerSpec>, String, Vec<bool>), String> {
    resolve_spawn_specs_with_project_config_and_quota(
        slots,
        cli,
        model,
        effort,
        config_dir,
        workers_json,
        project_config,
        None,
        &[],
        chrono::Utc::now(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_spawn_specs_with_project_config_and_quota(
    slots: usize,
    cli: Option<&str>,
    model: Option<&str>,
    effort: Option<&str>,
    config_dir: Option<&str>,
    workers_json: Option<&str>,
    project_config: Option<std::path::PathBuf>,
    quota: Option<&crate::provider_quota::ProviderQuotaSnapshot>,
    unavailable_frontier: &[(cas_mux::SupervisorCli, String)],
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(Vec<cas_mux::WorkerSpec>, String, Vec<bool>), String> {
    let worker_spec_jsons = parse_spawn_worker_specs(workers_json, slots)?;
    let parsed_cli = parse_spawn_cli(cli)?;
    let parsed_effort = parse_spawn_effort(effort)?;

    // cas-28a4 (GH #71): an explicitly requested cli/model pair that crosses
    // harnesses is rejected here — before anything is queued — instead of
    // surfacing as workers that boot on the wrong CLI.
    if let (Some(requested_cli), Some(model)) = (parsed_cli, model) {
        validate_model_matches_cli(requested_cli, model)?;
    }

    let sources = cas_factory::ConfigSources {
        project_config: project_config.clone(),
        cli_flag: parsed_cli,
        model_flag: model.map(String::from),
        effort_flag: parsed_effort,
        config_dir_flag: config_dir.map(String::from),
        worker_spec_jsons: worker_spec_jsons.clone(),
        ..Default::default()
    };
    let llm = cas_factory::configured_worker_llm_defaults(&sources)
        .map_err(|error| format!("failed to resolve worker LLM config: {error}"))?;
    let configured: Vec<(bool, bool, bool)> = (0..slots)
        .map(|slot| {
            Ok((
                cas_factory::worker_slot_cli_configured(slot, &sources)
                    .map_err(|e| format!("failed to inspect worker cli config: {e}"))?,
                cas_factory::worker_slot_effort_configured(slot, &sources)
                    .map_err(|e| format!("failed to inspect worker effort config: {e}"))?,
                cas_factory::worker_slot_model_configured(slot, &sources)
                    .map_err(|e| format!("failed to inspect worker model config: {e}"))?,
            ))
        })
        .collect::<Result<_, String>>()?;
    let mut specs = cas_factory::resolve_specs(slots, sources)
        .map_err(|e| format!("failed to resolve worker spec: {e}"))?;
    let opencode_accepted_efforts = configured_opencode_efforts(project_config.as_deref())?;
    let mut source_notices = Vec::new();
    // Slots whose model is only the registry's stock default, the one kind of
    // model that may fall back when an account's catalogue lacks it (cas-3857).
    let mut registry_model = Vec::new();

    // Apply role fallbacks only to fields omitted by factory recipes and
    // the request. Lane requests bypass this cascade entirely.
    for (slot, spec) in specs.iter_mut().enumerate() {
        let override_value = worker_spec_jsons
            .get(slot)
            .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok());
        let override_has = |field| {
            override_value
                .as_ref()
                .and_then(|value| value.get(field))
                .is_some_and(|value| !value.is_null())
        };
        let cli_explicit = cli.is_some() || override_has("cli");
        let model_explicit = model.is_some() || override_has("model");
        let effort_explicit = effort.is_some() || override_has("effort");
        let (configured_cli, configured_effort, configured_model) = configured[slot];
        let source = |explicit, factory, llm| {
            if explicit {
                "explicit"
            } else if factory {
                "factory config"
            } else if llm {
                "llm config"
            } else {
                "registry"
            }
        };
        let mut cli_source = source(cli_explicit, configured_cli, llm.cli.is_some());

        if !cli_explicit
            && !configured_cli
            && let Some(cli) = llm.cli
        {
            spec.cli = cli;
        }
        if !cli_explicit
            && !configured_cli
            && llm.cli.is_none()
            && !model_explicit
            && !configured_model
            && llm.model.is_none()
            && let Some(quota) = quota
        {
            let claude_model = canonical_frontier_model_for_cli(cas_mux::SupervisorCli::Claude);
            let codex_model = canonical_frontier_model_for_cli(cas_mux::SupervisorCli::Codex);
            let agy_model = canonical_frontier_model_for_cli(cas_mux::SupervisorCli::Agy);
            let frontier = [
                (cas_mux::SupervisorCli::Claude, Some(claude_model.as_str())),
                (cas_mux::SupervisorCli::Codex, Some(codex_model.as_str())),
                (cas_mux::SupervisorCli::Agy, Some(agy_model.as_str())),
            ];
            let (ordered, mut excluded) = quota.order_standard_workers(&frontier, now);
            let mut chosen = None;
            for candidate in ordered {
                if let Some((_, reason)) = unavailable_frontier
                    .iter()
                    .find(|(cli, _)| *cli == candidate)
                {
                    excluded.push((candidate, reason.clone()));
                    continue;
                }
                chosen = Some(candidate);
                break;
            }
            let Some(chosen) = chosen else {
                let reasons = excluded
                    .into_iter()
                    .map(|(_, reason)| reason)
                    .collect::<Vec<_>>()
                    .join("; ");
                return Err(format!(
                    "spawn refused: no eligible frontier provider available ({reasons})"
                ));
            };
            spec.cli = chosen;
            if chosen != cas_mux::SupervisorCli::Claude {
                cli_source = if quota.is_ok() { "quota" } else { "gateway" };
            }
        } else if !cli_explicit && !configured_cli && llm.cli.is_none()
            && let Some(cli) = spec.model.as_deref().or(llm.model.as_deref()).and_then(cli_for_model_slug)
        {
            spec.cli = cli;
        }
        // cas-28a4 (GH #71): an unambiguous per-worker model slug is the
        // strongest per-slot statement of intent when cli was omitted.
        let requested_model = override_value
            .as_ref()
            .and_then(|value| value.get("model"))
            .and_then(serde_json::Value::as_str)
            .or(model);
        if !cli_explicit {
            if let Some(model_cli) = requested_model.and_then(cli_for_model_slug) {
                if model_cli != spec.cli {
                    tracing::info!(
                        target: "cas::factory",
                        requested_model = %requested_model.unwrap_or_default(),
                        resolved_cli = %spec.cli.backend().name(),
                        model_cli = %model_cli.backend().name(),
                        slot = slot + 1,
                        "cas-28a4: explicit model slug overrides the resolved default cli"
                    );
                    spec.cli = model_cli;
                    cli_source = "explicit model";
                }
            }
        }
        // Resolve the final harness before inheriting its role recipe. A
        // Codex role default must not supply model/effort to OpenCode (or
        // another harness) selected by explicit input or factory config.
        let llm_applies = llm.cli.is_none_or(|cli| cli == spec.cli);
        let mut model_source = source(
            model_explicit,
            configured_model,
            llm_applies && llm.model.is_some(),
        );
        if !model_explicit
            && !configured_model
            && llm_applies
            && let Some(model) = &llm.model
        {
            spec.model = Some(model.clone());
        }
        if !model_explicit
            && !configured_model
            && spec
                .model
                .as_deref()
                .and_then(cli_for_model_slug)
                .is_some_and(|model_cli| model_cli != spec.cli)
        {
            spec.model = None;
            model_source = "registry";
        }
        if !model_explicit && spec.model.is_none() {
            spec.model = Some(default_worker_model_for_cli(spec.cli).to_string());
        }
        let llm_effort = llm.effort.filter(|_| {
            llm_applies
                && llm.model.as_deref().is_none_or(|model| {
                    spec.model.as_deref().is_some_and(|chosen| model.eq_ignore_ascii_case(chosen))
                })
        });
        let effort_source = source(effort_explicit, configured_effort, llm_effort.is_some());
        if !effort_explicit
            && !configured_effort
            && let Some(effort) = llm_effort
        {
            spec.effort = Some(effort);
        }

        // Static registry policy is authoritative and always runs before the
        // route-specific OpenCode support/receipt checks below. This makes a
        // malformed recipe fail with one stable policy reason while keeping
        // the hosted pre-queue gate authoritative for otherwise valid routes.
        resolve_worker_recipe(
            spec,
            !effort_explicit && !configured_effort && llm_effort.is_none(),
        )
        .map_err(|error| error.to_string())?;
        if spec.cli == cas_mux::SupervisorCli::OpenCode {
            let model = spec.model.as_deref().ok_or_else(|| {
                "cli=opencode requires a configured provider/model selector".to_string()
            })?;
            match opencode_route_for_selector(model)? {
                OpenCodeRoute::Local => validate_opencode_effort(
                    model,
                    spec.effort,
                    opencode_accepted_efforts.as_deref(),
                )?,
                OpenCodeRoute::HostedTokenPlan | OpenCodeRoute::HostedPayg => {
                    let lane = hosted_lane_for_selector(model)?;
                    hosted_serving_identity(model)?;
                    validate_hosted_effort_for_lane(lane, spec.effort)?;
                }
                // `hosted` is a T8-only receipt spelling and cannot be
                // selected for a new spawn because it does not pin billing.
                OpenCodeRoute::Hosted => {
                    return Err(
                        "OpenCode hosted selector uses a legacy route identity; choose explicit qwencloud/qwen3.8-max or alibaba/qwen3.8-max"
                            .to_string(),
                    );
                }
            }
        }
        registry_model.push(model_source == "registry");
        source_notices.push(format!(
            "slot {}: cli={cli_source}, model={model_source}, effort={effort_source}",
            slot + 1,
        ));
    }
    Ok((
        specs,
        format!("\nWorker spec sources: {}", source_notices.join("; ")),
        registry_model,
    ))
}

/// Decode MCP's JSON-array field while keeping the shared resolver responsible
/// for the actual WorkerSpec field schema and validation.
pub(super) fn parse_spawn_worker_specs(raw: Option<&str>, slots: usize) -> Result<Vec<String>, String> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let values: Vec<serde_json::Value> = serde_json::from_str(raw).map_err(|error| {
        format!("invalid workers JSON: expected an array of worker specs: {error}")
    })?;
    if values.len() > slots {
        return Err(format!(
            "workers has {} entries but this spawn has only {slots} worker slot(s)",
            values.len()
        ));
    }
    values
        .into_iter()
        .map(|value| {
            if !value.is_object() {
                return Err("invalid workers JSON: every entry must be an object".to_string());
            }
            serde_json::to_string(&value)
                .map_err(|error| format!("failed to serialize worker override: {error}"))
        })
        .collect()
}

/// Lane label recorded per spawned worker: the requested lane, else
/// `"explicit"` when the caller supplied a cli/model/effort recipe (batch-wide
/// or in that slot's `workers[]` entry), else `None` for a pure config-cascade
/// default.
pub(super) fn spawn_slot_lanes(
    lane: Option<&str>,
    batch_explicit: bool,
    workers_json: Option<&str>,
    slots: usize,
) -> Vec<Option<String>> {
    let overrides = parse_spawn_worker_specs(workers_json, slots).unwrap_or_default();
    (0..slots)
        .map(|slot| {
            if let Some(lane) = lane {
                return Some(lane.trim().to_string());
            }
            let slot_explicit = overrides
                .get(slot)
                .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok())
                .is_some_and(|value| {
                    ["cli", "model", "effort"]
                        .into_iter()
                        .any(|field| value.get(field).is_some_and(|v| !v.is_null()))
                });
            (batch_explicit || slot_explicit).then(|| "explicit".to_string())
        })
        .collect()
}

pub(super) fn spawn_worker_entries_len(raw: Option<&str>) -> Result<Option<usize>, String> {
    let Some(raw) = raw else { return Ok(None) };
    let values: Vec<serde_json::Value> = serde_json::from_str(raw).map_err(|error| {
        format!("invalid workers JSON: expected an array of worker specs: {error}")
    })?;
    if values.is_empty() {
        return Err("workers must contain at least one worker spec".to_string());
    }
    Ok(Some(values.len()))
}

pub fn recommend_spawn_accounts(
    specs: &mut [cas_mux::WorkerSpec], lane_request: bool, factory: &crate::config::FactoryConfig, policy: &crate::config::AccountsConfig,
    now: chrono::DateTime<chrono::Utc>,
    collect: impl FnMut(crate::accounts::Provider) -> std::io::Result<Vec<crate::account_registry::Account>>,
) -> Result<String, String> {
    recommend_spawn_accounts_with_gateway(specs, lane_request, factory, policy, now, |_| false, None, collect)
}

/// Same as [`recommend_spawn_accounts`], skipping local OAuth account discovery
/// and selection for harnesses routed through the Home Gateway. Those workers
/// authenticate with the hub client key and use a neutral shared base directory
/// (`~/.cas/<provider>-base`, when present) or default config directory for
/// hooks/MCP/sessions only.
#[allow(clippy::too_many_arguments)]
pub fn recommend_spawn_accounts_with_gateway(
    specs: &mut [cas_mux::WorkerSpec], lane_request: bool, factory: &crate::config::FactoryConfig, policy: &crate::config::AccountsConfig,
    now: chrono::DateTime<chrono::Utc>,
    gateway_routed: impl Fn(cas_mux::SupervisorCli) -> bool,
    home: Option<&std::path::Path>,
    mut collect: impl FnMut(crate::accounts::Provider) -> std::io::Result<Vec<crate::account_registry::Account>>,
) -> Result<String, String> {
    let mut notices = Vec::new();
    if !gateway_routed(cas_mux::SupervisorCli::Codex)
        && let Some(directory) = factory.codex_home.as_deref().map(str::trim).filter(|dir| !dir.is_empty())
    {
        for (slot, spec) in specs.iter_mut().enumerate() {
            if spec.cli == cas_mux::SupervisorCli::Codex && spec.config_dir.is_none() {
                spec.config_dir = Some(directory.to_string());
                notices.push(format!("codex slot {} account={directory} source=factory.codex_home", slot + 1));
            }
        }
    }
    for (provider, cli) in [(crate::accounts::Provider::Claude, cas_mux::SupervisorCli::Claude),
        (crate::accounts::Provider::Codex, cas_mux::SupervisorCli::Codex)] {
        if gateway_routed(cli) {
            if !specs.iter().any(|spec| spec.cli == cli) {
                continue;
            }
            let neutral_base = home
                .map(|home| provider.base_dir(home))
                .filter(|dir| dir.is_dir());
            let mut used_neutral = false;
            let mut used_default = false;
            let mut kept_explicit = false;
            for spec in specs.iter_mut().filter(|spec| spec.cli == cli) {
                if spec.config_dir.is_none() {
                    spec.requester_config_dir = None;
                    spec.requester_secure_storage_dir = None;
                    if let Some(base) = neutral_base.as_ref() {
                        spec.config_dir = Some(base.to_string_lossy().into_owned());
                        used_neutral = true;
                    } else {
                        used_default = true;
                    }
                } else {
                    kept_explicit = true;
                }
            }
            if let Some(base) = neutral_base.filter(|_| used_neutral) {
                notices.push(format!(
                    "{} routed via home gateway (neutral base {}; local OAuth skipped)",
                    provider.name(),
                    base.display(),
                ));
            } else if used_default {
                notices.push(format!(
                    "{} routed via home gateway (default config dir; local OAuth skipped)",
                    provider.name(),
                ));
            } else if kept_explicit {
                notices.push(format!(
                    "{} routed via home gateway (explicit config_dir; local OAuth skipped)",
                    provider.name(),
                ));
            }
            continue;
        }
        let automatic = |spec: &cas_mux::WorkerSpec| spec.cli == cli && spec.config_dir.is_none();
        if !specs.iter().any(automatic) { continue }
        let accounts = match collect(provider) {
            Ok(rows) => rows,
            Err(error) => {
                notices.push(format!("{} recommendation unavailable: {error}", provider.name()));
                Vec::new()
            }
        };
        let selection = crate::account_selection::launch_choice(&accounts, provider, now, policy);
        let inherited = |spec: &cas_mux::WorkerSpec| spec.requester_config_dir.as_deref()
            .map(str::trim).filter(|dir| !dir.is_empty()).map(std::path::PathBuf::from);
        let exhausted = |spec: &cas_mux::WorkerSpec| {
            inherited(spec).or_else(|| accounts.iter().find(|account| account.name == "main")
                .map(|account| account.folder.clone()))
                .filter(|dir| selection.exhausted_folder(dir, now))
        };
        let unresolved = |spec: &cas_mux::WorkerSpec| automatic(spec)
            && !(lane_request && cli == cas_mux::SupervisorCli::Codex
                && inherited(spec).is_some() && exhausted(spec).is_none());
        let excluded = || selection.excluded_notice(now);
        if selection.all_exhausted() {
            return Err(format!("No {} worker can start: all configured accounts are exhausted ({}). Wait for capacity or select an eligible account.", provider.name(), excluded()));
        }
        if let Some(recommended) = selection.recommended.as_ref() {
            if !specs.iter().any(unresolved) { continue }
            for spec in specs.iter_mut().filter(|spec| unresolved(spec)) {
                if let Some(inherited) = spec.requester_config_dir.as_deref() {
                    notices.push(format!("{} recommended over inherited {inherited}", provider.name()));
                }
                spec.config_dir = Some(recommended.account.folder.to_string_lossy().into_owned());
            }
            notices.push(format!("{} recommended account={} ({}): {}{}", provider.name(), recommended.account.display_name,
                recommended.account.folder.display(), recommended.reason, crate::account_selection::evidence(recommended.account, now)));
        } else {
            if let Some(folder) = specs.iter().filter(|spec| automatic(spec)).find_map(exhausted) {
                return Err(format!("No {} worker can start: {} has exhausted capacity and no eligible alternate is available ({}). Wait for capacity or select an eligible account.",
                    provider.name(), folder.display(), excluded()));
            }
            if !specs.iter().any(unresolved) { continue }
            let why = excluded();
            notices.push(format!("{}: no eligible account ({}); using default/inherited account", provider.name(), if why.is_empty() { "no accounts found" } else { &why }));
        }
    }
    Ok(notices.into_iter().map(|notice| format!("\nAccount selection: {notice}")).collect())
}

/// Automatic accounts may fall through to another eligible subscription;
/// explicit accounts and factory.codex_home remain binding choices.
pub fn resolve_spawn_lane_accounts(
    lane: &str,
    specs: &mut [cas_mux::WorkerSpec],
    automatic: &[bool],
    snapshot: &cas_factory::CapabilitySnapshot,
    hub_models: Option<&[String]>,
    policy: &crate::config::AccountsConfig,
    now: chrono::DateTime<chrono::Utc>,
    collect: impl FnOnce() -> std::io::Result<Vec<crate::account_registry::Account>>,
) -> Result<(String, Vec<String>), String> {
    resolve_spawn_lane_accounts_with_quota(
        lane,
        specs,
        automatic,
        snapshot,
        hub_models,
        None,
        policy,
        now,
        collect,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn resolve_spawn_lane_accounts_with_quota(
    lane: &str,
    specs: &mut [cas_mux::WorkerSpec],
    automatic: &[bool],
    snapshot: &cas_factory::CapabilitySnapshot,
    hub_models: Option<&[String]>,
    quota: Option<&crate::provider_quota::ProviderQuotaSnapshot>,
    policy: &crate::config::AccountsConfig,
    now: chrono::DateTime<chrono::Utc>,
    collect: impl FnOnce() -> std::io::Result<Vec<crate::account_registry::Account>>,
) -> Result<(String, Vec<String>), String> {
    let original = match crate::factory_auth_health::resolve_lane_account_models_with_quota(
        lane, specs, snapshot, hub_models, quota, now,
    ) {
        Ok(decision) => return Ok(decision),
        Err(error) => error,
    };
    if hub_models.is_some()
        || !specs.iter().zip(automatic).any(|(spec, automatic)| *automatic && spec.cli == cas_mux::SupervisorCli::Codex)
    {
        return Err(original);
    }
    let accounts = collect().map_err(|_| original.clone())?;
    let mut account_notices = Vec::new();
    for (spec, automatic) in specs.iter_mut().zip(automatic) {
        if !automatic || spec.cli != cas_mux::SupervisorCli::Codex { continue; }
        let supported = accounts.iter().filter(|account| {
            let mut candidate = spec.clone();
            candidate.config_dir = Some(account.folder.to_string_lossy().into_owned());
            account.provider == crate::accounts::Provider::Codex
                && crate::factory_auth_health::resolve_lane_account_models_with_quota(
                    lane,
                    std::slice::from_mut(&mut candidate),
                    snapshot,
                    hub_models,
                    quota,
                    now,
                )
                .is_ok()
        }).cloned().collect::<Vec<_>>();
        if let Some(choice) = crate::account_selection::launch_choice(&supported, crate::accounts::Provider::Codex, now, policy).recommended {
            account_notices.push(format!("Automatic Codex account {} verifies lane {lane}", choice.account.folder.display()));
            spec.config_dir = Some(choice.account.folder.to_string_lossy().into_owned());
        }
    }
    let (recipe, mut warnings) = crate::factory_auth_health::resolve_lane_account_models_with_quota(
        lane, specs, snapshot, hub_models, quota, now,
    )?;
    warnings.extend(account_notices);
    Ok((recipe, warnings))
}

/// cas-05cee: link each worker account's empty shared slots before its
/// worker starts, and record what was linked or still needs a person in the
/// spawn receipt. Never refuses the spawn.
pub(super) fn spawn_account_links_notice(specs: &[cas_mux::WorkerSpec], home: &std::path::Path) -> String {
    use std::path::PathBuf;
    let mut seen: Vec<(crate::accounts::Provider, PathBuf)> = Vec::new();
    let mut lines = Vec::new();
    for spec in specs {
        let provider = match spec.cli {
            cas_mux::SupervisorCli::Claude => crate::accounts::Provider::Claude,
            cas_mux::SupervisorCli::Codex => crate::accounts::Provider::Codex,
            _ => continue,
        };
        let Some(dir) = spec.config_dir.as_deref().or(spec.requester_config_dir.as_deref()) else {
            continue;
        };
        let dir = dir.strip_prefix("~/").map_or_else(|| PathBuf::from(dir), |rest| home.join(rest));
        if seen.contains(&(provider, dir.clone())) {
            continue;
        }
        seen.push((provider, dir.clone()));
        match crate::account_links::ensure(provider, home, &dir) {
            Ok(ensured) => lines.extend(crate::account_links::notices(provider, home, &dir, &ensured)),
            Err(error) => lines.push(format!(
                "Warning: could not link shared items in {}: {error:#}",
                crate::account_links::short(home, &dir)
            )),
        }
    }
    lines.into_iter().map(|line| format!("\nAccount links: {line}")).collect()
}

pub fn spawn_specs_summary(specs: &[cas_mux::WorkerSpec], worker_names: &[String]) -> String {
    specs
        .iter()
        .enumerate()
        .map(|(slot, spec)| {
            let name = spec
                .name
                .as_deref()
                .or_else(|| worker_names.get(slot).map(String::as_str))
                .map_or_else(|| format!("slot {}", slot + 1), str::to_string);
            let account = spec
                .config_dir
                .as_deref()
                .or(spec.requester_config_dir.as_deref())
                .unwrap_or("(default/inherited)");
            format!(
                "{name}: {} model={} effort={} account={account}",
                spec.cli.backend().name(),
                spec.model.as_deref().unwrap_or("(backend default)"),
                format_effort(spec.effort),
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

pub(super) fn spawn_spec_warning(model_explicit: bool, effort_explicit: bool, spec_json: &str) -> String {
    let mut warnings = Vec::new();
    if !model_explicit || !effort_explicit {
        let omitted = match (model_explicit, effort_explicit) {
            (false, false) => "model=/effort=",
            (false, true) => "model=",
            (true, false) => "effort=",
            (true, true) => unreachable!("warning requires at least one omitted field"),
        };
        match serde_json::from_str::<cas_mux::WorkerSpec>(spec_json) {
            Ok(spec) => {
                warnings.push(format!(
                    "Warning: spawn_workers omitted {omitted}; resolved to {}/{}/{} — pass model=/effort= explicitly to tier the spawn.",
                    spec.cli.backend().name(),
                    spec.model.as_deref().unwrap_or("(backend default)"),
                    format_effort(spec.effort)
                ));
            }
            Err(_) => warnings.push(format!(
                "Warning: spawn_workers omitted {omitted}; pass model=/effort= explicitly to tier the spawn."
            )),
        }
    }
    if !model_explicit {
        if let Ok(spec) = serde_json::from_str::<cas_mux::WorkerSpec>(spec_json) {
            if spec.model.as_deref().is_some_and(is_frontier_model) {
                warnings.push(format!(
                    "Warning: resolved worker model {} is frontier-tier but model= was omitted; pass model= explicitly to acknowledge the cost/risk.",
                    spec.model.as_deref().unwrap_or("unknown")
                ));
            }
        }
    }
    if warnings.is_empty() {
        String::new()
    } else {
        format!("\n{}", warnings.join("\n"))
    }
}

/// Render the existing omitted model/effort notice for every resolved worker
/// spec. A multi-worker request may resolve to different harnesses, so keeping
/// this per-spec prevents the receipt from silently dropping the policy
/// fallback that the legacy single-spec response exposed.
pub(super) fn spawn_specs_warning(
    model_explicit: bool,
    effort_explicit: bool,
    specs: &[cas_mux::WorkerSpec],
) -> String {
    specs
        .iter()
        .map(|spec| {
            let spec_json = serde_json::to_string(spec)
                .expect("WorkerSpec must serialize after queue payload serialization");
            spawn_spec_warning(model_explicit, effort_explicit, &spec_json)
        })
        .collect()
}

/// Lane resolution supplies a complete recipe, including model and effort.
/// Do not emit the legacy omitted-field warning for that request shape: it
/// falsely tells operators that a lane's model was an accidental fallback and
/// obscures the lane receipt they actually selected.
pub(super) fn spawn_warning_for_request(
    lane_requested: bool,
    model_explicit: bool,
    effort_explicit: bool,
    legacy_single_spec_payload: bool,
    spec_json: &str,
    specs: &[cas_mux::WorkerSpec],
) -> String {
    if lane_requested {
        String::new()
    } else if legacy_single_spec_payload {
        spawn_spec_warning(model_explicit, effort_explicit, spec_json)
    } else {
        spawn_specs_warning(model_explicit, effort_explicit, specs)
    }
}

/// The factory context an MCP caller acts in: this process's factory
/// session, supervisor ownership and role, and its own account dirs.
pub(super) fn mcp_fleet_context() -> FleetContext {
    FleetContext {
        factory_session: current_factory_session(),
        owned_workers: supervisor_owned_workers(),
        supervisor_authorized: crate::harness_policy::is_supervisor_from_env(),
        requester_from_env: true,
    }
}

pub(super) fn current_factory_session() -> Option<String> {
    std::env::var("CAS_FACTORY_SESSION")
        .ok()
        .filter(|s| !s.trim().is_empty())
}

pub(super) fn factory_session_uses_local_merge(session: Option<&str>) -> bool {
    session
        .and_then(read_session_metadata)
        .is_some_and(|metadata| metadata.delivery_mode == cas_types::DeliveryMode::LocalMerge)
}

pub(super) fn factory_session_pinned_epic_branch(
    session: Option<&str>,
    tasks: &[cas_types::Task],
) -> Option<String> {
    let metadata = read_session_metadata(session?)?;
    let epic_id = metadata
        .pinned_epic_id
        .as_deref()
        .or(metadata.epic_id.as_deref())
        .map(str::trim)
        .filter(|id| !id.is_empty())?;
    let epic = tasks.iter().find(|task| task.id == epic_id)?;
    epic.deliverables
        .work_target
        .as_ref()
        .map(|target| target.target_branch.trim())
        .filter(|branch| !branch.is_empty())
        .map(str::to_string)
        .or_else(|| {
            epic.branch
                .as_deref()
                .map(str::trim)
                .filter(|branch| !branch.is_empty())
                .map(str::to_string)
        })
}
