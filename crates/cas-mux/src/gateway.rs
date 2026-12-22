//! Opt-in home-gateway transport for Claude, Codex, agy and Grok workers and
//! supervisors (both CLI and Commander launches).
//!
//! When enabled, model traffic goes strictly to the hub (no local OAuth logins
//! required). Absent or disabled config leaves the launch untouched. A failed
//! readiness check fails closed (`Plan::Refused`) instead of falling back to
//! direct mode.

use cas_pty::gateway_key::{CODEX_GATEWAY_KEY_ENV, GATEWAY_KEY_FILE_ENV, read_gateway_key};
use cas_types::factory_gateway::FactoryGatewayConfig;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::pty::PtyConfig;

/// Worker transport recorded on the agent row and shown by worker_status.
pub const TRANSPORT_ENV: &str = "CAS_FACTORY_WORKER_TRANSPORT";
/// A session's pinned worker route (`gateway` or `direct`), set on the
/// factory daemon by Commander's New Session, or by [`pin_at_start`] for any
/// other start.
pub const ROUTE_ENV: &str = "CAS_FACTORY_GATEWAY";

/// The route a daemon fixed at startup when nothing set [`ROUTE_ENV`].
static STARTUP_ROUTE: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

/// A factory daemon fixes its worker route once, when it starts. Commander's
/// launch already set [`ROUTE_ENV`]; any other start (`cas claude`, `cas
/// factory`) takes the project's setting now, so a later config edit never
/// changes this session's workers. The daemon's re-exec carries
/// [`pinned_route`] forward in [`ROUTE_ENV`].
pub fn pin_at_start(cas_root: &Path) {
    if std::env::var_os(ROUTE_ENV).is_none() {
        STARTUP_ROUTE.get_or_init(|| if merged(cas_root).enabled { "gateway" } else { "direct" });
    }
}

/// This process's pinned worker route: Commander's, else the one fixed at startup.
pub fn pinned_route() -> Option<String> {
    std::env::var(ROUTE_ENV).ok().or_else(|| STARTUP_ROUTE.get().map(|route| route.to_string()))
}
const CODEX_PROVIDER: &str = "cas_gateway";
const REFUSED: &str = "refused: ";

#[derive(Debug, PartialEq, Eq)]
enum Plan {
    Off,
    Gateway { endpoint: String, key_file: PathBuf },
    Refused(String),
}

/// Route a Claude, Codex or agy worker through the hub when its project opted in.
pub(crate) fn apply(config: &mut PtyConfig, cas_root: Option<&PathBuf>, worker: &str) {
    let cli = config.effective_command().to_string();
    let (planned, listed) = decide(config, cas_root, &cli);
    apply_plan(config, &cli, worker, planned, &listed);
}

/// Harnesses the home gateway can carry for workers and supervisors.
const GATEWAY_CLIENTS: [&str; 4] = ["claude", "codex", "agy", "grok"];
const SUPERVISOR_CLIENTS: [&str; 4] = GATEWAY_CLIENTS;

/// The settings a refused model may have come from, named in the refusal.
pub const WORKER_MODEL_SETTING: &str = "llm.worker.model (or factory.defaults.model)";
pub const SUPERVISOR_MODEL_SETTING: &str = "llm.supervisor.model (or factory.supervisor.model)";

/// Route a Claude, Codex, agy or Grok supervisor through the hub whenever
/// gateway mode is enabled for this project, machine or pinned session.
///
/// `require_gateway` is true when restarting a supervisor that was already
/// launched through the gateway: if `factory.gateway.clients` later drops that
/// harness, the restart fails closed instead of silently falling back to direct.
pub(crate) fn apply_supervisor(
    config: &mut PtyConfig,
    cas_root: Option<&PathBuf>,
    name: &str,
    require_gateway: bool,
) {
    let pin = pinned_route();
    route_supervisor_with_pin(config, cas_root, name, pin.as_deref(), require_gateway);
}

pub(crate) fn is_gateway_routed(config: &PtyConfig) -> bool {
    config
        .env
        .iter()
        .rev()
        .find(|(key, _)| key == TRANSPORT_ENV)
        .is_some_and(|(_, value)| value == "gateway")
}

#[cfg(test)]
fn route_supervisor(config: &mut PtyConfig, cas_root: Option<&PathBuf>, name: &str) {
    route_supervisor_with_pin(config, cas_root, name, Some("gateway"), false);
}

