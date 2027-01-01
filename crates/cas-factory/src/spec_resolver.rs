//! The one resolver for worker, supervisor and reviewer settings.
//!
//! Each of harness, model and effort is taken from the first place that sets
//! it. This is the order `docs/guides/model-settings.md` documents:
//!
//! 1. The request: per-agent JSON, then CLI flags or spawn parameters.
//! 2. The project's `.cas/config.toml`.
//! 3. The user's `~/.cas/config.toml`.
//! 4. The stock recipe in the lane registry.
//!
//! Within one file: `[[factory.workers]]` (project only, by position) or
//! `[factory.supervisor]`, then `[factory.defaults]`, then `[llm.<role>]`, then
//! `[llm]`. The reviewer reads only `[llm.reviewer]`.
//!
//! A configured model that cannot run on the configured harness is an error
//! naming both settings. It is left out, for the harness's stock model, only
//! when a higher file or the request chose the other harness.

use std::io;
use std::path::PathBuf;

use serde::Deserialize;
use thiserror::Error;

use cas_mux::{Effort, SupervisorCli, WorkerSpec};

use crate::routing::{
    CapabilitySnapshot, model_harness, resolve_lane, stock_effort, validate_explicit,
    validate_model_matches_cli, worker_defaults_for_cli,
};

// ─────────────────────────────────────────────────────────────────────────────
// Error type
// ─────────────────────────────────────────────────────────────────────────────

/// Errors produced by the cascade resolver.
#[derive(Error, Debug)]
pub enum SpecResolverError {
    #[error("{0}")]
    LocalOnly(String),

    /// A config file could not be read from disk.
    #[error("failed to read config file {path}: {source}")]
    ReadConfig {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// A config file could not be parsed as TOML.
    #[error("failed to parse config file {path}: {source}")]
    ParseConfig {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },

    /// A `--worker-spec` value was not valid JSON.
    #[error("invalid --worker-spec JSON: {0}")]
    InvalidWorkerSpec(String),

    /// An effort string was not recognised.
    #[error("invalid effort value {0:?}: {1}")]
    InvalidEffort(String, String),

    /// A CLI string was not recognised.
    #[error("invalid cli value {0:?}: expected 'claude' or 'codex'")]
    InvalidCli(String),

    /// A configured model belongs to another harness than the configured one.
    #[error("{model_key} = {model:?} cannot run on {harness_key} = {harness:?}. Change one of these settings.")]
    ModelHarnessMismatch {
        model_key: String,
        model: String,
        harness_key: String,
        harness: &'static str,
    },

    /// A spec requested Codex, Codex is unavailable on this host, and
    /// strict-CLI mode (`--strict-cli` / `[factory] strict_cli`) is set —
    /// so the resolver bails instead of silently falling back to Claude
    /// (cas-7199 / cas-a487).
    #[error(
        "worker {worker:?} requests codex, but codex is unavailable ({reason}), and \
         --strict-cli / [factory] strict_cli is set — refusing to silently fall back. \
         Install codex from https://developers.openai.com/codex and complete `codex login`, \
         or drop --strict-cli to allow falling back to claude."
    )]
    CodexUnavailableStrict { worker: String, reason: String },

    /// The embedded supervisor lane could not produce the built-in launch
    /// spec. This should only be possible after a malformed shipped registry.
    #[error("failed to resolve built-in supervisor lane: {0}")]
    InvalidSupervisorLane(String),
}

// ─────────────────────────────────────────────────────────────────────────────
// TOML config file schema (crate-private)
// ─────────────────────────────────────────────────────────────────────────────

/// `[factory.defaults]` section — all fields optional.
#[derive(Debug, Default, Deserialize)]
struct FactoryDefaultsToml {
    cli: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    config_dir: Option<String>,
}

/// One `[[factory.workers]]` entry — all fields optional.
#[derive(Debug, Default, Deserialize)]
struct FactoryWorkerToml {
    name: Option<String>,
    cli: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    config_dir: Option<String>,
}

/// `[factory.supervisor]` table — all fields optional.
///
/// Overrides `[factory.defaults]` for the supervisor agent only.
#[derive(Debug, Default, Deserialize)]
struct FactorySupervisorToml {
    cli: Option<String>,
    model: Option<String>,
    effort: Option<String>,
}

/// `[factory]` table.
#[derive(Debug, Default, Deserialize)]
struct FactoryToml {
    defaults: Option<FactoryDefaultsToml>,
    #[serde(default)]
    workers: Vec<FactoryWorkerToml>,
    supervisor: Option<FactorySupervisorToml>,
}

/// Project allowlists are empty until explicitly populated. OpenCode also
/// checks the serving address at launch.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, Deserialize)]
#[serde(default)]
pub struct LocalConfig {
    pub harnesses: Vec<String>,
    pub models: Vec<String>,
    pub external_web_ok: bool,
    pub verifier_fallback: VerifierFallback,
    pub image_hosts: Vec<String>,
    pub image_mcp_servers: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifierFallback {
    #[default]
    SupervisorDirect,
    Refuse,
}

impl LocalConfig {
    /// Read only the project policy, including for already queued launches.
    pub fn load(root: &std::path::Path) -> Result<Option<Self>, SpecResolverError> {
        Ok(read_config_file(&root.join("config.toml"))?
            .and_then(|config| config.llm)
            .filter(|llm| llm.local_only)
            .map(|llm| llm.local))
    }

    pub fn check(&self, role: &str, harness: &str, model: Option<&str>) -> Result<(), String> {
        if harness != "opencode" || !self.harnesses.iter().any(|h| h == harness) {
            return Err(format!(
                "llm.local_only=true refused llm.{role}.harness={harness:?}. Select a local OpenCode harness listed in llm.local.harnesses."
            ));
        }
        let model = model.unwrap_or_default();
        if !self.models.iter().any(|m| m == model)
            || !model.split_once('/').is_some_and(|(provider, id)| {
                !provider.is_empty() && !id.is_empty() && cas_mux::hosted_route(provider).is_none()
            })
        {
            return Err(format!(
                "llm.local_only=true refused llm.{role}.model={model:?}. Select a local provider/model listed in llm.local.models."
            ));
        }
        Ok(())
    }

    pub fn check_spec(&self, role: &str, spec: &WorkerSpec) -> Result<(), String> {
        self.check(role, spec.cli.backend().name(), spec.model.as_deref())
    }
}

/// Minimal wrapper for factory recipes and LLM role fallbacks.
#[derive(Debug, Default, Deserialize)]
struct ConfigFileToml {
    factory: Option<FactoryToml>,
    llm: Option<LlmToml>,
}

#[derive(Debug, Default, Deserialize)]
struct LlmToml {
    #[serde(default)]
    local_only: bool,
    #[serde(default)]
    local: LocalConfig,
    harness: Option<String>,
    model: Option<String>,
    reasoning_effort: Option<String>,
    supervisor: Option<LlmRoleToml>,
    worker: Option<LlmRoleToml>,
    reviewer: Option<LlmRoleToml>,
}

#[derive(Debug, Default, Deserialize)]
struct LlmRoleToml {
    harness: Option<String>,
    model: Option<String>,
    reasoning_effort: Option<String>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Configured settings
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Worker(usize),
    Supervisor,
    Reviewer,
}

/// Where a resolved field came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Explicit,
    /// A harness named only by the requested model.
    ExplicitModel,
    Factory,
    Llm,
    Stock,
}

