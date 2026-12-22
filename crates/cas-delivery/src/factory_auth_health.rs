//! Harness account-health evidence read from a worker's own transcript.
//!
//! A worker whose harness refuses its very first turn for an account reason —
//! a revoked Codex refresh token, an expired Claude OAuth session — is not a
//! slow worker. It is a dead one that will heartbeat forever: the harness
//! process stays up, the MCP child stays registered, and the only trace is one
//! line in a rollout file. In the incident this module exists for, four Codex
//! workers each ended their first turn in ~1.2s with
//! `codex_error_info: "unauthorized"` and were still listed as live, assigned
//! and unstarted 34 minutes later.
//!
//! The scanners here are deliberately pure over transcript text so the
//! incident's own rollout can be replayed as a fixture, and deliberately
//! "latest terminal turn wins" so a transient failure the harness itself
//! retried past cannot kill a working worker.

/// What a transcript says about the account behind a harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthFailureEvidence {
    /// The most recent terminal turn failed for an account reason.
    Failed {
        /// The harness's own message, already free of secrets.
        message: String,
        /// Durable identity for this episode (timestamp when available), so a
        /// relay is sent once per failure rather than once per scan.
        occurrence: String,
    },
    /// A terminal turn completed without an account error, or the transcript
    /// belongs to a harness this scanner does not read.
    Healthy,
    /// Nothing could be read. Explicitly not "healthy": an unreadable
    /// transcript must never be used to close an open episode.
    Unavailable,
}

impl AuthFailureEvidence {
    pub fn failed(&self) -> bool {
        matches!(self, Self::Failed { .. })
    }
}

/// What one Codex transcript record says about the account behind it.
///
/// Shared by the daemon's blocker relay ([`codex_rollout_auth_failure`]) and
/// the worker liveness reader, so both agree on which provider errors are
/// fatal (cas-5e3c, GH #1130).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodexRecordVerdict {
    /// The provider refused the turn for a reason no retry fixes: the account
    /// is unauthorized, or it cannot use the requested model.
    Fatal(String),
    /// A terminal turn that did not fail fatally: the harness reached the
    /// model, so the account and model work.
    Healthy,
    /// Any other record, including non-fatal errors such as a dropped stream.
    Neutral,
}

/// Classify one Codex record. Only structured error records count; a tool
/// output that merely quotes an error string is `Neutral`.
///
/// Three shapes carry a fatal refusal:
/// - a rollout `event_msg` `task_complete` whose `error` has an authorization
///   `codex_error_info`, or whose `error.message` names a refused model (the
///   real shape of the GH #1130 rollouts: `codex_error_info: "other"` with the
///   provider's 400 body as a JSON string);
/// - a rollout `event_msg` whose payload `type` is `error`;
/// - a bare `{"type":"error","status":400,"error":{...}}` record.
pub fn codex_record_verdict(record: &serde_json::Value) -> CodexRecordVerdict {
    let kind = record.get("type").and_then(serde_json::Value::as_str);
    if kind == Some("error") {
        return fatal_error_message(record).map_or(CodexRecordVerdict::Neutral, CodexRecordVerdict::Fatal);
    }
    if kind != Some("event_msg") {
        return CodexRecordVerdict::Neutral;
    }
    let payload = record.get("payload").unwrap_or(&serde_json::Value::Null);
    match payload.get("type").and_then(serde_json::Value::as_str) {
        Some("error") => {
            fatal_error_message(payload).map_or(CodexRecordVerdict::Neutral, CodexRecordVerdict::Fatal)
        }
        Some("task_complete" | "turn_completed") => match payload.get("error") {
            Some(error) if !error.is_null() => fatal_error_message(error)
                // Any terminal turn that did not fail fatally closes the
                // episode, including one that failed for an unrelated reason:
                // the harness reached the model, so the credential worked.
                .map_or(CodexRecordVerdict::Healthy, CodexRecordVerdict::Fatal),
            _ => CodexRecordVerdict::Healthy,
        },
        _ => CodexRecordVerdict::Neutral,
    }
}

/// The provider's message when `error` is a fatal account or model refusal.
fn fatal_error_message(error: &serde_json::Value) -> Option<String> {
    let info = error
        .get("codex_error_info")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let message = innermost_error_message(error);
    if codex_error_info_is_auth(info) {
        return Some(message.unwrap_or_else(|| "Codex refused the turn as unauthorized".to_string()));
    }
    message.filter(|message| message_is_model_refusal(message))
}

/// Codex nests the provider body as a JSON string inside `message`; unwrap it
/// so the supervisor reads the provider's sentence rather than escaped JSON.
fn innermost_error_message(value: &serde_json::Value) -> Option<String> {
    fn walk(value: &serde_json::Value, depth: usize) -> Option<String> {
        if depth > 4 {
            return None;
        }
        match value {
            serde_json::Value::String(text) => {
                let trimmed = text.trim();
                if trimmed.starts_with('{')
                    && let Ok(inner) = serde_json::from_str::<serde_json::Value>(trimmed)
                    && let Some(found) = walk(&inner, depth + 1)
                {
                    return Some(found);
                }
                (!trimmed.is_empty()).then(|| trimmed.to_string())
            }
            serde_json::Value::Object(object) => ["error", "message"]
                .into_iter()
                .filter_map(|key| object.get(key))
                .find_map(|child| walk(child, depth + 1)),
            _ => None,
        }
    }
    walk(value, 0)
}

/// A provider refusal of the requested model, which no retry can fix: the
/// ChatGPT-account wording from GH #1130 and the generic unknown-model forms.
/// "Selected model is at capacity" deliberately does not match.
pub fn message_is_model_refusal(message: &str) -> bool {
    let lowered = message.to_ascii_lowercase();
    let [chatgpt_account, model, refusals @ ..] = MODEL_REFUSAL_NEEDLES;
    lowered.contains(chatgpt_account)
        || lowered.contains(model) && refusals.iter().any(|refusal| lowered.contains(refusal))
}

/// The only text [`message_is_model_refusal`] reads, so a reader that cannot
/// hold a whole message can report which of these it holds.
pub const MODEL_REFUSAL_NEEDLES: [&str; 6] = [
    "not supported when using codex with a chatgpt account",
    "model",
    "is not supported",
    "does not exist",
    "model_not_found",
    "do not have access",
];

/// Codex writes one JSON object per line; the fields we need live under
/// `payload` on `event_msg` records. See [`codex_record_verdict`] for which
/// records count. `last_agent_message` being null is what distinguishes
/// "died before saying anything" from "worked, then hit a wall".
pub fn codex_rollout_auth_failure(tail: &str) -> AuthFailureEvidence {
    let mut latest: Option<AuthFailureEvidence> = None;
    for (index, line) in tail.lines().enumerate() {
        let Ok(record) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        match codex_record_verdict(&record) {
            CodexRecordVerdict::Neutral => {}
            CodexRecordVerdict::Healthy => latest = Some(AuthFailureEvidence::Healthy),
            CodexRecordVerdict::Fatal(message) => {
                let occurrence = record
                    .get("timestamp")
                    .and_then(serde_json::Value::as_str)
                    .map_or_else(|| format!("line-{index}"), str::to_owned);
                latest = Some(AuthFailureEvidence::Failed {
                    message,
                    occurrence,
                });
            }
        }
    }
    latest.unwrap_or(AuthFailureEvidence::Unavailable)
}

fn codex_error_info_is_auth(info: &str) -> bool {
    matches!(
        info.to_ascii_lowercase().as_str(),
        "unauthorized" | "unauthenticated" | "auth_error" | "invalid_credentials"
    )
}

/// Whether a Codex account can run a model, read from its own `CODEX_HOME`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodexModelSupport {
    /// The account's catalogue lists the model, or the account is not a
    /// ChatGPT account (API-key accounts are not restricted by this list).
    Supported,
    /// A fresh ChatGPT-account catalogue that does not list the model: every
    /// turn would die with "not supported when using Codex with a ChatGPT
    /// account" (GH #1130).
    Unsupported { catalog: std::path::PathBuf, listed: Vec<String> },
    /// No usable evidence. Not a refusal: a missing or stale catalogue says
    /// nothing about a model released since it was written.
    Unverified(String),
}

/// A catalogue older than this may predate the model, so it cannot refuse it.
const CODEX_CATALOG_MAX_AGE_DAYS: i64 = 7;