fn route_supervisor_with_pin(
    config: &mut PtyConfig,
    cas_root: Option<&PathBuf>,
    name: &str,
    pin: Option<&str>,
    require_gateway: bool,
) {
    let cli = config.effective_command().to_string();
    if !SUPERVISOR_CLIENTS.contains(&cli.as_str()) {
        return;
    }
    let (planned, listed) = decide_with_pin(config, cas_root, &cli, pin, SUPERVISOR_MODEL_SETTING);
    let planned = match planned {
        Plan::Off if require_gateway => {
            Plan::Refused(format!("factory.gateway.clients no longer routes {cli}"))
        }
        planned => planned,
    };
    apply_plan(config, &cli, name, planned, &listed);
}

pub(crate) fn ensure_served(config: &PtyConfig, harness: &str) -> crate::error::Result<()> {
    match refusal(config) {
        Some(reason) => Err(crate::error::Error::pty(format!("refusing to launch {harness}: {reason}"))),
        None => Ok(()),
    }
}

fn refusal(config: &PtyConfig) -> Option<&str> {
    config.env.iter().rev().find(|(key, _)| key == TRANSPORT_ENV)?.1.strip_prefix(REFUSED)
}

fn decide(config: &PtyConfig, cas_root: Option<&PathBuf>, cli: &str) -> (Plan, Vec<String>) {
    let pin = pinned_route();
    decide_with_pin(config, cas_root, cli, pin.as_deref(), WORKER_MODEL_SETTING)
}

fn decide_with_pin(
    config: &PtyConfig,
    cas_root: Option<&PathBuf>,
    cli: &str,
    pin: Option<&str>,
    setting: &str,
) -> (Plan, Vec<String>) {
    let settings = load(cas_root.map(PathBuf::as_path), pin);
    let listed = std::cell::RefCell::new(None);
    let planned = plan(&settings, cli, |endpoint, key| {
        let ids = models(endpoint, key)?;
        let no_gemini = cli == "agy" && agy_default_model(&ids).is_none();
        *listed.borrow_mut() = Some(ids);
        // agy runs Gemini; a hub with none refuses instead of falling back to direct.
        if no_gemini {
            return Err("hub lists no Gemini model for agy".to_string());
        }
        Ok(())
    });
    let listed: Option<Vec<String>> = listed.into_inner();
    let requested = config.args.windows(2).find(|pair| pair[0] == "--model" || pair[0] == "-m").map(|pair| pair[1].as_str());
    let unserved = requested
        .zip(listed.as_deref())
        .and_then(|(model, ids)| unserved_model(cli, model, ids))
        .map(|reason| format!("{reason}. {}", model_remedy(setting)));
    (unserved.map_or(planned, Plan::Refused), listed.unwrap_or_default())
}

fn model_remedy(setting: &str) -> String {
    format!("Set {setting}, or the model you asked for, to one it serves")
}

/// Why the hub cannot run `raw` for `cli`, or `None` when it can or its
/// listing cannot tell: an empty listing, or Claude Code's own `opus` aliases.
fn unserved_model(cli: &str, raw: &str, listed: &[String]) -> Option<String> {
    if cli == "agy" {
        return unserved_agy_model(raw, listed);
    }
    let model = raw.strip_suffix("[1m]").unwrap_or(raw);
    if listed.is_empty() || (cli == "claude" && !model.starts_with("claude-")) {
        return None;
    }
    // An undated id also runs as its dated listing (claude-opus-4-5-20251101).
    let serves = |id: &String| {
        id.eq_ignore_ascii_case(raw) || id.eq_ignore_ascii_case(model) || id.strip_prefix(model).is_some_and(|rest| rest.starts_with("-20"))
    };
    let family = model.split('-').next().unwrap_or(model);
    let served: Vec<&str> = listed.iter().map(String::as_str).filter(|id| id.starts_with(family)).collect();
    let served = if served.is_empty() { format!("no {family} model") } else { served.join(", ") };
    (!listed.iter().any(serves)).then(|| format!("hub does not serve {cli} model {model}; it serves {served}"))
}

fn unserved_agy_model(raw: &str, listed: &[String]) -> Option<String> {
    let model = agy_base_model(raw);
    let served = agy_models(listed);
    let served = if served.is_empty() { "no Gemini model".to_string() } else { served.join(", ") };
    (!listed.iter().any(|id| id == raw || id == model)).then(|| format!("hub does not serve agy model {model}; it serves {served}"))
}

/// Under the hub agy's catalogue is the hub's whole listing in no fixed
/// order, so a launch without `--model` would land on an arbitrary Claude,
/// GPT or Grok model. Default to the first Gemini text model by id.
fn agy_default_model(listed: &[String]) -> Option<String> {
    agy_models(listed).first().copied().map(str::to_string)
}