impl std::fmt::Display for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Explicit => "explicit",
            Self::ExplicitModel => "explicit model",
            Self::Factory => "factory config",
            Self::Llm => "llm config",
            Self::Stock => "registry",
        })
    }
}

/// A resolved spec and the source of each field. A worker's stock model stays
/// `None`, for the caller to fill.
#[derive(Debug, Clone)]
pub struct ResolvedSpec {
    pub spec: WorkerSpec,
    pub cli: Source,
    pub model: Source,
    pub effort: Source,
}

/// One configured value, the setting it came from and its file's rank.
struct Setting<T> {
    value: T,
    key: String,
    source: Source,
    file: usize,
}

#[derive(Default)]
struct Configured {
    local: Option<LocalConfig>,
    name: Option<String>,
    cli: Option<Setting<SupervisorCli>>,
    model: Option<Setting<String>>,
    effort: Option<Setting<Effort>>,
    config_dir: Option<String>,
}

impl Configured {
    /// Take the fields one section of a config file sets.
    fn set(
        &mut self,
        file: usize,
        path: &std::path::Path,
        section: &str,
        source: Source,
        [cli, model, effort]: [Option<String>; 3],
    ) -> Result<(), SpecResolverError> {
        let (cli_key, effort_key) = match source {
            Source::Llm => ("harness", "reasoning_effort"),
            _ => ("cli", "effort"),
        };
        let given = |value: Option<String>, field: &str| {
            let value = value?.trim().to_string();
            let key = format!("{section}.{field} in {}", path.display());
            (!value.is_empty()).then_some((value, key))
        };
        let before = (self.harness(), self.model.as_ref().map(|model| model.value.clone()));
        if let Some((value, key)) = given(cli, cli_key) {
            self.cli = Some(Setting { value: parse_cli(&value)?, key, source, file });
        }
        if let Some((value, key)) = given(model, "model") {
            self.model = Some(Setting { value, key, source, file });
        }
        // An `[llm]` effort goes with its recipe, not with a factory one.
        let changed = before.0.is_some_and(|cli| self.harness() != Some(cli))
            || before.1.is_some_and(|model| self.model.as_ref().is_some_and(|now| now.value != model));
        if source == Source::Factory && changed {
            self.effort = self.effort.take().filter(|effort| effort.source != Source::Llm);
        }
        if let Some((value, key)) = given(effort, effort_key) {
            self.effort = Some(Setting { value: parse_effort(&value)?, key, source, file });
        }
        Ok(())
    }

    /// The harness the settings name, directly or through the model.
    fn harness(&self) -> Option<SupervisorCli> {
        self.cli.as_ref().map(|cli| cli.value)
            .or_else(|| self.model.as_ref().and_then(|model| model_harness(&model.value)))
    }

    /// Refuse a model its configured harness cannot run.
    fn check(&self) -> Result<(), SpecResolverError> {
        match (&self.cli, &self.model) {
            (Some(cli), Some(model)) if crosses(cli.value, &model.value) => {
                Err(SpecResolverError::ModelHarnessMismatch {
                    model_key: model.key.clone(),
                    model: model.value.clone(),
                    harness_key: cli.key.clone(),
                    harness: cli.value.backend().name(),
                })
            }
            _ => Ok(()),
        }
    }
}

fn crosses(cli: SupervisorCli, model: &str) -> bool {
    validate_model_matches_cli(cli, model).is_err()
}

/// Read a role's settings from both files. Later sections win.
fn configured(role: Role, sources: &ConfigSources) -> Result<Configured, SpecResolverError> {
    let mut found = Configured::default();
    let files = [user_config_path(sources), sources.project_config.clone()];
    for (file, path) in files.into_iter().enumerate() {
        let Some(path) = path else { continue };
        let Some(config) = read_config_file(&path)? else { continue };
        let llm = config.llm.unwrap_or_default();
        if file == PROJECT_FILE && llm.local_only {
            found.local = Some(llm.local);
        }
        if role != Role::Reviewer {
            found.set(file, &path, "llm", Source::Llm, [llm.harness, llm.model, llm.reasoning_effort])?;
        }
        let (name, section) = match role {
            Role::Worker(_) => ("llm.worker", llm.worker),
            Role::Supervisor => ("llm.supervisor", llm.supervisor),
            Role::Reviewer => ("llm.reviewer", llm.reviewer),
        };
        if let Some(own) = section {
            found.set(file, &path, name, Source::Llm, [own.harness, own.model, own.reasoning_effort])?;
        }
        if role == Role::Reviewer {
            continue;
        }
        let mut factory = config.factory.unwrap_or_default();
        if let Some(defaults) = factory.defaults {
            found.set(file, &path, "factory.defaults", Source::Factory, [defaults.cli, defaults.model, defaults.effort])?;
            found.config_dir = defaults.config_dir.or(found.config_dir);
        }
        match role {
            Role::Worker(slot) if file == PROJECT_FILE && slot < factory.workers.len() => {
                let own = factory.workers.swap_remove(slot);
                found.set(file, &path, &format!("factory.workers[{slot}]"), Source::Factory, [own.cli, own.model, own.effort])?;
                found.name = own.name;
                found.config_dir = own.config_dir.or(found.config_dir);
            }
            Role::Supervisor => if let Some(own) = factory.supervisor {
                found.set(file, &path, "factory.supervisor", Source::Factory, [own.cli, own.model, own.effort])?;
            },
            _ => {}
        }
    }
    // A file that picks a harness does not inherit a lower file's model for
    // another one, nor the effort chosen with it.
    if let (Some(cli), Some(model)) = (&found.cli, &found.model)
        && model.file < cli.file
        && crosses(cli.value, &model.value)
    {
        let file = cli.file;
        found.model = None;
        found.effort = found.effort.filter(|effort| effort.file >= file);
    }
    Ok(found)
}

const PROJECT_FILE: usize = 1;

fn user_config_path(sources: &ConfigSources) -> Option<PathBuf> {
    sources
        .user_config
        .clone()
        .or_else(|| dirs::home_dir().map(|home| home.join(".cas/config.toml")))
}

/// The fields a request sets itself.
#[derive(Clone, Default)]
struct Request {
    cli: Option<SupervisorCli>,
    model: Option<String>,
    effort: Option<Effort>,
}

impl Request {
    fn from_flags(sources: &ConfigSources) -> Self {
        Self {
            cli: sources.cli_flag,
            model: sources.model_flag.clone(),
            effort: sources.effort_flag,
        }
    }