/// The numeric components of a codex version (`codex-cli 0.163.0` → [0,163,0]),
/// from the first token that starts with a digit, so a trailing token such
/// as `(abc1234)` cannot hide it (cas-c8de).
fn codex_version_parts(version: &str) -> Option<Vec<u64>> {
    let token = version
        .split_whitespace()
        .map(|token| token.trim_start_matches('v'))
        .find(|token| token.starts_with(|c: char| c.is_ascii_digit()))?;
    let parts: Vec<u64> = token
        .split(['.', '-', '+'])
        .map_while(|part| part.parse().ok())
        .collect();
    (!parts.is_empty()).then_some(parts)
}

/// `older < newer` with missing trailing components read as zero, so 0.163
/// and 0.163.0 are the same version (cas-c8de).
fn codex_version_older(older: &[u64], newer: &[u64]) -> bool {
    let len = older.len().max(newer.len());
    let padded = |parts: &[u64]| parts.iter().copied().chain(std::iter::repeat(0)).take(len).collect::<Vec<_>>();
    padded(older) < padded(newer)
}

/// Codex records the ChatGPT account's model list in `models_cache.json`
/// beside `auth.json`; a model absent from a fresh list is one the account
/// cannot run (cas-5e3c).
///
/// cas-49d3: the server filters that list by the client that fetched it. An
/// older codex (ChatGPT.app bundles 0.146) rewrites the cache with a catalogue
/// lacking newer models such as gpt-6.1-sol, which the installed codex can
/// run. So a cache whose `client_version` is missing, or older than
/// `installed_codex` (the `codex --version` that will run the worker), is not
/// evidence of absence. With the installed version unknown, a recorded
/// `client_version` keeps the catalogue's verdict. `installed_codex` is asked
/// only when the catalogue would otherwise refuse (cas-c8de).
pub fn codex_account_model_support(
    codex_home: &std::path::Path,
    model: &str,
    now: chrono::DateTime<chrono::Utc>,
    installed_codex: &dyn Fn() -> Option<String>,
) -> CodexModelSupport {
    let read_json = |name: &str| -> Result<serde_json::Value, String> {
        let path = codex_home.join(name);
        let text = std::fs::read_to_string(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        serde_json::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))
    };
    let auth = match read_json("auth.json") {
        Ok(auth) => auth,
        Err(error) => return CodexModelSupport::Unverified(error),
    };
    let mode = auth.get("auth_mode").and_then(serde_json::Value::as_str).unwrap_or_default();
    if !mode.eq_ignore_ascii_case("chatgpt") {
        return CodexModelSupport::Supported;
    }
    let catalog = match read_json("models_cache.json") {
        Ok(catalog) => catalog,
        Err(error) => return CodexModelSupport::Unverified(error),
    };
    let fresh = catalog
        .get("fetched_at")
        .and_then(serde_json::Value::as_str)
        .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
        .is_some_and(|at| (now - at.with_timezone(&chrono::Utc)).num_days() < CODEX_CATALOG_MAX_AGE_DAYS);
    if !fresh {
        return CodexModelSupport::Unverified("models_cache.json is missing fetched_at or is stale".to_string());
    }
    let listed: Vec<String> = catalog
        .get("models")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.get("slug").and_then(serde_json::Value::as_str))
        .map(str::to_string)
        .collect();
    if listed.is_empty() {
        return CodexModelSupport::Unverified("models_cache.json lists no models".to_string());
    }
    if listed.iter().any(|slug| slug.eq_ignore_ascii_case(model.trim())) {
        return CodexModelSupport::Supported;
    }
    let cache_client = catalog
        .get("client_version")
        .and_then(serde_json::Value::as_str)
        .and_then(codex_version_parts);
    let Some(cache_client) = cache_client else {
        return CodexModelSupport::Unverified(
            "models_cache.json does not record the codex client that fetched it".to_string(),
        );
    };
    if let Some(installed) = installed_codex().as_deref().and_then(codex_version_parts)
        && codex_version_older(&cache_client, &installed)
    {
        return CodexModelSupport::Unverified(format!(
            "models_cache.json was fetched by codex {} and lists only that client's models; the installed codex is {}",
            cache_client.iter().map(u64::to_string).collect::<Vec<_>>().join("."),
            installed.iter().map(u64::to_string).collect::<Vec<_>>().join("."),
        ));
    }
    CodexModelSupport::Unsupported {
        catalog: codex_home.join("models_cache.json"),
        listed,
    }
}

/// cas-3857: the model a registry-default Codex run uses on the account at
/// `codex_home`: `preferred`, or the first registry fallback model when the
/// account's catalogue affirmatively lacks it. `None` when it lacks them all.
/// A catalogue that cannot say (stale, missing, older client) keeps `preferred`.
pub fn codex_model_for_account(
    codex_home: &std::path::Path,
    preferred: &str,
    now: chrono::DateTime<chrono::Utc>,
    installed_codex: &dyn Fn() -> Option<String>,
) -> Option<String> {
    std::iter::once(preferred)
        .chain(cas_factory::default_worker_fallback_models(cas_mux::SupervisorCli::Codex))
        .find(|model| !matches!(codex_account_model_support(codex_home, model, now, installed_codex), CodexModelSupport::Unsupported { .. }))
        .map(str::to_string)
}

/// `codex --version` of the codex on `PATH` (the binary a worker spawn runs),
/// bounded by the preflight's own deadline (cas-c8de) so a hung binary
/// cannot stall a spawn; `None` when it cannot be read in time.
pub fn installed_codex_version(deadline: crate::bounded_process::Deadline) -> Option<String> {
    codex_version(crate::bounded_process::Command::new("codex"), deadline)
}

pub fn codex_version(
    mut command: crate::bounded_process::Command,
    deadline: crate::bounded_process::Deadline,
) -> Option<String> {
    let output = crate::bounded_process::run_command(
        command.arg("--version"),
        deadline,
        std::time::Duration::from_secs(3),
    )
    .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (output.status.success() && !text.is_empty()).then_some(text)
}

/// The `CODEX_HOME` a Codex worker runs against: its account directory with
/// `~` expanded, or the default `~/.codex` (spawns clear `CODEX_HOME`).
pub fn codex_home_path(account_dir: Option<&str>) -> Option<std::path::PathBuf> {
    match account_dir {
        Some(dir) => match dir.strip_prefix('~') {
            Some(suffix) => dirs::home_dir().map(|home| home.join(suffix.trim_start_matches('/'))),
            None => Some(std::path::PathBuf::from(dir)),
        },
        None => dirs::home_dir().map(|home| home.join(".codex")),
    }
}

/// Marks lane evidence that came from the hub's model listing rather than a
/// local Codex account catalogue.
pub const HUB_CATALOGUE_EVIDENCE: &str = "hub-catalogue";

/// Whether the Home Gateway `/v1/models` listing can serve a lane recipe's
/// model. Antigravity (`agy`) tier suffixes (`-low`, `-medium`, `-high`,
/// `-xhigh`) fall back to the base model id listed by the hub.
pub fn hub_lists_recipe_model(
    cli: cas_mux::SupervisorCli,
    model: &str,
    listed: &[String],
) -> bool {
    let trimmed = model.trim();
    if listed.iter().any(|slug| slug.eq_ignore_ascii_case(trimmed)) {
        return true;
    }
    if cli == cas_mux::SupervisorCli::Agy {
        let base = ["low", "medium", "high", "xhigh"]
            .iter()
            .find_map(|tier| trimmed.strip_suffix(&format!("-{tier}")))
            .unwrap_or(trimmed);
        return listed.iter().any(|slug| slug.eq_ignore_ascii_case(base));
    }
    false
}

/// Capability evidence and verified hub model catalogues collected for a lane
/// resolution across MCP `spawn_workers`, CLI `cas factory --lane`, and
/// build-routing fallback.
#[derive(Debug, Default)]
pub struct LaneCapabilityContext {
    pub snapshot: cas_factory::CapabilitySnapshot,
    pub gateway_models_by_cli: std::collections::HashMap<cas_mux::SupervisorCli, Vec<String>>,
    pub any_gateway_harness: bool,
}