fn agy_models(listed: &[String]) -> Vec<&str> {
    let mut gemini: Vec<&str> =
        listed.iter().map(String::as_str).filter(|id| id.starts_with("gemini-") && !id.contains("image")).collect();
    gemini.sort_unstable();
    gemini
}

/// agy keeps at most 32 models outside its built-in catalogue and drops the rest
/// of a discovered listing, so a requested model past that point is not
/// recognized and agy starts on its default instead. Pin the catalogue to the
/// requested model and the hub's Gemini models.
/// <https://docs.cloud.google.com/gemini/enterprise/docs/ai-developer-tools/deploy-enterprise-gateway>
fn agy_catalogue(args: &[String], listed: &[String]) -> String {
    let requested = args.windows(2).find(|pair| pair[0] == "--model").map(|pair| pair[1].as_str());
    let mut catalogue: Vec<&str> = requested.into_iter().filter(|model| listed.iter().any(|id| id == model)).collect();
    for model in agy_models(listed) {
        if !catalogue.contains(&model) {
            catalogue.push(model);
        }
    }
    catalogue.truncate(32);
    catalogue.join(",")
}

fn agy_base_model(model: &str) -> &str {
    ["low", "medium", "high", "xhigh"].iter().find_map(|tier| model.strip_suffix(&format!("-{tier}"))).unwrap_or(model)
}

fn take_effort(args: &mut Vec<String>) -> Option<String> {
    let at = args.iter().position(|arg| arg == "--effort").filter(|at| at + 1 < args.len())?;
    args.drain(at..=at + 1).nth(1)
}

fn grok_default_model(listed: &[String]) -> Option<String> {
    let mut grok: Vec<&str> = listed
        .iter()
        .map(String::as_str)
        .filter(|id| {
            id.starts_with("grok-")
                && !id.contains("image")
                && !id.contains("video")
                && !id.contains("tts")
                && !id.contains("voice")
        })
        .collect();
    grok.sort_unstable();
    grok.first().copied().map(str::to_string)
}

fn grok_auth_provider_command(key_file: &Path) -> String {
    let escaped = key_file.to_string_lossy().replace('\'', "'\\''");
    format!("cat '{escaped}'")
}

fn apply_plan(config: &mut PtyConfig, cli: &str, worker: &str, plan: Plan, listed: &[String]) {
    let transport = match plan {
        Plan::Off => return,
        Plan::Refused(reason) => {
            tracing::warn!(worker, cli, %reason, "factory worker gateway refused");
            format!("{REFUSED}{reason}")
        }
        Plan::Gateway { endpoint, key_file } => {
            // The hub's address stays in the request config only: never logged or recorded (operator, 6:46 PM).
            tracing::info!(worker, cli, "factory worker gateway transport");
            let client = format!("cassy/{worker}");
            config.env.push((GATEWAY_KEY_FILE_ENV.into(), key_file.to_string_lossy().into_owned()));
            if cli == "codex" {
                config.env.push(("CODEX_INTERNAL_ORIGINATOR_OVERRIDE".into(), client));
                let provider = toml::Value::Table(toml::map::Map::from_iter([
                    ("name".to_string(), toml::Value::String("Cassy gateway".into())),
                    ("base_url".to_string(), toml::Value::String(format!("{endpoint}/v1"))),
                    ("env_key".to_string(), toml::Value::String(CODEX_GATEWAY_KEY_ENV.into())),
                    ("wire_api".to_string(), toml::Value::String("responses".into())),
                ]));
                config.args.extend([
                    "-c".into(),
                    format!("model_provider=\"{CODEX_PROVIDER}\""),
                    "-c".into(),
                    format!("model_providers.{CODEX_PROVIDER}={provider}"),
                ]);
            } else if cli == "agy" {
                // agy's enterprise-gateway route: no Google sign-in. The key
                // is added by Pty::spawn as AGY_LLM_GATEWAY_API_KEY.
                config.env.push(("AGY_LLM_GATEWAY_URL".into(), endpoint.clone()));
                if !config.args.iter().any(|arg| arg == "--model")
                    && let Some(model) = agy_default_model(listed)
                {
                    let (model, effort) = cas_pty::agy_model_effort(Some(model), take_effort(&mut config.args));
                    for (flag, value) in [("--model", model), ("--effort", effort)] {
                        if let Some(value) = value {
                            config.args.extend([flag.into(), value]);
                        }
                    }
                }
                config.env.push(("AGY_LLM_GATEWAY_MODELS".into(), agy_catalogue(&config.args, listed)));
            } else if cli == "grok" {
                config.env.push(("GROK_MODELS_BASE_URL".into(), format!("{endpoint}/v1")));
                config.env.push((
                    "GROK_AUTH_PROVIDER_COMMAND".into(),
                    grok_auth_provider_command(&key_file),
                ));
                config.env_remove.extend(["XAI_API_KEY".into(), "GROK_CODE_XAI_API_KEY".into()]);
                if !config.args.iter().any(|arg| arg == "--model" || arg == "-m")
                    && let Some(model) = grok_default_model(listed)
                {
                    config.args.extend(["--model".into(), model]);
                }
            } else {
                config.env.push(("ANTHROPIC_BASE_URL".into(), endpoint.clone()));
                config.env.push(("CLAUDE_AGENT_SDK_CLIENT_APP".into(), client));
            }
            "gateway".to_string()
        }
    };
    if cli == "codex" {
        // Codex starts `cas serve` with a restricted environment.
        let value = serde_json::to_string(&transport).expect("serializing a string cannot fail");
        config.args.extend(["-c".into(), format!("mcp_servers.cs.env.{TRANSPORT_ENV}={value}")]);
    }
    config.env.push((TRANSPORT_ENV.into(), transport));
}