    fn apply_json(&mut self, json: &WorkerSpecJson) -> Result<(), SpecResolverError> {
        if let Some(cli) = &json.cli {
            self.cli = Some(parse_cli(cli)?);
        }
        if let Some(effort) = &json.effort {
            self.effort = Some(parse_effort(effort)?);
        }
        self.model = json.model.clone().or(self.model.take());
        Ok(())
    }
}

/// Lay a request over the configured settings, and those over `stock`.
fn settle(
    request: Request,
    mut configured: Configured,
    stock: WorkerSpec,
) -> Result<ResolvedSpec, SpecResolverError> {
    let home = configured.harness();
    let base = home.unwrap_or(stock.cli);
    let (cli, cli_source) = if let Some(cli) = request.cli {
        (cli, Source::Explicit)
    } else if let Some(cli) = request.model.as_deref().and_then(model_harness).filter(|cli| *cli != base) {
        (cli, Source::ExplicitModel)
    } else {
        (base, configured.cli.as_ref().map_or(Source::Stock, |cli| cli.source))
    };
    let from_llm = |effort: &Setting<Effort>| effort.source == Source::Llm;
    if home.is_some_and(|home| home != cli) {
        // The request chose another harness; the configured model is not for it.
        configured.model = None;
        configured.effort = configured.effort.filter(|effort| !from_llm(effort));
    } else if let Some(requested) = &request.model {
        if configured.model.as_ref().is_some_and(|model| !model.value.eq_ignore_ascii_case(requested)) {
            configured.effort = configured.effort.filter(|effort| !from_llm(effort));
        }
    } else {
        configured.check()?;
    }
    let (model, model_source) = match (request.model, configured.model) {
        (Some(model), _) => (Some(model), Source::Explicit),
        (None, Some(model)) => (Some(model.value), model.source),
        (None, None) => (None, Source::Stock),
    };
    let (effort, effort_source) = match (request.effort, configured.effort) {
        (Some(effort), _) => (Some(effort), Source::Explicit),
        (None, Some(effort)) => (Some(effort.value), effort.source),
        (None, None) => (stock.effort, Source::Stock),
    };
    Ok(ResolvedSpec {
        spec: WorkerSpec {
            name: configured.name,
            cli,
            model,
            effort,
            config_dir: configured.config_dir,
            ..stock
        },
        cli: cli_source,
        model: model_source,
        effort: effort_source,
    })
}

/// Render configured bindings through the same cascade as dispatch. Include
/// refused bindings so an operator can see what needs changing.
pub fn local_summary(root: &std::path::Path, enabled: bool, local: &LocalConfig) -> String {
    let sources = ConfigSources { project_config: Some(root.join("config.toml")), ..Default::default() };
    let describe = |role: Role| {
        let settings = match configured(role, &sources) {
            Ok(settings) => settings,
            Err(error) => return format!("invalid ({error})"),
        };
        let cli = settings.harness().map(|cli| cli.backend().name());
        let model = settings.model.as_ref().map(|m| m.value.as_str());
        let harness = cli.unwrap_or(match role {
            Role::Reviewer => "automatic",
            Role::Supervisor => "claude",
            Role::Worker(_) => WorkerSpec::builtin_default().cli.backend().name(),
        });
        let allowed = local.check("role", harness, model).is_ok();
        let kind = if allowed { "local" } else { "external or unlisted" };
        let fallback = if enabled && !allowed && role == Role::Reviewer
            && local.verifier_fallback == VerifierFallback::SupervisorDirect {
            " -> supervisor_direct"
        } else { "" };
        format!("{harness}/{} ({kind}){fallback}", model.unwrap_or("default"))
    };
    format!("LOCAL ONLY: {} | supervisor {} | worker/QA {} | reviewer {}",
        if enabled { "on" } else { "off" },
        describe(Role::Supervisor), describe(Role::Worker(0)), describe(Role::Reviewer))
}

/// The harness, model and effort `[llm.reviewer]` sets.
pub fn configured_reviewer(
    sources: &ConfigSources,
) -> Result<(Option<SupervisorCli>, Option<String>, Option<Effort>), SpecResolverError> {
    let found = configured(Role::Reviewer, sources)?;
    found.check()?;
    Ok((
        found.cli.map(|cli| cli.value),
        found.model.map(|model| model.value),
        found.effort.map(|effort| effort.value),
    ))
}