/// Collect gateway-aware lane capability evidence for `lane` under `cas_root`.
///
/// Harnesses routed through Home Gateway skip local OAuth capability probes and
/// instead verify through `cas_mux::gateway::verify_worker_route`, recording
/// `hub-catalogue` evidence per recipe. Fails closed (`Err(reason)`) when every
/// gateway-routed harness in the lane fails gateway verification.
pub fn collect_lane_capability_context(
    cas_root: &std::path::Path,
    lane: &str,
) -> Result<LaneCapabilityContext, String> {
    let registry = cas_factory::registry().map_err(|error| error.to_string())?;
    let gateway_routes = |cli: cas_mux::SupervisorCli| {
        cas_mux::gateway::routes_worker_client(cas_root, cli.backend().name())
    };
    let lane_def = registry.lanes.get(lane.trim());
    let lane_harnesses: std::collections::BTreeSet<cas_mux::SupervisorCli> = lane_def
        .into_iter()
        .flat_map(|def| def.candidates.iter().chain(&def.fallbacks))
        .filter_map(|id| registry.recipes.get(id).map(|recipe| recipe.harness))
        .filter(|&cli| gateway_routes(cli))
        .collect();
    let needs_direct_probe = lane_def.is_some_and(|def| {
        def.candidates.iter().chain(&def.fallbacks).any(|id| {
            registry
                .recipes
                .get(id)
                .is_some_and(|recipe| !gateway_routes(recipe.harness))
        })
    });
    let mut snapshot = if needs_direct_probe {
        cas_factory_ops::factory_preflight::collect_live_capability_snapshot()
    } else {
        cas_factory::CapabilitySnapshot::default()
    };
    let mut gateway_models_by_cli = std::collections::HashMap::new();
    let now_ms = cas_factory::CapabilitySnapshot::now_ms();
    let mut any_gateway_ok = false;
    let mut first_gateway_err: Option<String> = None;
    for &cli in &lane_harnesses {
        match cas_mux::gateway::verify_worker_route(cas_root, cli.backend().name(), None) {
            Ok(Some(listed)) => {
                any_gateway_ok = true;
                snapshot
                    .availability
                    .retain(|identity, _| identity.harness != cli.backend().name());
                for recipe in registry
                    .recipes
                    .values()
                    .filter(|recipe| recipe.harness == cli)
                {
                    let listed_here = hub_lists_recipe_model(cli, &recipe.model, &listed);
                    let availability = if listed_here {
                        cas_factory::CapabilityAvailability::Available
                    } else {
                        cas_factory::CapabilityAvailability::Unavailable
                    };
                    let reason = format!(
                        "{HUB_CATALOGUE_EVIDENCE}: {} {}",
                        if listed_here {
                            "lists"
                        } else {
                            "does not list"
                        },
                        recipe.model,
                    );
                    snapshot.record(
                        cas_factory::recipe_route_identity(recipe, "default"),
                        cas_factory::CapabilityEvidence::new(availability, now_ms)
                            .with_reason(reason),
                    );
                }
                gateway_models_by_cli.insert(cli, listed);
            }
            Ok(None) => {}
            Err(reason) => {
                if first_gateway_err.is_none() {
                    first_gateway_err = Some(reason.clone());
                }
                let hub_reason = format!("{HUB_CATALOGUE_EVIDENCE}: {reason}");
                snapshot
                    .availability
                    .retain(|identity, _| identity.harness != cli.backend().name());
                for recipe in registry
                    .recipes
                    .values()
                    .filter(|recipe| recipe.harness == cli)
                {
                    snapshot.record(
                        cas_factory::recipe_route_identity(recipe, "default"),
                        cas_factory::CapabilityEvidence::new(
                            cas_factory::CapabilityAvailability::Unavailable,
                            now_ms,
                        )
                        .with_reason(hub_reason.clone()),
                    );
                }
            }
        }
    }
    if !lane_harnesses.is_empty()
        && !any_gateway_ok
        && let Some(reason) = first_gateway_err
    {
        return Err(reason);
    }
    Ok(LaneCapabilityContext {
        snapshot,
        gateway_models_by_cli,
        any_gateway_harness: !lane_harnesses.is_empty(),
    })
}