/// Hub settings come from the user-level `~/.cas/config.toml`, overridden
/// field by field by the project. A session pin decides `enabled`; without
/// one, only the project's own `enabled` counts.
fn load(cas_root: Option<&Path>, pin: Option<&str>) -> FactoryGatewayConfig {
    let Some(root) = cas_root else { return FactoryGatewayConfig::default() };
    let settings = merged(root);
    let enabled = match pin.map(str::trim) {
        Some("gateway") => true,
        Some("direct") => false,
        _ => settings.enabled,
    };
    if !enabled {
        return FactoryGatewayConfig::default();
    }
    FactoryGatewayConfig { enabled, ..settings }
}

fn merged(root: &Path) -> FactoryGatewayConfig {
    let project = read_raw_table(&root.join("config.toml"));
    let user = dirs::home_dir()
        .map(|home| read_table(&home.join(".cas/config.toml")))
        .unwrap_or_default();
    FactoryGatewayConfig {
        enabled: project.enabled.unwrap_or(user.enabled),
        endpoint: project.endpoint.or(user.endpoint),
        key_file: project.key_file.or(user.key_file),
        clients: project.clients.or(user.clients),
        dashboard: user.dashboard,
        dashboard_key_file: user.dashboard_key_file,
    }
}

/// What New Session may offer for a project: the route preselected by the
/// project's own setting, the routed worker harnesses, the supervisors it
/// carries from startup, and whether the hub is ready now. Never carries the
/// endpoint or key.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SessionRouteOption {
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub preselected: &'static str,
    pub clients: Vec<String>,
    pub supervisor_clients: Vec<String>,
}

pub fn session_route_option(cas_root: &Path) -> SessionRouteOption {
    session_route_option_from(&merged(cas_root))
}

/// Machine-level gateway route option when `~/.cas/config.toml` enables
/// `[factory.gateway]`, used before a project is selected.
pub fn session_route_option_for_machine() -> Option<SessionRouteOption> {
    let user = dirs::home_dir()
        .map(|home| read_table(&home.join(".cas/config.toml")))
        .unwrap_or_default();
    user.enabled.then(|| session_route_option_from(&user))
}

fn session_route_option_from(settings: &FactoryGatewayConfig) -> SessionRouteOption {
    let clients = GATEWAY_CLIENTS
        .into_iter()
        .filter(|cli| settings.clients.as_ref().is_none_or(|clients| clients.iter().any(|c| c.trim() == *cli)))
        .map(str::to_string)
        .collect::<Vec<_>>();
    let readiness = if clients.is_empty() {
        Err("factory.gateway.clients routes no Claude, Codex, agy or Grok harnesses".to_string())
    } else {
        ready(settings, probe).map(|_| ())
    };
    let supervisor_clients = clients.iter().filter(|cli| SUPERVISOR_CLIENTS.contains(&cli.as_str())).cloned().collect();
    SessionRouteOption {
        available: readiness.is_ok(),
        reason: readiness.err(),
        preselected: if settings.enabled { "gateway" } else { "direct" },
        clients,
        supervisor_clients,
    }
}