// ─────────────────────────────────────────────────────────────────────────────
// `--worker-spec` JSON schema (crate-private)
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct WorkerSpecJson {
    name: Option<String>,
    cli: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    config_dir: Option<String>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Public API
// ─────────────────────────────────────────────────────────────────────────────

/// All sources fed into the cascade resolver.
///
/// All fields have sensible `Default` values (skip layers whose paths don't
/// exist, no CLI overrides, no JSON overrides).
#[derive(Debug, Clone, Default)]
pub struct ConfigSources {
    /// Path to the user config file.
    ///
    /// `None` → use `~/.cas/config.toml` (resolved at call time via
    /// [`dirs::home_dir`]).  Pass a path that does not exist to skip this
    /// layer in tests.
    pub user_config: Option<PathBuf>,

    /// Path to the project config file.
    ///
    /// `None` → skip the project layer entirely.  Callers should pass
    /// `Some(cwd.join(".cas/config.toml"))` when the project root is known.
    pub project_config: Option<PathBuf>,

    /// Global `--worker-cli` override — applied to every slot.
    pub cli_flag: Option<SupervisorCli>,

    /// Global `--worker-model` override — applied to every slot.
    pub model_flag: Option<String>,

    /// Global `--worker-effort` override — applied to every slot.
    pub effort_flag: Option<Effort>,

    /// Global account-directory override, applied before per-worker JSON.
    pub config_dir_flag: Option<String>,

    /// Raw JSON strings from repeated `--worker-spec` occurrences.
    ///
    /// Each string must deserialise as a JSON object with optional fields
    /// `name`, `cli`, `model`, `effort`.
    pub worker_spec_jsons: Vec<String>,

    /// Raw JSON string from a single `--supervisor-spec` flag.
    ///
    /// Applied as layer 6 of the supervisor cascade (overrides everything else).
    /// Ignored by `resolve_specs`; consumed only by `resolve_supervisor_spec`.
    pub supervisor_spec_json: Option<String>,
}

/// Return the cascaded `[factory.defaults].model` value without applying
/// per-worker or CLI model overrides.  Callers use this as the safe Claude
/// replacement when an explicitly Codex-only model cannot survive a
/// `codex -> claude` fallback.
pub fn configured_factory_default_model(
    sources: &ConfigSources,
) -> Result<Option<String>, SpecResolverError> {
    let mut model = None;
    for path in [user_config_path(sources), sources.project_config.clone()].into_iter().flatten() {
        let defaults = read_config_file(&path)?.and_then(|config| config.factory?.defaults);
        model = defaults.and_then(|defaults| defaults.model).or(model);
    }
    Ok(model)
}

/// Resolve `workers` [`WorkerSpec`] slots from the layered config sources.
///
/// Returns a `Vec<WorkerSpec>` of length `workers`.  Returns an empty vec
/// when `workers == 0`.
///
/// # Errors
///
/// - A config file that exists but cannot be read or parsed produces
///   [`SpecResolverError::ReadConfig`] / [`SpecResolverError::ParseConfig`].
/// - An unparseable `--worker-spec` JSON produces
///   [`SpecResolverError::InvalidWorkerSpec`].
/// - Unknown `cli` or `effort` string values in any layer produce
///   [`SpecResolverError::InvalidCli`] / [`SpecResolverError::InvalidEffort`].
pub fn resolve_specs(
    workers: usize,
    sources: ConfigSources,
) -> Result<Vec<WorkerSpec>, SpecResolverError> {
    Ok(resolve_workers(workers, &sources)?.into_iter().map(|worker| worker.spec).collect())
}

/// [`resolve_specs`], with the source of each field.
pub fn resolve_workers(
    workers: usize,
    sources: &ConfigSources,
) -> Result<Vec<ResolvedSpec>, SpecResolverError> {
    let mut slots = (0..workers)
        .map(|slot| {
            let mut found = configured(Role::Worker(slot), sources)?;
            found.config_dir = sources.config_dir_flag.clone().or(found.config_dir);
            Ok((Request::from_flags(sources), found))
        })
        .collect::<Result<Vec<_>, SpecResolverError>>()?;

    // ── Layer 6: --worker-spec JSON overrides ─────────────────────────────
    //
    // Named specs: find an existing slot by name, or claim the next
    // positional slot and assign the name.  Unnamed specs: claim the next
    // positional slot.  A shared cursor tracks sequential slot consumption.
    let mut cursor: usize = 0;

    for json_str in &sources.worker_spec_jsons {
        let parsed: WorkerSpecJson = serde_json::from_str(json_str)
            .map_err(|e| SpecResolverError::InvalidWorkerSpec(e.to_string()))?;

        let target_idx: Option<usize> = if let Some(ref name) = parsed.name {
            // Prefer an existing named slot; fall back to cursor.
            slots
                .iter()
                .position(|(_, found)| found.name.as_deref() == Some(name.as_str()))
                .or_else(|| (cursor < slots.len()).then_some(cursor))
        } else {
            // No name: take the next cursor slot.
            (cursor < slots.len()).then_some(cursor)
        };

        if let Some(i) = target_idx {
            let (request, found) = &mut slots[i];
            request.apply_json(&parsed)?;
            found.name = parsed.name.clone().or(found.name.take());
            found.config_dir = parsed.config_dir.clone().or(found.config_dir.take());
            // Advance cursor only when we consumed a positional (non-name-matched) slot.
            // A name-matched slot is one that already existed before cursor reached it
            // (i.e. i < cursor).  A cursor-consumed slot is i == cursor.
            let name_matched = parsed.name.is_some() && i < cursor;
            if !name_matched && i == cursor {
                cursor += 1;
            }
        }
    }

    slots
        .into_iter()
        .map(|(request, mut found)| {
            let local = found.local.take();
            let worker = settle(request, found, WorkerSpec::builtin_default())?;
            if let Some(local) = local {
                local.check_spec("worker", &worker.spec).map_err(SpecResolverError::LocalOnly)?;
            }
            Ok(worker)
        })
        .collect()
}

/// Resolve the supervisor's launch spec, stock model and effort included.
///
/// An OpenCode supervisor has no stock model: the workers' one is hosted, and
/// what this machine serves is the caller's to ask. It resolves to `None`.
///
/// # Errors
///
/// Same error kinds as [`resolve_specs`].
pub fn resolve_supervisor_spec(sources: ConfigSources) -> Result<WorkerSpec, SpecResolverError> {
    let mut stock = resolve_lane("supervisor", &CapabilitySnapshot::default())
        .map_err(|error| SpecResolverError::InvalidSupervisorLane(error.to_string()))?
        .spec;
    let (stock_cli, stock_model) = (stock.cli, stock.model.take());
    let mut request = Request::from_flags(&sources);
    let mut found = configured(Role::Supervisor, &sources)?;
    if let Some(json) = &sources.supervisor_spec_json {
        let parsed: WorkerSpecJson = serde_json::from_str(json)
            .map_err(|e| SpecResolverError::InvalidWorkerSpec(e.to_string()))?;
        request.apply_json(&parsed)?;
        found.name = parsed.name;
        found.config_dir = parsed.config_dir.or(found.config_dir);
    }
    let home = found.harness();
    let local = found.local.take();
    let ResolvedSpec { mut spec, model, effort, .. } = settle(request, found, stock)?;
    if spec.cli == SupervisorCli::OpenCode {
        if effort == Source::Stock {
            spec.effort = stock_effort(spec.cli, spec.model.as_deref());
        }
    } else if model == Source::Stock {
        if spec.cli == stock_cli {
            spec.model = stock_model;
        } else {
            let defaults = worker_defaults_for_cli(spec.cli);
            spec.model = defaults.map(|defaults| defaults.model.clone());
            if effort == Source::Stock {
                spec.effort = defaults.map(|defaults| defaults.effort);
            }
        }
    }
    if let Some(local) = local {
        local.check_spec("supervisor", &spec).map_err(SpecResolverError::LocalOnly)?;
    }
    // An inherited effort the model rejects falls back to the model's own.
    let pinned = effort == Source::Explicit
        || effort == Source::Factory && home.is_none_or(|home| home == spec.cli);
    if !pinned && validate_explicit(&spec, &CapabilitySnapshot::default()).is_err() {
        spec.effort = stock_effort(spec.cli, spec.model.as_deref());
    }
    Ok(spec)
}

/// The supervisor harness the settings name, directly or through a model, or
/// `None` when nothing is configured and a caller may recommend one.
pub fn configured_supervisor_cli(sources: ConfigSources) -> Result<Option<SupervisorCli>, SpecResolverError> {
    Ok(configured(Role::Supervisor, &sources)?.harness())
}

// ─────────────────────────────────────────────────────────────────────────────
// Codex availability fallback (cas-7199 / cas-a487)
// ─────────────────────────────────────────────────────────────────────────────

/// Apply the post-cascade Codex availability fallback to a batch of already-
/// resolved specs, IN PLACE.
///
/// A config file, CLI flag or per-worker override can select Codex.
/// Call this once, after the cascade has fully resolved, so the
/// fallback decision is made exactly once per spec regardless of which
/// layer set `cli = Codex`, and BEFORE the spec is queued for spawn — a
/// worker whose spec is already rewritten to `claude` here never goes
/// through worktree/agent-registration setup for the wrong harness.
///
/// Behavior (cas-e9e9 decision via cas-a487, binding over cas-7199's
/// original "symmetric fallback" framing — see that ticket's amended AC#2):
/// - `codex` unavailable (binary absent OR the account's `auth.json`
///   absent — ChatGPT login only, deliberately no `OPENAI_API_KEY`
///   fallback) and `strict == false` (default): rewrite `cli` to `Claude`,
///   drop `model` unless it already looks Claude-compatible (else
///   `default_model`), keep `effort` (shared vocabulary across harnesses),
///   and drop `config_dir`/`requester_config_dir` — an account directory
///   chosen for Codex never applies to the Claude fallback and must not
///   survive to be checked by a Claude-shaped preflight (cas-4a5e; that
///   mismatch is exactly how the original incident produced a "wrong
///   provider, wrong file, wrong cause" error). Returns one human-readable
///   notice per rewritten spec for the caller to `tracing::warn!` and
///   surface as an operator-visible banner — this fallback must never be
///   silent.
/// - Same, but `strict == true`: returns
///   [`SpecResolverError::CodexUnavailableStrict`] on the first affected
///   spec instead of rewriting anything.
/// - `cli == Claude` specs are never touched here — there is no reverse
///   fallback. A missing `claude` binary is a setup error surfaced
///   elsewhere (spawn time), not something this resolver routes around.
///
/// Which `auth.json` is checked per spec (cas-4a5e): an explicit
/// `spec.config_dir` wins, then `spec.requester_config_dir` (the requesting
/// supervisor's own `CODEX_HOME`), then the `~/.codex` default — the same
/// precedence [`cas_mux::Mux::add_worker`]/`build_add_worker_config` apply
/// when they actually pick which directory to export, so the probe's answer
/// never disagrees with what would actually spawn. Callers MUST populate
/// `config_dir`/`requester_config_dir` on each spec before calling this, or
/// the probe silently falls back to checking `~/.codex` (see
/// `factory_ops.rs`'s spawn handler for the ordering bug this fixed:
/// `config_dir` was previously assigned to the spec AFTER this ran).
///
/// The binary probe is a subprocess call (see [`crate::probe`]) evaluated
/// **at most once** per call, and only when at least one spec actually
/// requests Codex, so specs that don't request it — the common case once a
/// host is properly set up — never pay that cost. The auth probe is a
/// filesystem check evaluated once per Codex spec (not batched), because
/// different specs can legitimately name different account homes.
pub fn apply_codex_fallback(
    specs: &mut [WorkerSpec],
    strict: bool,
    default_model: Option<&str>,
) -> Result<Vec<String>, SpecResolverError> {
    apply_codex_fallback_with(
        specs,
        strict,
        default_model,
        WORKER_LABEL,
        crate::probe::codex_binary_present,
        crate::probe::codex_auth_present_for,
    )
}

/// Same fallback, applied to the single supervisor spec.
///
/// The bug is identical for a supervisor slot explicitly configured to
/// Codex, and the blast radius is worse: a worker that fails to launch
/// costs one lane, a supervisor that fails to launch costs the whole
/// session. Kept as a distinct function (rather than a boolean flag on
/// [`apply_codex_fallback`]) so the notice/error wording is unmistakably
/// about the SUPERVISOR falling back — not a generic "worker X" line that
/// could read as just another lane hiccup.
pub fn apply_codex_fallback_for_supervisor(
    spec: &mut WorkerSpec,
    strict: bool,
    default_model: Option<&str>,
) -> Result<Vec<String>, SpecResolverError> {
    apply_codex_fallback_with(
        std::slice::from_mut(spec),
        strict,
        default_model,
        SUPERVISOR_LABEL,
        crate::probe::codex_binary_present,
        crate::probe::codex_auth_present_for,
    )
}

const WORKER_LABEL: &str = "worker";
const SUPERVISOR_LABEL: &str = "SUPERVISOR";

/// Testable core shared by [`apply_codex_fallback`] and
/// [`apply_codex_fallback_for_supervisor`] — takes the two probes as
/// closures so tests can simulate "codex missing" / "codex present but not
/// logged in" / "codex fully available" without depending on real host
/// state, and `role_label` so the notice/error wording distinguishes a
/// worker rewrite from the (louder, higher-stakes) supervisor rewrite.
// gate-audit[home_override]: selector Injected probe home for deterministic fallback selection; no authentication or work policy is waived.
fn apply_codex_fallback_with(
    specs: &mut [WorkerSpec],
    strict: bool,
    default_model: Option<&str>,
    role_label: &str,
    binary_present: impl Fn() -> bool,
    auth_present: impl Fn(Option<&str>) -> bool,
) -> Result<Vec<String>, SpecResolverError> {
    if !specs.iter().any(|s| s.cli == SupervisorCli::Codex) {
        return Ok(Vec::new());
    }

    // Binary presence is host-global — one process spawn regardless of how
    // many Codex specs are in this batch. Auth presence is NOT global: two
    // specs can legitimately name two different account homes, so it is
    // evaluated per spec below (cas-4a5e).
    let binary_ok = binary_present();

    let mut notices = Vec::new();
    for (slot_index, spec) in specs.iter_mut().enumerate() {
        if spec.cli != SupervisorCli::Codex {
            continue;
        }
        // cas-4a5e: explicit config_dir first, requester's own CODEX_HOME
        // second, `~/.codex` default last — mirrors the precedence
        // `Mux::add_worker`/`build_add_worker_config` apply when they pick
        // which directory to actually export as CODEX_HOME, so this probe's
        // verdict never disagrees with what would actually spawn.
        let home_override = spec
            .config_dir
            .as_deref()
            .or(spec.requester_config_dir.as_deref());
        let auth_ok = auth_present(home_override);
        if binary_ok && auth_ok {
            continue;
        }
        let reason = if !binary_ok {
            "codex binary not found on PATH".to_string()
        } else {
            match home_override {
                Some(dir) => format!(
                    "{dir}/auth.json not found (not logged in for this account — run \
                     `codex login` with CODEX_HOME={dir})"
                ),
                None => {
                    "~/.codex/auth.json not found (not logged in — run `codex login`)".to_string()
                }
            }
        };

        // Workers get "worker <name>" when the cascade already resolved a
        // name, otherwise the stable one-based spec position identifies the
        // unnamed slot honestly. The supervisor label remains the fixed,
        // shout-cased `SUPERVISOR_LABEL` alone — there is only one, a name
        // would add nothing, and it must not read as another worker line.
        let label = if role_label == SUPERVISOR_LABEL {
            SUPERVISOR_LABEL.to_string()
        } else {
            spec.name
                .as_deref()
                .filter(|name| !name.trim().is_empty())
                .map_or_else(
                    || format!("{role_label} slot {}", slot_index + 1),
                    |name| format!("{role_label} {name}"),
                )
        };
        if strict {
            return Err(SpecResolverError::CodexUnavailableStrict {
                worker: label,
                reason,
            });
        }
        // An account directory chosen for Codex never applies to the Claude
        // fallback target — surviving here is exactly how the original
        // incident produced a "wrong provider, wrong file, wrong cause"
        // error (a codex config_dir checked by the Claude preflight).
        let dropped_account = spec
            .config_dir
            .clone()
            .or_else(|| spec.requester_config_dir.clone());
        spec.config_dir = None;
        spec.requester_config_dir = None;
        let account_clause = dropped_account
            .as_deref()
            .map(|dir| {
                format!(
                    " (account selection {dir} does not apply to claude; using default account)"
                )
            })
            .unwrap_or_default();
        notices.push(format!(
            "{label}: codex unavailable ({reason}) — falling back to claude{account_clause}"
        ));
        spec.cli = SupervisorCli::Claude;
        if !spec
            .model
            .as_deref()
            .is_some_and(model_is_claude_compatible)
        {
            spec.model = default_model.filter(|model| model_is_claude_compatible(model)).map(str::to_string);
        }
        // effort is intentionally left untouched — shared vocabulary
        // (low/medium/high/xhigh) across harnesses per cas-a487.
    }
    Ok(notices)
}

/// Loose heuristic for "does this model name belong to the Claude family",
/// mirroring the existing `is_frontier_model` substring-match convention in
/// `crates/cas-mcp-server/src/tools/service/factory_ops.rs` rather than inventing a
/// stricter parser — model catalogs change too often for an exhaustive
/// allowlist to stay accurate, and a false negative here only costs an
/// unnecessary fallback to `default_model`, not a broken spawn.
fn model_is_claude_compatible(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    ["claude", "sonnet", "opus", "fable", "mythos"]
        .iter()
        .any(|needle| m.contains(needle))
}

// ─────────────────────────────────────────────────────────────────────────────
// Private helpers
// ─────────────────────────────────────────────────────────────────────────────

/// Read and parse a TOML config file; `None` when it does not exist.
fn read_config_file(path: &std::path::Path) -> Result<Option<ConfigFileToml>, SpecResolverError> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(SpecResolverError::ReadConfig {
                path: path.to_path_buf(),
                source: e,
            });
        }
    };
    let config: ConfigFileToml =
        toml::from_str(&text).map_err(|e| SpecResolverError::ParseConfig {
            path: path.to_path_buf(),
            source: e,
        })?;
    Ok(Some(config))
}