/// Compute preferred and excluded harnesses for a lane from live Home Gateway
/// quota headroom, plus mark any model-cooled-down recipes as unavailable in
/// `snapshot`. Non-frontier lanes and non-Ok snapshots leave ordering unchanged.
pub fn apply_frontier_quota_preference(
    lane: &str,
    snapshot: &mut cas_factory::CapabilitySnapshot,
    quota: Option<&cas_workflow::provider_quota::ProviderQuotaSnapshot>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(Vec<cas_mux::SupervisorCli>, Vec<(cas_mux::SupervisorCli, String)>), String> {
    if !cas_factory::is_frontier_balanced_lane(lane) {
        return Ok((Vec::new(), Vec::new()));
    }
    let Some(quota) = quota.filter(|quota| quota.is_ok()) else {
        return Ok((Vec::new(), Vec::new()));
    };
    let registry = cas_factory::registry().map_err(|error| error.to_string())?;
    let now_ms = cas_factory::CapabilitySnapshot::now_ms();
    for recipe in registry.recipes.values() {
        let Some(provider) = cas_workflow::provider_quota::QuotaProvider::from_cli(recipe.harness)
        else {
            continue;
        };
        if let Some(until) = quota.model_cooldown_until(provider, &recipe.model, now) {
            snapshot.record(
                cas_factory::recipe_route_identity(recipe, "default"),
                cas_factory::CapabilityEvidence::new(
                    cas_factory::CapabilityAvailability::Unavailable,
                    now_ms,
                )
                .with_reason(format!("hub model cooldown until {}", until.to_rfc3339())),
            );
        }
    }
    let candidates = cas_factory::lane_candidate_harnesses(lane).map_err(|error| error.to_string())?;
    // Individual model-scoped cooldowns are already recorded per recipe in
    // `snapshot` above; only pass a model cooldown to `order_harnesses` (which
    // excludes the entire harness) when EVERY active recipe for that harness in
    // `lane` is cooled down, so intra-harness fallbacks (e.g.
    // `claude_opus_5_6_max` in heavy, `codex_sol_6_2` in standard) remain usable.
    let refs: Vec<(cas_mux::SupervisorCli, Option<&str>)> = candidates
        .iter()
        .map(|(cli, models)| {
            let provider = cas_workflow::provider_quota::QuotaProvider::from_cli(*cli);
            let all_cooled_down = provider.is_some_and(|provider| {
                !models.is_empty()
                    && models
                        .iter()
                        .all(|model| quota.model_cooldown_until(provider, model, now).is_some())
            });
            let model_for_order = all_cooled_down
                .then(|| models.first().map(String::as_str))
                .flatten();
            (*cli, model_for_order)
        })
        .collect();
    Ok(if lane.trim() == "standard" {
        quota.order_standard_workers(&refs, now)
    } else {
        quota.order_harnesses(&refs, now)
    })
}

/// Resolve a lane only after its account has been selected. General capability
/// evidence can describe another Codex home; replace it with this account's
/// model evidence before applying the registry's fallback order. Unverified
/// candidates cannot justify spending a worker/worktree on a lane request.
/// Explicit recipes retain their separate affirmative-absence preflight.
///
/// `hub_models` is the hub's model listing when Codex workers route through
/// the home gateway (GH #2415): those workers have no local `auth.json` or
/// `models_cache.json`, so the hub's catalogue is the evidence instead.
pub fn resolve_lane_account_models(
    lane: &str,
    specs: &mut [cas_mux::WorkerSpec],
    snapshot: &cas_factory::CapabilitySnapshot,
    hub_models: Option<&[String]>,
) -> Result<(String, Vec<String>), String> {
    resolve_lane_account_models_with_quota(lane, specs, snapshot, hub_models, None, chrono::Utc::now())
}

/// Same as [`resolve_lane_account_models`], incorporating live Home Gateway
/// provider quota headroom for frontier lanes (`standard`/`heavy`).
pub fn resolve_lane_account_models_with_quota(
    lane: &str,
    specs: &mut [cas_mux::WorkerSpec],
    snapshot: &cas_factory::CapabilitySnapshot,
    hub_models: Option<&[String]>,
    quota: Option<&cas_workflow::provider_quota::ProviderQuotaSnapshot>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(String, Vec<String>), String> {
    use cas_factory::{CapabilityAvailability, CapabilityEvidence, CapabilitySnapshot};
    let registry = cas_factory::registry().map_err(|error| error.to_string())?;
    let version = std::cell::OnceCell::new();
    let installed = || version.get_or_init(|| installed_codex_version(
        crate::bounded_process::Deadline::after(std::time::Duration::from_secs(3)),
    )).clone();
    let mut decisions = Vec::new();
    for spec in specs.iter() {
        let mut account_snapshot = snapshot.clone();
        if spec.cli == cas_mux::SupervisorCli::Codex {
            let local_home = if hub_models.is_none() {
                let account_dir = spec.config_dir.as_deref().or(spec.requester_config_dir.as_deref());
                let home = codex_home_path(account_dir).ok_or("spawn refused: Codex account home is unavailable")?;
                let binary_available = installed().is_some();
                Some((home, binary_available))
            } else {
                None
            };
            account_snapshot.availability.retain(|identity, _| identity.harness != "codex");
            for recipe in registry.recipes.values().filter(|recipe| recipe.harness == cas_mux::SupervisorCli::Codex) {
                let (availability, reason) = if let Some(listed) = hub_models {
                    let listed_here = listed.iter().any(|slug| slug.eq_ignore_ascii_case(recipe.model.trim()));
                    let availability = if listed_here { CapabilityAvailability::Available } else { CapabilityAvailability::Unavailable };
                    (availability, format!("{HUB_CATALOGUE_EVIDENCE}: {} {}", if listed_here { "lists" } else { "does not list" }, recipe.model))
                } else {
                    let (home, binary_available) = local_home.as_ref().expect("direct mode resolved local codex home");
                    let support = if *binary_available {
                        codex_account_model_support(home, &recipe.model, now, &installed)
                    } else {
                        CodexModelSupport::Unverified("installed Codex version is unavailable".into())
                    };
                    match support {
                        CodexModelSupport::Supported => (CapabilityAvailability::Available, format!("{} supports {}", home.display(), recipe.model)),
                        CodexModelSupport::Unsupported { .. } => (CapabilityAvailability::Unavailable, format!("{} does not list {}", home.display(), recipe.model)),
                        CodexModelSupport::Unverified(reason) => (CapabilityAvailability::Unavailable, format!("{} cannot verify {}: {reason}; refresh the account catalogue with the installed Codex and retry", home.display(), recipe.model)),
                    }
                };
                account_snapshot.record(cas_factory::recipe_route_identity(recipe, "default"),
                    CapabilityEvidence::new(availability, CapabilitySnapshot::now_ms()).with_reason(reason));
            }
        }
        let (preferred, excluded) =
            apply_frontier_quota_preference(lane, &mut account_snapshot, quota, now)?;
        let mut decision = cas_factory::resolve_lane_with_preference(
            lane,
            &account_snapshot,
            &preferred,
            &excluded,
        )
        .map_err(|error| format!("spawn refused before queueing: {error}"))?;
        decision.spec.name = spec.name.clone();
        if decision.spec.cli == spec.cli {
            decision.spec.config_dir = spec.config_dir.clone();
            decision.spec.requester_config_dir = spec.requester_config_dir.clone();
            decision.spec.requester_secure_storage_dir = spec.requester_secure_storage_dir.clone();
        }
        decisions.push(decision);
    }
    let mut recipes = Vec::new();
    let mut warnings = Vec::new();
    for (spec, decision) in specs.iter_mut().zip(decisions) {
        recipes.push(decision.recipe_id);
        warnings.extend(decision.warnings);
        *spec = decision.spec;
    }
    recipes.dedup();
    warnings.sort();
    warnings.dedup();
    Ok((recipes.join(","), warnings))
}

/// Claude's JSONL transcript carries assistant/user records rather than a
/// terminal turn marker, so the account signal is an error record whose text
/// names an authentication failure, with any later assistant output closing
/// the episode.
pub fn claude_transcript_auth_failure(tail: &str) -> AuthFailureEvidence {
    let mut latest: Option<AuthFailureEvidence> = None;
    for (index, line) in tail.lines().enumerate() {
        let Ok(record) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let kind = record
            .get("type")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        // GH #1319: a logged-out Claude writes its refusal as a synthetic
        // assistant record (`isApiErrorMessage: true`, `error:
        // "authentication_failed"`, text "Login expired · Please run
        // /login"). It is not an answer, so it must not read as healthy.
        let api_error = kind == "assistant"
            && record
                .get("isApiErrorMessage")
                .and_then(serde_json::Value::as_bool)
                == Some(true);
        if kind == "assistant" && !api_error {
            // The model answered, so whatever the credential state was, it
            // worked. This is the guard against killing a worker over a
            // transient 401 the harness retried past.
            latest = Some(AuthFailureEvidence::Healthy);
            continue;
        }
        let auth_error = api_error
            && record.get("error").and_then(serde_json::Value::as_str)
                == Some("authentication_failed");
        let text = match api_error {
            true => Some(claude_api_error_text(&record))
                .filter(|text| !text.is_empty())
                .unwrap_or_else(|| claude_record_text(&record)),
            false => claude_record_text(&record),
        };
        if text.is_empty() || !(auth_error || claude_text_is_auth_failure(&text)) {
            continue;
        }
        let occurrence = record
            .get("timestamp")
            .and_then(serde_json::Value::as_str)
            .map_or_else(|| format!("line-{index}"), str::to_owned);
        latest = Some(AuthFailureEvidence::Failed {
            message: text,
            occurrence,
        });
    }
    latest.unwrap_or(AuthFailureEvidence::Unavailable)
}

fn claude_record_text(record: &serde_json::Value) -> String {
    for key in ["error", "message", "result", "subtype"] {
        match record.get(key) {
            Some(serde_json::Value::String(text)) => return text.clone(),
            Some(value @ serde_json::Value::Object(_)) => {
                if let Some(text) = value.get("message").and_then(serde_json::Value::as_str) {
                    return text.to_string();
                }
            }
            _ => {}
        }
    }
    String::new()
}

/// The visible text of a synthetic API-error assistant record.
fn claude_api_error_text(record: &serde_json::Value) -> String {
    record
        .pointer("/message/content")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|block| block.get("text").and_then(serde_json::Value::as_str))
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string()
}

fn claude_text_is_auth_failure(text: &str) -> bool {
    let lowered = text.to_ascii_lowercase();
    // Both halves must match: "401" alone appears in ordinary tool output, and
    // an agent discussing authentication is not an authentication failure.
    let names_auth = lowered.contains("oauth")
        || lowered.contains("api key")
        || lowered.contains("authentication")
        || lowered.contains("credentials")
        || lowered.contains("401");
    let names_failure = lowered.contains("invalid")
        || lowered.contains("expired")
        || lowered.contains("revoked")
        || lowered.contains("unauthorized")
        || lowered.contains("please run /login")
        || lowered.contains("please log in")
        || lowered.contains("log out and sign in");
    names_auth && names_failure
}

/// Extract the error message from an Antigravity (`agy`) harness/model error
/// record. Only structured error steps count; `USER_INPUT`, `SYSTEM_MESSAGE`,
/// and `GENERIC` (tool results, even with `status: "ERROR"`) return `None` so
/// user prose or failing tool output can never masquerade as a harness outage.
pub fn agy_error_record_text(record: &serde_json::Value) -> Option<String> {
    let kind = record.get("type").and_then(serde_json::Value::as_str);
    let status = record.get("status").and_then(serde_json::Value::as_str);
    let result_error = record.get("event").and_then(serde_json::Value::as_str) == Some("result")
        && record
            .pointer("/result/status")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("error"));
    let is_error = result_error
        || matches!(kind, Some("ERROR_MESSAGE" | "ERROR" | "error"))
        || (kind == Some("PLANNER_RESPONSE")
            && status.is_some_and(|s| s.eq_ignore_ascii_case("error") || s.eq_ignore_ascii_case("failed")));
    if !is_error {
        return None;
    }
    if result_error
        && let Some(text) = record
            .pointer("/result/error")
            .and_then(innermost_error_message)
    {
        return Some(text);
    }
    for key in ["error", "message", "content"] {
        if let Some(value) = record.get(key)
            && let Some(text) = innermost_error_message(value)
        {
            return Some(text);
        }
    }
    None
}