/// The machine's own hub settings (`<home>/.cas/config.toml`), independent of any project.
pub fn user_settings(home: &Path) -> FactoryGatewayConfig {
    read_table(&home.join(".cas/config.toml"))
}

/// Effective `[factory.gateway]` settings for `cas_root`, merging user
/// `~/.cas/config.toml`, project `<cas_root>/config.toml`, and the session pin
/// (`CAS_FACTORY_GATEWAY` / startup pin). Returns `enabled = false` when
/// gateway routing is off.
pub fn effective_settings(cas_root: &Path) -> FactoryGatewayConfig {
    load(Some(cas_root), pinned_route().as_deref())
}

/// The same spawn-time readiness check workers get: private endpoint, 0600
/// key file, and a 200 model listing for that key.
pub fn readiness(settings: &FactoryGatewayConfig) -> Result<(), String> {
    ready(settings, probe).map(|_| ())
}

/// `loopback` or `tailnet` for a validated endpoint, so callers can say where
/// the hub is without showing its address.
pub fn host_kind(endpoint: &str) -> Option<&'static str> {
    let host = url::Url::parse(validate_endpoint(endpoint).ok()?.as_str()).ok()?.host()?.to_owned();
    Some(match host {
        url::Host::Ipv4(ip) if ip.is_loopback() => "loopback",
        url::Host::Ipv6(ip) if ip.is_loopback() => "loopback",
        url::Host::Domain(name) if name.eq_ignore_ascii_case("localhost") => "loopback",
        _ => "tailnet",
    })
}

#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct RawGatewayTable {
    enabled: Option<bool>,
    endpoint: Option<String>,
    key_file: Option<String>,
    clients: Option<Vec<String>>,
}

fn read_raw_table(path: &Path) -> RawGatewayTable {
    #[derive(serde::Deserialize, Default)]
    #[serde(default)]
    struct Factory {
        gateway: RawGatewayTable,
    }
    #[derive(serde::Deserialize, Default)]
    #[serde(default)]
    struct Document {
        factory: Factory,
    }
    cas_types::fs_stamp::read_cached_text(path)
        .ok()
        .and_then(|raw| toml::from_str::<Document>(&raw).ok())
        .map(|document| document.factory.gateway)
        .unwrap_or_default()
}

fn read_table(path: &Path) -> FactoryGatewayConfig {
    #[derive(serde::Deserialize, Default)]
    #[serde(default)]
    struct Factory {
        gateway: FactoryGatewayConfig,
    }
    #[derive(serde::Deserialize, Default)]
    #[serde(default)]
    struct Document {
        factory: Factory,
    }
    cas_types::fs_stamp::read_cached_text(path)
        .ok()
        .and_then(|raw| toml::from_str::<Document>(&raw).ok())
        .map(|document| document.factory.gateway)
        .unwrap_or_default()
}

fn plan(settings: &FactoryGatewayConfig, cli: &str, probe: impl Fn(&str, &str) -> Result<(), String>) -> Plan {
    if !settings.enabled || !GATEWAY_CLIENTS.contains(&cli) {
        return Plan::Off;
    }
    let routed = settings.clients.as_ref().is_none_or(|clients| clients.iter().any(|c| c.trim() == cli));
    if !routed {
        return Plan::Off;
    }
    ready(settings, probe).unwrap_or_else(|reason| Plan::Refused(format!("the home gateway is not ready: {reason}")))
}

/// Whether `cli` (`claude`, `codex`, `agy`, `grok`) routes through the Home Gateway for
/// this project/session.
pub fn routes_worker_client(cas_root: &Path, cli: &str) -> bool {
    let settings = load(Some(cas_root), pinned_route().as_deref());
    settings.enabled
        && GATEWAY_CLIENTS.contains(&cli)
        && settings.clients.as_ref().is_none_or(|clients| clients.iter().any(|c| c.trim() == cli))
}

/// Whether `cli` (`claude`, `codex`, `agy`, `grok`) routes a supervisor through the Home
/// Gateway for this project or machine.
pub fn routes_supervisor_client(cas_root: Option<&Path>, cli: &str) -> bool {
    let settings = load_for_oneshot(cas_root, pinned_route().as_deref());
    settings.enabled
        && SUPERVISOR_CLIENTS.contains(&cli)
        && settings.clients.as_ref().is_none_or(|clients| clients.iter().any(|c| c.trim() == cli))
}