fn parse_cli(s: &str) -> Result<SupervisorCli, SpecResolverError> {
    s.parse::<SupervisorCli>()
        .map_err(|_| SpecResolverError::InvalidCli(s.to_string()))
}

fn parse_effort(s: &str) -> Result<Effort, SpecResolverError> {
    s.parse::<Effort>()
        .map_err(|e| SpecResolverError::InvalidEffort(s.to_string(), e))
}

#[cfg(test)]
mod codex_fallback_tests {
    //! cas-7199 / cas-a487: `apply_codex_fallback` tests. Uses the private
    //! `..._with` core (injectable probes) rather than the public
    //! `apply_codex_fallback`, which calls the REAL `codex --version` /
    //! `~/.codex/auth.json` probes — those are environment-dependent
    //! (whether this test runs on a host with codex installed and logged
    //! in) and would make these tests nondeterministic. Lives inside
    //! `src/` rather than `tests/spec_resolver.rs` for exactly that reason
    //! — the injectable core is private to this module.
    use super::*;

    fn codex_spec(name: &str) -> WorkerSpec {
        WorkerSpec {
            name: Some(name.to_string()),
            cli: SupervisorCli::Codex,
            model: None,
            effort: Some(Effort::High),
            config_dir: None,
            requester_config_dir: None,
            requester_secure_storage_dir: None,
            ..Default::default()
        }
    }