/// True when an Antigravity (`agy`) transcript step is a completed, non-error
/// model response, proving the harness reached the model and recovered from
/// any earlier transient auth or quota error.
pub fn agy_is_healthy_response(record: &serde_json::Value) -> bool {
    record.get("type").and_then(serde_json::Value::as_str) == Some("PLANNER_RESPONSE")
        && record.get("status").and_then(serde_json::Value::as_str) == Some("DONE")
        && record.get("error").is_none_or(serde_json::Value::is_null)
}

/// Antigravity (`agy`) writes one step per JSONL line under
/// `brain/<conversation>/.system_generated/logs/transcript.jsonl`.
/// Latest terminal step wins: an auth error step fails the worker until a
/// subsequent healthy `PLANNER_RESPONSE` closes the episode.
pub fn agy_transcript_auth_failure(tail: &str) -> AuthFailureEvidence {
    let mut latest: Option<AuthFailureEvidence> = None;
    for (index, line) in tail.lines().enumerate() {
        let Ok(record) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if agy_is_healthy_response(&record) {
            latest = Some(AuthFailureEvidence::Healthy);
            continue;
        }
        let Some(text) = agy_error_record_text(&record) else {
            continue;
        };
        if !agy_text_is_auth_failure(&text) {
            continue;
        }
        let occurrence = record
            .get("created_at")
            .or_else(|| record.get("timestamp"))
            .and_then(serde_json::Value::as_str)
            .map_or_else(|| format!("line-{index}"), str::to_owned);
        latest = Some(AuthFailureEvidence::Failed {
            message: text,
            occurrence,
        });
    }
    latest.unwrap_or(AuthFailureEvidence::Unavailable)
}

fn agy_text_is_auth_failure(text: &str) -> bool {
    if claude_text_is_auth_failure(text) {
        return true;
    }
    let lowered = text.to_ascii_lowercase();
    [
        "please sign in",
        "not signed in",
        "not logged in",
        "authentication required",
        "unauthenticated",
        "login required",
        "401 unauthorized",
        "no credentials",
        "invalid credentials",
        "auth required",
        "api_key_invalid",
        "api key not valid",
    ]
    .into_iter()
    .any(|needle| lowered.contains(needle))
}

/// What the operator has to do in direct mode, naming the account the worker
/// actually used. A remedy that does not name the directory is unactionable on
/// a host with several accounts, which is exactly the host this runs on.
pub fn auth_failure_remedy(cli: cas_mux::SupervisorCli, account_dir: Option<&str>) -> String {
    auth_failure_remedy_for_route(cli, account_dir, false)
}

/// What the operator has to do when a harness fails authentication.
/// When `gateway_enabled` is true, workers authenticate through the Home Gateway
/// rather than local `~/.claude-*` / `~/.codex-*` OAuth logins, so remedies
/// point to Home Gateway / hub diagnostics instead of local `claude login` /
/// `codex login`.
pub fn auth_failure_remedy_for_route(
    cli: cas_mux::SupervisorCli,
    account_dir: Option<&str>,
    gateway_enabled: bool,
) -> String {
    if gateway_enabled {
        return format!(
            "Home Gateway (factory.gateway) is enabled; inspect hub diagnostics (`cas accounts list`, \
             `cas factory doctor`, and the hub dashboard's {} account status and client key), \
             then re-issue the spawn.",
            harness_label(cli),
        );
    }
    match cli {
        cas_mux::SupervisorCli::Codex => match account_dir {
            Some(dir) if !dir.trim().is_empty() => format!(
                "Run `CODEX_HOME={} codex login` on this host, then re-issue the spawn.",
                dir.trim()
            ),
            _ => "Run `codex login` on this host (default CODEX_HOME ~/.codex), then re-issue the spawn.".to_string(),
        },
        cas_mux::SupervisorCli::Claude => match account_dir {
            Some(dir) if !dir.trim().is_empty() => format!(
                "Run `CLAUDE_CONFIG_DIR={} claude login` on this host, then re-issue the spawn.",
                dir.trim()
            ),
            _ => "Run `claude login` on this host, then re-issue the spawn.".to_string(),
        },
        other => format!(
            "Re-authenticate the {} account on this host, then re-issue the spawn.",
            harness_label(other)
        ),
    }
}

fn harness_label(cli: cas_mux::SupervisorCli) -> &'static str {
    match cli {
        cas_mux::SupervisorCli::Claude => "claude",
        cas_mux::SupervisorCli::Codex => "codex",
        cas_mux::SupervisorCli::Grok => "grok",
        cas_mux::SupervisorCli::OpenCode => "opencode",
        cas_mux::SupervisorCli::Agy => "agy",
    }
}

/// The supervisor-facing sentence for a worker killed by its account.
pub fn auth_failure_detail(
    worker: &str,
    cli: cas_mux::SupervisorCli,
    account_dir: Option<&str>,
    message: &str,
    gateway_enabled: bool,
) -> String {
    // cas-5e3c: an account that cannot use the requested model is not fixed
    // by logging in again; name the remedy that actually works.
    let (cause, remedy) = if message_is_model_refusal(message) {
        (
            if gateway_enabled {
                "a model the Home Gateway could not serve"
            } else {
                "a model its account cannot use"
            },
            model_refusal_remedy_for_route(account_dir, gateway_enabled),
        )
    } else {
        (
            if gateway_enabled {
                "a Home Gateway authentication failure"
            } else {
                "an account failure"
            },
            auth_failure_remedy_for_route(cli, account_dir, gateway_enabled),
        )
    };
    format!(
        "Worker '{worker}' never started work: its {} harness ended the first turn with {cause} — {message} \
         The worker process may still be heartbeating, so this is not visible as a dead worker. {remedy}",
        harness_label(cli),
    )
}

/// What to do when the account behind a worker refuses its model in direct mode.
pub fn model_refusal_remedy(account_dir: Option<&str>) -> String {
    model_refusal_remedy_for_route(account_dir, false)
}