/// Verify Home Gateway readiness for a supervisor launch. Fails closed when gateway
/// mode is enabled for `cli` and the hub is unreachable, misconfigured, or cannot serve
/// the requested model.
pub fn verify_supervisor_route(
    cas_root: Option<&Path>,
    cli: &str,
    model: Option<&str>,
) -> Result<Option<Vec<String>>, String> {
    let settings = load_for_oneshot(cas_root, pinned_route().as_deref());
    verify_worker_route_with(&settings, cli, model, SUPERVISOR_MODEL_SETTING, models)
}

/// Verify Home Gateway readiness for a worker spawn and return the hub's model
/// listing. Returns `Ok(None)` when gateway routing is off for `cli`,
/// `Ok(Some(models))` when ready, and `Err(reason)` (fail closed) when enabled
/// and unreachable, misconfigured, or unable to serve the requested model.
pub fn verify_worker_route(
    cas_root: &Path,
    cli: &str,
    model: Option<&str>,
) -> Result<Option<Vec<String>>, String> {
    let settings = load(Some(cas_root), pinned_route().as_deref());
    verify_worker_route_with(&settings, cli, model, WORKER_MODEL_SETTING, models)
}

fn verify_worker_route_with(
    settings: &FactoryGatewayConfig,
    cli: &str,
    model: Option<&str>,
    setting: &str,
    fetch: impl Fn(&str, &str) -> Result<Vec<String>, String>,
) -> Result<Option<Vec<String>>, String> {
    if !settings.enabled || !GATEWAY_CLIENTS.contains(&cli) {
        return Ok(None);
    }
    if !settings.clients.as_ref().is_none_or(|clients| clients.iter().any(|c| c.trim() == cli)) {
        return Ok(None);
    }
    let listed = std::cell::RefCell::new(Vec::new());
    let planned = plan(settings, cli, |endpoint, key| {
        let ids = fetch(endpoint, key)?;
        let no_gemini = cli == "agy" && agy_default_model(&ids).is_none();
        *listed.borrow_mut() = ids;
        if no_gemini {
            return Err("hub lists no Gemini model for agy".to_string());
        }
        Ok(())
    });
    let ids = listed.into_inner();
    if let Some(requested) = model.map(str::trim).filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case("default"))
        && !ids.is_empty()
        && let Some(reason) = unserved_model(cli, requested, &ids)
    {
        return Err(format!("{reason}. {}", model_remedy(setting)));
    }
    match planned {
        Plan::Off => Ok(None),
        Plan::Gateway { .. } => Ok(Some(ids)),
        Plan::Refused(reason) => Err(reason),
    }
}

fn ready(settings: &FactoryGatewayConfig, probe: impl Fn(&str, &str) -> Result<(), String>) -> Result<Plan, String> {
    let endpoint = validate_endpoint(settings.endpoint.as_deref().unwrap_or_default())?;
    let key_file = settings
        .key_file
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(|path| PathBuf::from(cas_pty::expand_codex_home(path)))
        .ok_or("factory.gateway.key_file is not set")?;
    let key = read_gateway_key(&key_file)?;
    probe(&endpoint, &key)?;
    Ok(Plan::Gateway { endpoint, key_file })
}

/// Accept only loopback and tailnet hubs, normalized without a trailing `/`.
pub fn validate_endpoint(raw: &str) -> Result<String, String> {
    let raw = raw.trim().trim_end_matches('/');
    if raw.is_empty() {
        return Err("factory.gateway.endpoint is not set".into());
    }
    let url = url::Url::parse(raw).map_err(|error| format!("gateway endpoint is not a URL: {error}"))?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("gateway endpoint must be a plain http(s) URL".into());
    }
    let private = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback() || (ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback() || ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
        Some(url::Host::Domain(host)) => {
            let host = host.to_ascii_lowercase();
            host == "localhost" || (host.ends_with(".ts.net") && host.len() > ".ts.net".len())
        }
        None => false,
    };
    if !private {
        return Err("gateway endpoint must be loopback or tailnet (100.64.0.0/10, *.ts.net)".into());
    }
    Ok(raw.to_string())
}

/// Readiness: the hub's model listing must answer 200 for this key.
fn probe(endpoint: &str, key: &str) -> Result<(), String> {
    models(endpoint, key).map(|_| ())
}