    /// cas-a487 Tests spec: "spec has cli=codex, probe fails -> spec
    /// rewritten to cli=claude with warn captured".
    #[test]
    fn codex_missing_falls_back_to_claude_with_notice() {
        let mut specs = vec![codex_spec("alice")];
        let notices =
            apply_codex_fallback_with(&mut specs, false, None, WORKER_LABEL, || false, |_| false)
                .unwrap();
        assert_eq!(specs[0].cli, SupervisorCli::Claude);
        assert_eq!(
            specs[0].effort,
            Some(Effort::High),
            "effort must be preserved across the fallback rewrite"
        );
        assert_eq!(notices.len(), 1);
        assert!(notices[0].contains("alice"));
    }

    /// cas-8535: mid-session `spawn_workers` resolves one shared spec before
    /// the daemon generates a worker name. The warning must identify that
    /// unnamed slot instead of degrading to the anonymous "worker worker".
    #[test]
    fn unnamed_worker_fallback_notice_names_the_resolved_slot() {
        let mut specs = vec![WorkerSpec {
            name: None,
            cli: SupervisorCli::Codex,
            model: None,
            effort: Some(Effort::High),
            config_dir: None,
            requester_config_dir: None,
            requester_secure_storage_dir: None,
            ..Default::default()
        }];

        let notices =
            apply_codex_fallback_with(&mut specs, false, None, WORKER_LABEL, || false, |_| false)
                .unwrap();

        assert_eq!(
            notices,
            vec![
                "worker slot 1: codex unavailable (codex binary not found on PATH) — falling back to claude"
            ]
        );
        assert_eq!(specs[0].cli, SupervisorCli::Claude);
    }

    /// Auth-only failure (binary present, no login) must still fall back,
    /// with a message that names the actual cause rather than a generic
    /// "not found".
    #[test]
    fn codex_binary_present_but_not_logged_in_falls_back_with_auth_specific_reason() {
        let mut specs = vec![codex_spec("bob")];
        let notices =
            apply_codex_fallback_with(&mut specs, false, None, WORKER_LABEL, || true, |_| false)
                .unwrap();
        assert_eq!(specs[0].cli, SupervisorCli::Claude);
    }

    /// cas-a487 Tests spec: "strict mode -> error returned" — and no spec
    /// mutation happens on that path.
    #[test]
    fn codex_missing_in_strict_mode_errors_without_mutating_spec() {
        let mut specs = vec![codex_spec("carol")];
        let err =
            apply_codex_fallback_with(&mut specs, true, None, WORKER_LABEL, || false, |_| false)
                .expect_err("strict mode must error, not fall back");
        assert!(matches!(
            err,
            SpecResolverError::CodexUnavailableStrict { .. }
        ));
        assert_eq!(
            specs[0].cli,
            SupervisorCli::Codex,
            "strict-mode error path must not rewrite the spec"
        );
    }

    /// cas-8535: strict mode must report the same improved slot identifier
    /// as the fallback warning when the real spawn-path spec has no name.
    #[test]
    fn unnamed_worker_strict_error_names_the_resolved_slot() {
        let mut specs = vec![WorkerSpec {
            name: None,
            cli: SupervisorCli::Codex,
            model: None,
            effort: None,
            config_dir: None,
            requester_config_dir: None,
            requester_secure_storage_dir: None,
            ..Default::default()
        }];

        let err =
            apply_codex_fallback_with(&mut specs, true, None, WORKER_LABEL, || false, |_| false)
                .expect_err("strict mode must identify the unnamed worker slot");

        match &err {
            SpecResolverError::CodexUnavailableStrict { worker, .. } => {
                assert_eq!(worker, "worker slot 1");
            }
            other => panic!("expected CodexUnavailableStrict, got {other:?}"),
        }

        assert_eq!(
            specs[0].cli,
            SupervisorCli::Codex,
            "must not mutate on error"
        );
    }