/// What to do when a worker's model is refused in gateway or direct mode.
pub fn model_refusal_remedy_for_route(account_dir: Option<&str>, gateway_enabled: bool) -> String {
    if gateway_enabled {
        return "Home Gateway (factory.gateway) is enabled; inspect hub diagnostics (`cas factory doctor` \
                and the hub's `/v1/models` catalogue), then re-issue the spawn with a hub-served model \
                (explicit `model=`, or another lane)."
            .to_string();
    }
    let account = account_dir
        .map(str::trim)
        .filter(|dir| !dir.is_empty())
        .map_or_else(|| "the default CODEX_HOME (~/.codex)".to_string(), |dir| format!("CODEX_HOME={dir}"));
    format!(
        "Re-issue the spawn with a model listed in {account}'s models_cache.json (explicit `model=`, or another lane), \
         or with config_dir naming an account that supports it."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verbatim shape of the four rollouts from the 2026-09-03 incident.
    const UNAUTHORIZED_FIRST_TURN: &str = r#"{"timestamp":"2026-09-03T14:12:58.000Z","type":"session_meta","payload":{"id":"01a06879"}}
{"timestamp":"2026-09-03T14:12:59.000Z","type":"event_msg","payload":{"type":"task_started","turn_id":"t1","started_at":1788459179}}
{"timestamp":"2026-09-03T14:13:01.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":null,"error":{"message":"Your access token could not be refreshed because your refresh token was revoked. Please log out and sign in again.","codex_error_info":"unauthorized"},"duration_ms":2428}}"#;

    const HEALTHY_FIRST_TURN: &str = r#"{"timestamp":"2026-09-03T14:12:58.000Z","type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}
{"timestamp":"2026-09-03T14:13:30.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":"Started cas-1234."}}"#;

    #[test]
    fn unsupported_chatgpt_model_is_a_relayable_failure_until_success() {
        let failure = r#"{"type":"event_msg","payload":{"type":"error","message":"{\"type\":\"error\",\"status\":400,\"error\":{\"type\":\"invalid_request_error\",\"message\":\"The 'gpt-6.1-sol' model is not supported when using Codex with a ChatGPT account.\"}}"}}"#;
        let evidence = codex_rollout_auth_failure(failure);
        assert!(evidence.failed(), "{evidence:?}");
        assert_eq!(codex_rollout_auth_failure(&format!("{failure}\n{HEALTHY_FIRST_TURN}")), AuthFailureEvidence::Healthy);
    }

    /// Verbatim shape of a real rollout whose ChatGPT account refused the
    /// model: `codex_error_info` is "other" and the 400 body is a JSON string.
    const MODEL_REFUSED_TASK_COMPLETE: &str = r#"{"timestamp":"2026-08-18T16:12:37.830Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":null,"error":{"message":"{\"type\":\"error\",\"status\":400,\"error\":{\"type\":\"invalid_request_error\",\"message\":\"The 'gpt-5.6-sol' model is not supported when using Codex with a ChatGPT account.\"}}","codex_error_info":"other"},"duration_ms":1568}}"#;

    #[test]
    fn a_real_model_refused_task_complete_is_a_failure_with_the_providers_sentence() {
        let AuthFailureEvidence::Failed { message, occurrence } =
            codex_rollout_auth_failure(MODEL_REFUSED_TASK_COMPLETE)
        else {
            panic!("expected a fatal model refusal");
        };
        assert_eq!(
            message,
            "The 'gpt-5.6-sol' model is not supported when using Codex with a ChatGPT account."
        );
        assert_eq!(occurrence, "2026-08-18T16:12:37.830Z");
        let detail = auth_failure_detail("w", cas_mux::SupervisorCli::Codex, Some("~/.codex-alt"), &message, false);

        assert!(detail.contains("CODEX_HOME=~/.codex-alt"), "{detail}");
        assert!(!detail.contains("codex login"), "{detail}");

        let gw_detail = auth_failure_detail("w", cas_mux::SupervisorCli::Codex, Some("~/.codex-alt"), &message, true);
        assert!(gw_detail.contains("factory.gateway") && gw_detail.contains("/v1/models"), "{gw_detail}");
        assert!(!gw_detail.contains("models_cache.json") && !gw_detail.contains("CODEX_HOME"), "{gw_detail}");
    }

    #[test]
    fn a_chatgpt_catalogue_decides_model_support_only_when_fresh() {
        let home = tempfile::tempdir().unwrap();
        let now = chrono::Utc::now();
        let write = |mode: &str, fetched: chrono::DateTime<chrono::Utc>| {
            std::fs::write(home.path().join("auth.json"), format!(r#"{{"auth_mode":"{mode}"}}"#)).unwrap();
            std::fs::write(
                home.path().join("models_cache.json"),
                serde_json::json!({"fetched_at": fetched, "client_version": "0.163.0", "models": [{"slug": "gpt-6-sol"}]})
                    .to_string(),
            )
            .unwrap();
        };
        let installed = || Some("codex-cli 0.163.0".to_string());
        assert!(matches!(
            codex_account_model_support(home.path(), "gpt-6.1-sol", now, &installed),
            CodexModelSupport::Unverified(_)
        ));
        write("chatgpt", now);
        assert_eq!(
            codex_account_model_support(home.path(), "gpt-6-sol", now, &installed),
            CodexModelSupport::Supported
        );
        assert!(matches!(
            codex_account_model_support(home.path(), "gpt-6.1-sol", now, &installed),
            CodexModelSupport::Unsupported { ref listed, .. } if listed == &["gpt-6-sol"]
        ));
        write("chatgpt", now - chrono::Duration::days(30));
        assert!(matches!(
            codex_account_model_support(home.path(), "gpt-6.1-sol", now, &installed),
            CodexModelSupport::Unverified(_)
        ));
        write("apikey", now);
        assert_eq!(
            codex_account_model_support(home.path(), "gpt-6.1-sol", now, &installed),
            CodexModelSupport::Supported
        );
    }

    /// cas-3857 (2026-12-07): a ChatGPT account listing gpt-6-sol, gpt-6-astra
    /// and gpt-5.6-sol but not the stock gpt-6.1-sol runs the next registry
    /// fallback it lists; one listing none of them gets no model.
    #[test]
    fn a_registry_default_falls_back_to_the_next_model_the_account_lists_cas_3857() {
        let home = tempfile::tempdir().unwrap();
        let now = chrono::Utc::now();
        std::fs::write(home.path().join("auth.json"), r#"{"auth_mode":"chatgpt"}"#).unwrap();
        let pick = |listed: &[&str]| {
            let models: Vec<_> = listed.iter().map(|slug| serde_json::json!({"slug": slug})).collect();
            std::fs::write(
                home.path().join("models_cache.json"),
                serde_json::json!({"fetched_at": now, "client_version": "0.163.0", "models": models}).to_string(),
            )
            .unwrap();
            codex_model_for_account(home.path(), "gpt-6.1-sol", now, &|| Some("codex-cli 0.163.0".to_string()))
        };
        assert_eq!(pick(&["gpt-6-sol", "gpt-6-astra", "gpt-5.6-sol"]).as_deref(), Some("gpt-6-sol"));
        assert_eq!(pick(&["gpt-6.1-sol", "gpt-6-sol"]).as_deref(), Some("gpt-6.1-sol"));
        assert_eq!(pick(&["gpt-6-astra", "gpt-5.6-sol"]).as_deref(), Some("gpt-5.6-sol"));
        assert_eq!(pick(&["gpt-6-astra"]), None);
    }

    /// cas-49d3: on prowl, ChatGPT.app's bundled codex 0.146 rewrote
    /// models_cache.json with a catalogue filtered for that client, without
    /// gpt-6.x, while the installed codex 0.163 runs gpt-6.1-sol. An older or
    /// unrecorded client's catalogue cannot refuse; the same client's can.
    #[test]
    fn an_older_client_catalogue_cannot_refuse_a_model_the_installed_codex_runs_cas_49d3() {
        let home = tempfile::tempdir().unwrap();
        let now = chrono::Utc::now();
        std::fs::write(home.path().join("auth.json"), r#"{"auth_mode":"chatgpt"}"#).unwrap();
        let catalogue = |client: Option<&str>| {
            let mut cache = serde_json::json!({"fetched_at": now, "models": [{"slug": "gpt-5.6-sol"}]});
            if let Some(client) = client {
                cache["client_version"] = serde_json::json!(client);
            }
            std::fs::write(home.path().join("models_cache.json"), cache.to_string()).unwrap();
        };
        let installed = std::cell::Cell::new("codex-cli 0.163.0");
        let probes = std::cell::Cell::new(0);
        let probe = || {
            probes.set(probes.get() + 1);
            Some(installed.get().to_string())
        };
        let support = || codex_account_model_support(home.path(), "gpt-6.1-sol", now, &probe);

        catalogue(Some("0.146.0"));
        assert!(matches!(support(), CodexModelSupport::Unverified(_)), "{:?}", support());
        catalogue(None);
        assert!(matches!(support(), CodexModelSupport::Unverified(_)), "{:?}", support());
        catalogue(Some("0.163.0"));
        assert!(matches!(support(), CodexModelSupport::Unsupported { .. }), "{:?}", support());

        // cas-c8de: a trailing build token and an uneven-length version are
        // still read, and a listed model never runs the probe.
        installed.set("codex-cli 0.163.0 (abc1234)");
        catalogue(Some("0.146.0"));
        assert!(matches!(support(), CodexModelSupport::Unverified(_)), "{:?}", support());
        catalogue(Some("0.163"));
        assert!(matches!(support(), CodexModelSupport::Unsupported { .. }), "0.163 is 0.163.0: {:?}", support());
        probes.set(0);
        let listed = || codex_account_model_support(home.path(), "gpt-5.6-sol", now, &probe);
        assert_eq!(listed(), CodexModelSupport::Supported);
        assert_eq!(probes.get(), 0, "a listed model needs no codex --version");
    }

    #[test]
    fn capacity_errors_and_quoted_error_text_are_not_fatal() {
        let capacity = r#"{"timestamp":"t","type":"event_msg","payload":{"type":"task_complete","error":{"message":"Selected model is at capacity. Please try a different model.","codex_error_info":"server_overloaded"}}}"#;
        assert_eq!(codex_rollout_auth_failure(capacity), AuthFailureEvidence::Healthy);
        let quoted = r#"{"timestamp":"t","type":"response_item","payload":{"type":"function_call_output","output":"The 'gpt-6.1-sol' model is not supported when using Codex with a ChatGPT account."}}"#;
        assert_eq!(codex_rollout_auth_failure(quoted), AuthFailureEvidence::Unavailable);
    }

    #[test]
    fn codex_unauthorized_first_turn_is_an_account_failure_with_its_message() {
        let evidence = codex_rollout_auth_failure(UNAUTHORIZED_FIRST_TURN);
        let AuthFailureEvidence::Failed {
            message,
            occurrence,
        } = evidence
        else {
            panic!("expected an account failure, got {evidence:?}");
        };
        assert!(message.contains("refresh token was revoked"), "{message}");
        assert_eq!(occurrence, "2026-09-03T14:13:01.000Z");
    }

    #[test]
    fn codex_healthy_turn_is_not_an_account_failure() {
        assert_eq!(
            codex_rollout_auth_failure(HEALTHY_FIRST_TURN),
            AuthFailureEvidence::Healthy
        );
    }

    #[test]
    fn a_transient_unauthorized_turn_followed_by_a_completed_turn_does_not_kill_a_worker() {
        // The whole reason evidence is "latest terminal turn wins": Codex
        // retries past transient authorization failures, and a worker that is
        // demonstrably working must not be killed by an old line.
        let tail = format!("{UNAUTHORIZED_FIRST_TURN}\n{HEALTHY_FIRST_TURN}");
        assert_eq!(
            codex_rollout_auth_failure(&tail),
            AuthFailureEvidence::Healthy
        );
    }

    #[test]
    fn a_turn_that_failed_for_an_unrelated_reason_is_not_an_account_failure() {
        let tail = r#"{"timestamp":"2026-09-03T14:13:01.000Z","type":"event_msg","payload":{"type":"task_complete","error":{"message":"stream disconnected before completion","codex_error_info":"stream_error"}}}"#;
        assert_eq!(codex_rollout_auth_failure(tail), AuthFailureEvidence::Healthy);
    }

    #[test]
    fn an_empty_or_unreadable_rollout_is_unavailable_rather_than_healthy() {
        assert_eq!(codex_rollout_auth_failure(""), AuthFailureEvidence::Unavailable);
        assert_eq!(
            codex_rollout_auth_failure("not json\nalso not json"),
            AuthFailureEvidence::Unavailable
        );
    }

    #[test]
    fn claude_oauth_expiry_is_an_account_failure_and_an_answer_closes_it() {
        let failure = r#"{"timestamp":"2026-09-03T14:13:01.000Z","type":"error","error":{"message":"OAuth token expired. Please run /login to authenticate."}}"#;
        assert!(claude_transcript_auth_failure(failure).failed());

        let recovered = format!(
            "{failure}\n{}",
            r#"{"timestamp":"2026-09-03T14:14:00.000Z","type":"assistant","message":{"content":"working on it"}}"#
        );
        assert_eq!(
            claude_transcript_auth_failure(&recovered),
            AuthFailureEvidence::Healthy
        );
    }

    #[test]
    fn claude_prose_about_authentication_is_not_an_account_failure() {
        // An agent reading a 401 out of a curl it ran, or discussing an API
        // key, must not be mistaken for a harness that cannot authenticate.
        let tail = r#"{"timestamp":"2026-09-03T14:13:01.000Z","type":"user","message":{"content":"the docs mention an api key and authentication"}}
{"timestamp":"2026-09-03T14:13:02.000Z","type":"error","error":{"message":"curl returned 401 from the vendor sandbox"}}"#;
        assert_eq!(
            claude_transcript_auth_failure(tail),
            AuthFailureEvidence::Unavailable
        );
    }

    #[test]
    fn agy_auth_error_step_is_a_failure_until_a_healthy_planner_response_cas_e8ac() {
        let failure = r#"{"step_index":1,"source":"MODEL","type":"ERROR_MESSAGE","status":"ERROR","created_at":"2026-12-18T14:00:00Z","content":"UNAUTHENTICATED: Please sign in to Antigravity"}"#;
        assert_eq!(
            agy_transcript_auth_failure(failure),
            AuthFailureEvidence::Failed {
                message: "UNAUTHENTICATED: Please sign in to Antigravity".into(),
                occurrence: "2026-12-18T14:00:00Z".into(),
            }
        );

        let recovered = format!(
            "{failure}\n{}",
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-18T14:01:00Z","content":"Working on it."}"#
        );
        assert_eq!(agy_transcript_auth_failure(&recovered), AuthFailureEvidence::Healthy);

        // User text and failing tool output (GENERIC) quoting auth errors must not fire.
        let non_harness = concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-12-18T14:00:00Z","content":"check 401 unauthorized / Please sign in"}"#,
            "\n",
            r#"{"step_index":1,"source":"MODEL","type":"GENERIC","status":"ERROR","created_at":"2026-12-18T14:00:05Z","content":"Error: 401 unauthorized from upstream test fixture"}"#,
        );
        assert_eq!(agy_transcript_auth_failure(non_harness), AuthFailureEvidence::Unavailable);
    }

    #[test]
    fn the_remedy_names_the_account_directory_in_direct_mode_and_home_gateway_when_enabled() {
        let remedy = auth_failure_remedy(cas_mux::SupervisorCli::Codex, Some("~/.codex-alt"));
        assert!(remedy.contains("CODEX_HOME=~/.codex-alt"), "{remedy}");
        assert!(remedy.contains("codex login"), "{remedy}");

        let default = auth_failure_remedy(cas_mux::SupervisorCli::Codex, None);
        assert!(default.contains("~/.codex"), "{default}");

        let claude = auth_failure_remedy(cas_mux::SupervisorCli::Claude, Some("~/.claude-alt"));
        assert!(claude.contains("CLAUDE_CONFIG_DIR=~/.claude-alt"), "{claude}");
        assert!(claude.contains("claude login"), "{claude}");

        for cli in [
            cas_mux::SupervisorCli::Claude,
            cas_mux::SupervisorCli::Codex,
            cas_mux::SupervisorCli::Agy,
        ] {
            let gw = auth_failure_remedy_for_route(cli, Some("~/.claude-alt"), true);
            let direct = auth_failure_remedy_for_route(cli, Some("~/.claude-alt"), false);
            assert_ne!(gw, direct, "{cli:?}");
            assert!(gw.contains("factory.gateway"), "{cli:?}: {gw}");
            assert!(
                !gw.contains("CLAUDE_CONFIG_DIR")
                    && !gw.contains("CODEX_HOME")
                    && !gw.contains("~/.claude-alt"),
                "{cli:?}: {gw}"
            );
        }
    }

    #[test]
    fn the_supervisor_detail_names_the_worker_the_cause_and_the_remedy() {
        let direct = auth_failure_detail(
            "zen-eagle-20",
            cas_mux::SupervisorCli::Codex,
            None,
            "Your access token could not be refreshed because your refresh token was revoked.",
            false,
        );
        assert!(direct.contains("zen-eagle-20"), "{direct}");
        assert!(direct.contains("refresh token was revoked"), "{direct}");
        assert!(direct.contains("codex login"), "{direct}");
        assert!(!direct.contains("factory.gateway"), "{direct}");

        let gateway = auth_failure_detail(
            "zen-eagle-20",
            cas_mux::SupervisorCli::Claude,
            Some("~/.cas/claude-base"),
            "401 Unauthorized",
            true,
        );
        assert!(gateway.contains("zen-eagle-20") && gateway.contains("factory.gateway"), "{gateway}");
        assert!(!gateway.contains("CLAUDE_CONFIG_DIR"), "{gateway}");
    }

    /// Standard prefers eligible Opus, heavy balances headroom and light keeps its recipe.
    #[test]
    fn frontier_lane_quota_balancing_picks_headroom_and_preserves_light_lane_cas_df20e() {
        use cas_workflow::account_registry::UsageWindow;
        use cas_workflow::provider_quota::{
            HubAccountQuotaInput, ProviderQuotaSource, QuotaProvider, score_hub_accounts,
        };

        let now = chrono::Utc::now();
        let reset = Some(now + chrono::Duration::hours(6));
        let account = |provider, used, cooldown: Option<chrono::DateTime<chrono::Utc>>| {
            HubAccountQuotaInput {
                provider,
                routable: true,
                disabled: false,
                cooldown_until: cooldown,
                model_cooldowns: Vec::new(),
                windows: vec![UsageWindow {
                    name: "weekly".into(),
                    used_percent: Some(used),
                    resets_at: reset,
                }],
                observed_at: Some(now),
                source: ProviderQuotaSource::Hub,
            }
        };

        let registry = cas_factory::registry().unwrap();
        let now_ms = cas_factory::CapabilitySnapshot::now_ms();
        let mut snapshot = cas_factory::CapabilitySnapshot::default();
        for recipe in registry.recipes.values() {
            snapshot.record(
                cas_factory::recipe_route_identity(recipe, "default"),
                cas_factory::CapabilityEvidence::new(cas_factory::CapabilityAvailability::Available, now_ms),
            );
        }
        let hub_models: Vec<String> = registry.recipes.values().map(|recipe| recipe.model.clone()).collect();
        // The lane's nth recipe on a harness, as (id, model).
        let nth = |lane: &str, cli, n| {
            let lane = &registry.lanes[lane];
            let id = lane.candidates.iter().chain(&lane.fallbacks)
                .filter(|id| registry.recipes[*id].harness == cli).nth(n).unwrap();
            (id.as_str(), registry.recipes[id].model.as_str())
        };
        use cas_mux::SupervisorCli::{Agy, Claude, Codex};

        // Agy has most headroom (80% left), but only heavy prefers it.
        let agy_wins = score_hub_accounts(
            &[
                account(QuotaProvider::Claude, 80.0, None),
                account(QuotaProvider::Codex, 50.0, None),
                account(QuotaProvider::Agy, 20.0, None),
            ],
            90,
            now,
        );
        for (lane, cli) in [
            ("standard", Claude),
            ("heavy", Agy),
        ] {
            let (expected, model) = nth(lane, cli, 0);
            let mut specs = vec![cas_mux::WorkerSpec::builtin_default()];
            let (recipe, _) = resolve_lane_account_models_with_quota(
                lane,
                &mut specs,
                &snapshot,
                Some(&hub_models),
                Some(&agy_wins),
                now,
            )
            .unwrap();
            assert_eq!(recipe, expected, "{lane}");
            assert_eq!(specs[0].cli, cli, "{lane}");
            assert_eq!(specs[0].model.as_deref(), Some(model), "{lane}");
        }

        // Light lane is NOT frontier-balanced: stays Codex even when Agy/Claude have more headroom.
        let mut light_specs = vec![cas_mux::WorkerSpec {
            cli: cas_mux::SupervisorCli::Codex,
            ..Default::default()
        }];
        let (light_recipe, _) = resolve_lane_account_models_with_quota(
            "light",
            &mut light_specs,
            &snapshot,
            Some(&hub_models),
            Some(&agy_wins),
            now,
        )
        .unwrap();
        assert_eq!(light_recipe, nth("light", Codex, 0).0);

        // Claude exhausted (95%) + Agy in cooldown -> Codex wins standard & heavy.
        let codex_wins = score_hub_accounts(
            &[
                account(QuotaProvider::Claude, 95.0, None),
                account(QuotaProvider::Codex, 40.0, None),
                account(QuotaProvider::Agy, 10.0, Some(now + chrono::Duration::minutes(10))),
            ],
            90,
            now,
        );
        let mut std_specs = vec![cas_mux::WorkerSpec::builtin_default()];
        let (std_recipe, _) = resolve_lane_account_models_with_quota(
            "standard",
            &mut std_specs,
            &snapshot,
            Some(&hub_models),
            Some(&codex_wins),
            now,
        )
        .unwrap();
        assert_eq!(std_recipe, nth("standard", Codex, 0).0);
        assert_eq!(std_specs[0].cli, cas_mux::SupervisorCli::Codex);

        // Model-scoped cooldown on a multi-recipe harness's primary recipe must
        // keep intra-harness fallbacks eligible: heavy falls back from
        // its first Claude recipe to its second, and standard does the same on Codex.
        let mut claude_fable_cooled = account(QuotaProvider::Claude, 20.0, None);
        claude_fable_cooled
            .model_cooldowns
            .push((nth("heavy", Claude, 0).1.into(), now + chrono::Duration::minutes(15)));
        let heavy_fallback_quota = score_hub_accounts(
            &[
                claude_fable_cooled,
                account(QuotaProvider::Codex, 95.0, None),
                account(QuotaProvider::Agy, 10.0, Some(now + chrono::Duration::minutes(10))),
            ],
            90,
            now,
        );
        let mut heavy_specs = vec![cas_mux::WorkerSpec::builtin_default()];
        let (heavy_recipe, _) = resolve_lane_account_models_with_quota(
            "heavy",
            &mut heavy_specs,
            &snapshot,
            Some(&hub_models),
            Some(&heavy_fallback_quota),
            now,
        )
        .unwrap();
        assert_eq!(heavy_recipe, nth("heavy", Claude, 1).0);
        assert_eq!(heavy_specs[0].cli, cas_mux::SupervisorCli::Claude);

        let mut codex_astra_cooled = account(QuotaProvider::Codex, 30.0, None);
        codex_astra_cooled
            .model_cooldowns
            .push((nth("standard", Codex, 0).1.into(), now + chrono::Duration::minutes(15)));
        let std_fallback_quota = score_hub_accounts(
            &[
                account(QuotaProvider::Claude, 95.0, None),
                codex_astra_cooled,
                account(QuotaProvider::Agy, 10.0, Some(now + chrono::Duration::minutes(10))),
            ],
            90,
            now,
        );
        let mut std_fallback_specs = vec![cas_mux::WorkerSpec::builtin_default()];
        let (std_fallback_recipe, _) = resolve_lane_account_models_with_quota(
            "standard",
            &mut std_fallback_specs,
            &snapshot,
            Some(&hub_models),
            Some(&std_fallback_quota),
            now,
        )
        .unwrap();
        assert_eq!(std_fallback_recipe, nth("standard", Codex, 1).0);
        assert_eq!(std_fallback_specs[0].cli, cas_mux::SupervisorCli::Codex);

        // When EVERY Claude recipe in heavy is model-cooled-down, Claude is
        // excluded and heavy shifts to the next eligible provider.
        let mut claude_all_cooled = account(QuotaProvider::Claude, 10.0, None);
        claude_all_cooled
            .model_cooldowns
            .push((nth("heavy", Claude, 0).1.into(), now + chrono::Duration::minutes(15)));
        claude_all_cooled
            .model_cooldowns
            .push((nth("heavy", Claude, 1).1.into(), now + chrono::Duration::minutes(15)));
        let heavy_all_claude_cooled = score_hub_accounts(
            &[
                claude_all_cooled,
                account(QuotaProvider::Codex, 40.0, None),
                account(QuotaProvider::Agy, 60.0, None),
            ],
            90,
            now,
        );
        let mut heavy_shifted_specs = vec![cas_mux::WorkerSpec::builtin_default()];
        let (heavy_shifted_recipe, _) = resolve_lane_account_models_with_quota(
            "heavy",
            &mut heavy_shifted_specs,
            &snapshot,
            Some(&hub_models),
            Some(&heavy_all_claude_cooled),
            now,
        )
        .unwrap();
        assert_eq!(heavy_shifted_recipe, nth("heavy", Codex, 0).0);
        assert_eq!(heavy_shifted_specs[0].cli, cas_mux::SupervisorCli::Codex);

        // All three exhausted/cooldown -> fails closed before queueing.
        let all_blocked = score_hub_accounts(
            &[
                account(QuotaProvider::Claude, 95.0, None),
                account(QuotaProvider::Codex, 92.0, None),
                account(QuotaProvider::Agy, 10.0, Some(now + chrono::Duration::minutes(10))),
            ],
            90,
            now,
        );
        let mut blocked_snapshot = snapshot.clone();
        let (preferred, excluded) = apply_frontier_quota_preference(
            "standard",
            &mut blocked_snapshot,
            Some(&all_blocked),
            now,
        )
        .unwrap();
        assert!(preferred.is_empty());
        let excluded_clis: Vec<_> = excluded.iter().map(|(cli, _)| *cli).collect();
        assert_eq!(
            excluded_clis,
            vec![
                cas_mux::SupervisorCli::Claude,
                cas_mux::SupervisorCli::Codex,
                cas_mux::SupervisorCli::Agy,
            ]
        );
        let mut blocked_specs = vec![cas_mux::WorkerSpec::builtin_default()];
        assert!(resolve_lane_account_models_with_quota(
            "standard",
            &mut blocked_specs,
            &snapshot,
            Some(&hub_models),
            Some(&all_blocked),
            now,
        )
        .is_err());
    }
}