/// The model ids the hub lists for this key.
fn models(endpoint: &str, key: &str) -> Result<Vec<String>, String> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(2))
        .timeout(Duration::from_secs(5))
        .redirects(0)
        .build();
    match agent
        .get(&format!("{endpoint}/v1/models"))
        .set("Authorization", &format!("Bearer {key}"))
        .call()
    {
        Ok(response) if response.status() == 200 => {
            let listing: serde_json::Value =
                serde_json::from_str(&response.into_string().unwrap_or_default()).unwrap_or_default();
            Ok(listing
                .get("data")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|model| model.get("id").and_then(serde_json::Value::as_str))
                .map(str::to_string)
                .collect())
        }
        Ok(response) => Err(format!("hub readiness answered {}", response.status())),
        Err(ureq::Error::Status(code @ (401 | 403), _)) => Err(format!("hub refused the client key ({code})")),
        Err(ureq::Error::Status(code, _)) => Err(format!("hub readiness answered {code}")),
        Err(ureq::Error::Transport(error)) => Err(format!("hub unreachable ({})", error.kind())),
    }
}

/// Only for a supervisor recorded as gateway-routed. The machine hub serves
/// several sessions, so its own process pin cannot decide this route.
pub fn claude_supervisor_models(cas_root: &Path, max_age: Duration) -> Option<Vec<String>> {
    use std::collections::HashMap;
    use std::hash::{BuildHasher, RandomState};
    use std::sync::{Arc, LazyLock, Mutex};
    use tokio::time::Instant;

    // Share only the upstream response, never the local account's additions.
    // Serialize concurrent picker reads per route without retaining a bearer key.
    type Slot = Arc<Mutex<Option<(Instant, Result<Vec<String>, String>)>>>;
    static READS: LazyLock<Mutex<HashMap<u64, Slot>>> = LazyLock::new(Default::default);
    static HASH: LazyLock<RandomState> = LazyLock::new(RandomState::new);
    let settings = load(Some(cas_root), Some("gateway"));
    verify_worker_route_with(&settings, "claude", None, SUPERVISOR_MODEL_SETTING, |endpoint, key| {
        let route = HASH.hash_one((endpoint, key));
        let slot = READS.lock().unwrap_or_else(|p| p.into_inner()).entry(route).or_default().clone();
        let mut latest = slot.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((at, result)) = &*latest && at.elapsed() < max_age {
            return result.clone();
        }
        let result = models(endpoint, key);
        *latest = Some((Instant::now(), result.clone()));
        result
    }).ok().flatten()
}

/// The model ids the hub lists when a Codex worker spawned now would route
/// through it (same route and readiness rules as [`apply`]); `None` when it
/// would start direct, so the account's own catalogue applies instead.
pub fn codex_hub_models(cas_root: &Path) -> Option<Vec<String>> {
    codex_hub_models_with(&load(Some(cas_root), pinned_route().as_deref()), models)
}

fn codex_hub_models_with(
    settings: &FactoryGatewayConfig,
    fetch: impl Fn(&str, &str) -> Result<Vec<String>, String>,
) -> Option<Vec<String>> {
    let listed = std::cell::RefCell::new(Vec::new());
    let routed = plan(settings, "codex", |endpoint, key| {
        *listed.borrow_mut() = fetch(endpoint, key)?;
        Ok(())
    });
    let listed = listed.into_inner();
    (matches!(routed, Plan::Gateway { .. }) && !listed.is_empty()).then_some(listed)
}

/// Resolved Home Gateway transport for a headless daemon-owned verifier.
/// Never formats or logs the endpoint URL or client key.
#[derive(Clone)]
pub struct VerifierTransport {
    endpoint: String,
    key: String,
    listed_models: Vec<String>,
}

impl std::fmt::Debug for VerifierTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VerifierTransport")
            .field("endpoint", &"<redacted>")
            .field("key", &"<redacted>")
            .field("listed_models_count", &self.listed_models.len())
            .finish()
    }
}