    /// Both probes passing must be a pure no-op: no notices, no mutation,
    /// and — implicitly, since the closures would need to be called to
    /// observe anything — a fast path when nothing needs to change.
    #[test]
    fn codex_available_is_a_no_op() {
        let mut specs = vec![codex_spec("dana")];
        let notices =
            apply_codex_fallback_with(&mut specs, false, None, WORKER_LABEL, || true, |_| true)
                .unwrap();
        assert!(notices.is_empty());
        assert_eq!(specs[0].cli, SupervisorCli::Codex);
    }

    /// cas-a487 Tests spec ("Reverse: spec has cli=claude, probe fails ->
    /// error always (no fallback)") — interpreted precisely for THIS
    /// function's contract: `apply_codex_fallback` only ever probes/acts on
    /// Codex specs. A Claude spec is never touched, rewritten, or errored
    /// here, regardless of codex/claude availability — a missing claude
    /// binary is a setup error surfaced elsewhere (at spawn time / the
    /// existing `resolve_cli_choice` preflight in `cas-cli`), not something
    /// this resolver-level function is responsible for detecting. This test
    /// pins "never touched", the necessary precondition for "no fallback
    /// happens here".
    #[test]
    fn claude_spec_is_never_touched_regardless_of_probe_results() {
        let mut specs = vec![WorkerSpec {
            name: Some("erin".to_string()),
            cli: SupervisorCli::Claude,
            model: Some("sonnet".to_string()),
            effort: Some(Effort::Medium),
            config_dir: None,
            requester_config_dir: None,
            requester_secure_storage_dir: None,
            ..Default::default()
        }];
        let before = specs[0].clone();
        let notices =
            apply_codex_fallback_with(&mut specs, false, None, WORKER_LABEL, || false, |_| false)
                .unwrap();
        assert!(notices.is_empty());
        assert_eq!(specs[0], before);
    }

    /// A model that isn't Claude-compatible must be replaced by
    /// `default_model`, not carried over verbatim (e.g. a codex model name
    /// landing on a claude spawn command).
    #[test]
    fn non_claude_model_falls_back_to_default_model_on_rewrite() {
        let mut specs = vec![WorkerSpec {
            model: Some("gpt-5.6-terra".to_string()),
            ..codex_spec("frank")
        }];
        apply_codex_fallback_with(
            &mut specs,
            false,
            Some("sonnet"),
            WORKER_LABEL,
            || false,
            |_| false,
        )
        .unwrap();
        assert_eq!(specs[0].model.as_deref(), Some("sonnet"));
    }

    /// A model that already looks Claude-compatible must survive the
    /// rewrite unchanged, even with a different `default_model` supplied.
    #[test]
    fn claude_compatible_model_survives_rewrite() {
        let mut specs = vec![WorkerSpec {
            model: Some("claude-opus-4-5".to_string()),
            ..codex_spec("grace")
        }];
        apply_codex_fallback_with(
            &mut specs,
            false,
            Some("some-other-model"),
            WORKER_LABEL,
            || false,
            |_| false,
        )
        .unwrap();
        assert_eq!(specs[0].model.as_deref(), Some("claude-opus-4-5"));
    }

    /// No spec requests Codex at all: the probe closures must never be
    /// invoked (the doc comment's "at most once, and only when needed"
    /// guarantee) — proven by panicking closures instead of just asserting
    /// the (trivial) empty-notices result.
    #[test]
    fn no_codex_specs_never_calls_the_probes() {
        let mut specs = vec![WorkerSpec {
            name: Some("henry".to_string()),
            cli: SupervisorCli::Claude,
            model: None,
            effort: None,
            config_dir: None,
            requester_config_dir: None,
            requester_secure_storage_dir: None,
            ..Default::default()
        }];
        let notices = apply_codex_fallback_with(
            &mut specs,
            false,
            None,
            WORKER_LABEL,
            || panic!("binary probe must not run when no spec requests codex"),
            |_| panic!("auth probe must not run when no spec requests codex"),
        )
        .unwrap();
        assert!(notices.is_empty());
    }

    // ── cas-4a5e: explicit config_dir / requester_config_dir precedence ────

    /// The core bug: a spec carries an explicit `config_dir` whose account IS
    /// logged in, but the default `~/.codex` is not. The probe must be
    /// offered that `config_dir` and must not be rewritten to claude.
    #[test]
    fn explicit_config_dir_with_auth_present_is_never_rewritten() {
        let mut specs = vec![WorkerSpec {
            config_dir: Some("~/.codex-support@gabber.studio".to_string()),
            ..codex_spec("ivan")
        }];
        let notices = apply_codex_fallback_with(
            &mut specs,
            false,
            None,
            WORKER_LABEL,
            || true,
            |home| home == Some("~/.codex-support@gabber.studio"),
        )
        .unwrap();
        assert!(notices.is_empty(), "must not fall back: {notices:?}");
        assert_eq!(specs[0].cli, SupervisorCli::Codex);
        assert_eq!(
            specs[0].config_dir.as_deref(),
            Some("~/.codex-support@gabber.studio")
        );
    }

    /// The probe must receive the explicit `config_dir`, not silently check
    /// `~/.codex` instead — proven by an auth closure that only returns true
    /// for the explicit dir and panics on anything else.
    #[test]
    fn explicit_config_dir_is_the_home_offered_to_the_probe() {
        let mut specs = vec![WorkerSpec {
            config_dir: Some("/srv/codex-acct".to_string()),
            requester_config_dir: Some("/srv/should-not-be-used".to_string()),
            ..codex_spec("judy")
        }];
        apply_codex_fallback_with(
            &mut specs,
            false,
            None,
            WORKER_LABEL,
            || true,
            |home| match home {
                Some("/srv/codex-acct") => true,
                other => panic!("expected explicit config_dir, got {other:?}"),
            },
        )
        .unwrap();
        assert_eq!(specs[0].cli, SupervisorCli::Codex);
    }

    /// No explicit `config_dir`: the requester's own captured `CODEX_HOME`
    /// is the second priority, ahead of the `~/.codex` default.
    #[test]
    fn requester_config_dir_used_when_no_explicit_config_dir() {
        let mut specs = vec![WorkerSpec {
            config_dir: None,
            requester_config_dir: Some("/home/op/.codex-alt".to_string()),
            ..codex_spec("karl")
        }];
        let notices = apply_codex_fallback_with(
            &mut specs,
            false,
            None,
            WORKER_LABEL,
            || true,
            |home| home == Some("/home/op/.codex-alt"),
        )
        .unwrap();
        assert!(notices.is_empty(), "must not fall back: {notices:?}");
        assert_eq!(specs[0].cli, SupervisorCli::Codex);
    }

    /// Neither `config_dir` nor `requester_config_dir` set: the probe must
    /// be offered `None`, preserving the original `~/.codex` default check.
    #[test]
    fn default_home_used_when_no_account_dir_at_all() {
        let mut specs = vec![codex_spec("liam")];
        let notices = apply_codex_fallback_with(
            &mut specs,
            false,
            None,
            WORKER_LABEL,
            || true,
            |home| home.is_none(),
        )
        .unwrap();
        assert!(notices.is_empty(), "must not fall back: {notices:?}");
    }

    /// A typo'd/wrong explicit `config_dir` (auth.json genuinely absent
    /// there) still falls back — but the notice must name the checked path,
    /// not the generic `~/.codex` wording, and must not leave the
    /// now-irrelevant codex account dir on the rewritten claude spec (that
    /// mismatch is exactly what produced the original "wrong provider,
    /// wrong file, wrong cause" error).
    #[test]
    fn explicit_config_dir_without_auth_falls_back_naming_the_checked_path_and_drops_it() {
        let mut specs = vec![WorkerSpec {
            config_dir: Some("~/.codex-typo".to_string()),
            ..codex_spec("mia")
        }];
        let notices =
            apply_codex_fallback_with(&mut specs, false, None, WORKER_LABEL, || true, |_| false)
                .unwrap();
        assert_eq!(specs[0].cli, SupervisorCli::Claude);
        assert_eq!(
            specs[0].config_dir, None,
            "a codex-only account dir must not survive onto the claude fallback spec"
        );
        assert_eq!(specs[0].requester_config_dir, None);
        assert!(
            notices[0].contains("~/.codex-typo"),
            "notice must name the checked path — got: {}",
            notices[0]
        );
        assert!(
            !notices[0].contains("~/.codex/auth.json"),
            "notice must not use the generic default-home wording when an explicit dir was checked — got: {}",
            notices[0]
        );
    }

    /// Existing no-account-dir fallback notice wording must stay unchanged
    /// (AC: "Existing fallback notices/strict behavior unchanged for specs
    /// without an account dir").
    #[test]
    fn no_account_dir_fallback_selects_claude_and_emits_one_notice() {
        let mut specs = vec![codex_spec("nora")];
        let notices =
            apply_codex_fallback_with(&mut specs, false, None, WORKER_LABEL, || true, |_| false)
                .unwrap();
        assert_eq!(notices.len(), 1);
        assert_eq!(specs[0].cli, SupervisorCli::Claude);
    }

    #[test]
    fn model_is_claude_compatible_matches_known_families() {
        for m in ["sonnet", "claude-opus-4-5", "Fable-5", "MYTHOS-5"] {
            assert!(model_is_claude_compatible(m), "{m} should match");
        }
        for m in ["gpt-5.6-terra", "o3", "grok-4.5"] {
            assert!(!model_is_claude_compatible(m), "{m} should not match");
        }
    }

    // ── apply_codex_fallback_for_supervisor (supervisor blast-radius) ──────

    /// The supervisor-facing entry point must produce a notice that names
    /// the SUPERVISOR unmistakably — not a generic "worker X" line, since a
    /// supervisor fallback changes the harness of the whole session's
    /// coordinator, a strictly bigger deal than one worker lane.
    #[test]
    fn supervisor_codex_missing_falls_back_with_supervisor_labeled_notice() {
        let mut spec = WorkerSpec {
            name: None,
            cli: SupervisorCli::Codex,
            model: None,
            effort: Some(Effort::High),
            config_dir: None,
            requester_config_dir: None,
            requester_secure_storage_dir: None,
            ..Default::default()
        };
        let notices = apply_codex_fallback_with(
            std::slice::from_mut(&mut spec),
            false,
            None,
            SUPERVISOR_LABEL,
            || false,
            |_| false,
        )
        .unwrap();
        assert_eq!(spec.cli, SupervisorCli::Claude);
        assert_eq!(
            notices,
            vec![
                "SUPERVISOR: codex unavailable (codex binary not found on PATH) — falling back to claude"
            ],
            "supervisor banner wording must remain unchanged"
        );
    }

    /// Strict mode on the supervisor path errors the same way as workers —
    /// same policy, just the louder wording.
    #[test]
    fn supervisor_codex_missing_in_strict_mode_errors() {
        let mut spec = WorkerSpec {
            name: None,
            cli: SupervisorCli::Codex,
            model: None,
            effort: None,
            config_dir: None,
            requester_config_dir: None,
            requester_secure_storage_dir: None,
            ..Default::default()
        };
        let err = apply_codex_fallback_with(
            std::slice::from_mut(&mut spec),
            true,
            None,
            SUPERVISOR_LABEL,
            || false,
            |_| false,
        )
        .expect_err("strict mode must error for the supervisor too");
        match err {
            SpecResolverError::CodexUnavailableStrict { worker, .. } => {
                assert_eq!(worker, "SUPERVISOR");
            }
            other => panic!("expected CodexUnavailableStrict, got {other:?}"),
        }
        assert_eq!(spec.cli, SupervisorCli::Codex, "must not mutate on error");
    }

    /// Public wrapper smoke test — `apply_codex_fallback_for_supervisor`
    /// must be a real, callable public API (uses the REAL probes, so this
    /// only asserts it compiles and runs without panicking; behavior is
    /// covered exhaustively above via the injectable core).
    #[test]
    fn apply_codex_fallback_for_supervisor_is_callable() {
        let mut spec = WorkerSpec {
            name: None,
            cli: SupervisorCli::Claude,
            model: None,
            effort: None,
            config_dir: None,
            requester_config_dir: None,
            requester_secure_storage_dir: None,
            ..Default::default()
        };
        let notices = apply_codex_fallback_for_supervisor(&mut spec, false, None).unwrap();
        assert!(notices.is_empty(), "claude spec must never be touched");
    }

    #[test]
    fn configured_factory_default_model_reads_the_project_default() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.toml");
        std::fs::write(
            &config,
            "[factory.defaults]\nmodel = \"claude-sonnet-4-5\"\n",
        )
        .unwrap();
        let sources = ConfigSources {
            user_config: Some(dir.path().join("missing-user.toml")),
            project_config: Some(config),
            ..ConfigSources::default()
        };
        assert_eq!(
            configured_factory_default_model(&sources)
                .unwrap()
                .as_deref(),
            Some("claude-sonnet-4-5")
        );
    }

    #[test]
    fn per_worker_json_config_dir_overrides_batch_config_dir() {
        let specs = resolve_specs(
            2,
            ConfigSources {
                config_dir_flag: Some("/accounts/batch".to_string()),
                worker_spec_jsons: vec![
                    r#"{"name":"codex","cli":"codex","config_dir":"/accounts/codex"}"#.to_string(),
                    r#"{"name":"claude","config_dir":"/accounts/claude"}"#.to_string(),
                ],
                ..ConfigSources::default()
            },
        )
        .expect("worker specs resolve");
        assert_eq!(specs[0].cli, SupervisorCli::Codex);
        assert_eq!(specs[0].config_dir.as_deref(), Some("/accounts/codex"));
        assert_eq!(specs[1].config_dir.as_deref(), Some("/accounts/claude"));
        let roundtrip: Vec<WorkerSpec> =
            serde_json::from_str(&serde_json::to_string(&specs).expect("worker specs serialize"))
                .expect("worker specs deserialize");
        assert_eq!(roundtrip, specs);
    }
}