impl VerifierTransport {
    pub fn new_for_test(endpoint: String, key: String, listed_models: Vec<String>) -> Self {
        Self { endpoint, key, listed_models }
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    /// Codex `-c` overrides routing `codex exec` through `cas_gateway`.
    pub fn codex_provider_args(&self) -> Vec<String> {
        let provider = toml::Value::Table(toml::map::Map::from_iter([
            ("name".to_string(), toml::Value::String("Cassy gateway".into())),
            ("base_url".to_string(), toml::Value::String(format!("{}/v1", self.endpoint))),
            ("env_key".to_string(), toml::Value::String(CODEX_GATEWAY_KEY_ENV.into())),
            ("wire_api".to_string(), toml::Value::String("responses".into())),
        ]));
        vec![
            "-c".into(),
            format!("model_provider=\"{CODEX_PROVIDER}\""),
            "-c".into(),
            format!("model_providers.{CODEX_PROVIDER}={provider}"),
        ]
    }

    /// `AGY_LLM_GATEWAY_MODELS` catalogue pinned for `model` and the hub's Gemini models.
    pub fn agy_models_env(&self, model: &str) -> String {
        let args = ["--model".to_string(), model.to_string()];
        agy_catalogue(&args, &self.listed_models)
    }

    /// Refusal when `model` is not served by this gateway for `cli`.
    pub fn unserved_model(&self, cli: &str, model: &str) -> Option<String> {
        unserved_model(cli, model, &self.listed_models)
    }
}

/// Resolve the Home Gateway for a daemon-owned pre-merge verifier.
/// Returns `Ok(None)` in direct mode; fails closed (`Err`) without logging the
/// endpoint URL or client key when gateway mode is enabled and not ready.
pub fn resolve_for_verifier(cas_root: &Path) -> Result<Option<VerifierTransport>, String> {
    let settings = load(Some(cas_root), pinned_route().as_deref());
    resolve_verifier_with(&settings, models)
}

fn resolve_verifier_with(
    settings: &FactoryGatewayConfig,
    fetch: impl Fn(&str, &str) -> Result<Vec<String>, String>,
) -> Result<Option<VerifierTransport>, String> {
    if !settings.enabled {
        return Ok(None);
    }
    let endpoint = validate_endpoint(settings.endpoint.as_deref().unwrap_or_default())
        .map_err(|reason| format!("verifier_gateway_unavailable: {reason}"))?;
    let key_file = settings
        .key_file
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(|path| PathBuf::from(cas_pty::expand_codex_home(path)))
        .ok_or_else(|| "verifier_gateway_unavailable: factory.gateway.key_file is not set".to_string())?;
    let key = read_gateway_key(&key_file)
        .map_err(|reason| format!("verifier_gateway_unavailable: {reason}"))?;
    let listed_models = fetch(&endpoint, &key)
        .map_err(|reason| format!("verifier_gateway_unavailable: the home gateway is not ready: {reason}"))?;
    Ok(Some(VerifierTransport { endpoint, key, listed_models }))
}

/// Resolve the Home Gateway for a one-shot CLI runner (such as read-only
/// `codex exec` or internal light-lane jobs). Returns `Ok(None)` when gateway
/// mode is off or does not route `cli`; fails closed (`Err`) without logging
/// the endpoint URL or client key when enabled and not ready.
pub fn resolve_for_oneshot(cas_root: Option<&Path>, cli: &str) -> Result<Option<VerifierTransport>, String> {
    let settings = load_for_oneshot(cas_root, pinned_route().as_deref());
    resolve_oneshot_with(&settings, cli, models)
}

fn load_for_oneshot(cas_root: Option<&Path>, pin: Option<&str>) -> FactoryGatewayConfig {
    if let Some(root) = cas_root {
        return load(Some(root), pin);
    }
    let user = dirs::home_dir()
        .map(|home| read_table(&home.join(".cas/config.toml")))
        .unwrap_or_default();
    let enabled = match pin.map(str::trim) {
        Some("gateway") => true,
        Some("direct") => false,
        _ => user.enabled,
    };
    if !enabled {
        return FactoryGatewayConfig::default();
    }
    FactoryGatewayConfig { enabled, ..user }
}

fn resolve_oneshot_with(
    settings: &FactoryGatewayConfig,
    cli: &str,
    fetch: impl Fn(&str, &str) -> Result<Vec<String>, String>,
) -> Result<Option<VerifierTransport>, String> {
    if !settings.enabled {
        return Ok(None);
    }
    if settings.clients.as_ref().is_some_and(|clients| !clients.iter().any(|c| c.trim() == cli)) {
        return Ok(None);
    }
    let endpoint = validate_endpoint(settings.endpoint.as_deref().unwrap_or_default())
        .map_err(|reason| format!("the home gateway is not ready: {reason}"))?;
    let key_file = settings
        .key_file
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(|path| PathBuf::from(cas_pty::expand_codex_home(path)))
        .ok_or_else(|| "the home gateway is not ready: factory.gateway.key_file is not set".to_string())?;
    let key = read_gateway_key(&key_file)
        .map_err(|reason| format!("the home gateway is not ready: {reason}"))?;
    let listed_models = fetch(&endpoint, &key)
        .map_err(|reason| format!("the home gateway is not ready: {reason}"))?;
    Ok(Some(VerifierTransport { endpoint, key, listed_models }))
}

#[cfg(test)]
#[path = "gateway_tests.rs"]
mod tests;
